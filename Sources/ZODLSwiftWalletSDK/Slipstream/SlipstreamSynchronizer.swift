//
//  SlipstreamSynchronizer.swift
//  ZODLSwiftWalletSDK
//
//  Created for Slipstream task [#1755].
//
//  Implements the `Synchronizer` protocol using:
//    - Sync members  → `SlipstreamEngine` (open / start / stop / snapshot / drainEvents)
//    - Data members  → `TransactionRepository` + `ZcashRustBackendWelding`
//                      resolved from the SAME `DIContainer` as `SDKSynchronizer`
//    - State stream  → `CurrentValueSubject<SynchronizerState, Never>` updated by a 2-second
//                      polling `Task` that calls `engine.snapshot()` and `engine.drainEvents()`
//    - Event stream  → `PassthroughSubject<SynchronizerEvent, Never>` emits `foundTransactions`
//                      from the polling tick when the engine reports SyncDone with txs
//
//  Delegation notes (T4.3 / T4.6):
//    Sync-side:      prepare / start / stop / stateStream / eventStream / rescanFrom /
//                    rewind / wipe / switchTo / latestHeight (9 members on engine + light service)
//    Delegated:      ~40 data-model members delegated to transactionRepository / rustBackend /
//                    transactionEncoder / broadcaster / checkpointSource / torClient
//    Honest-unsupported (throw or log): switchTo only (T4.6 ships real wipe)
//

import Combine
import Foundation

// swiftlint:disable type_body_length

typealias SlipstreamAnchorResolver = (
    Bool,
    BlockHeight,
    BlockHeight,
    LightWalletEndpoint,
    ZcashNetwork,
    String?
) async -> SlipstreamRestoreAnchor?

/// `Synchronizer` implementation that uses the Slipstream Rust engine for sync
/// while delegating all data-model operations to the existing SDK components.
/// This allows the two synchronizer implementations to share the same `data.db`.
///
/// [Phase E / audit SDK-2] An ACTOR: every mutable var (poll mirrors, the recovery gate, …)
/// is actor-isolated, retiring the class-era races between the poll task,
/// the summary-fetch tasks and the public API. The protocol's synchronous members are
/// `nonisolated` and touch only immutable lets (the thread-safe Combine subjects, the DI
/// handles) — except `stop()`, which registers its teardown in a lock-guarded slot so an
/// immediately-following `start()` can still await it (the SDK-1 ordering contract).
public actor SlipstreamSynchronizer: AwaitableStopSynchronizer {
    // ── Alias ──────────────────────────────────────────────────────────────────
    public nonisolated var alias: ZcashSynchronizerAlias { initializer.alias }

    // ── Sync engine ────────────────────────────────────────────────────────────
    // [MOB-1850] The protocol, not the concrete actor: tests substitute a gated fake so the
    // lifecycle interleavings this file guards against can be reproduced without an FFI handle.
    private let engine: any SlipstreamEngineControlling
    private nonisolated let torHTTPUptime: @Sendable () -> UInt64
    private let restoreAnchor: SlipstreamAnchorResolver

    // ── Shared infrastructure ──────────────────────────────────────────────────
    // `private` reaches the same-file private extension (Swift 4+ file-scope rule).
    private nonisolated let healthOwner: OHTTPHealthBinding
    deinit { healthOwner.retire() }

    private let initializer: Initializer
    private let transactionRepository: TransactionRepository
    private let endpointService: RebindingLightWalletService
    private let makeEndpointService: (LightWalletEndpoint, TorClient, SDKFlags, NetworkType) -> LightWalletService
    private let transactionEncoder: TransactionEncoder
    private let broadcasterStorage: Broadcaster
    /// [#1976] Resolved once in `init` from the container (same singleton `broadcasterStorage`'s
    /// `SDKBroadcaster` uses) so `wipe()` can delete the plan database directly — mirrors
    /// `SDKSynchronizer`'s `submitPlanStore` property exactly.
    private let submitPlanStore: SubmitPlanStoring
    /// [#1975] The resubmission core shared with the old pipeline's `TxResubmissionAction`
    /// (same type, same retry policy, same 300 s throttle) — see the driver block below.
    private let txResubmitter: TxResubmitter

    /// The one migration host this synchronizer owns (see `OrchardMigrationHost`'s type doc: each
    /// synchronizer holds exactly one). Registered on `initializer.container` and resolved
    /// immediately in `init`, mirroring `SDKSynchronizer`'s exact idiom -- see that type's
    /// `migrationHost` property doc for the full registration-timing rationale. Two live
    /// synchronizers over one `Initializer` stay unsupported (round note N3): each synchronizer
    /// type registers its own host on its own initializer's container.
    private let migrationHost: OrchardMigrationHost

    // ── State subjects (mirrors SDKSynchronizer) ───────────────────────────────
    private let stateSubject = CurrentValueSubject<SynchronizerState, Never>(.zero)
    private let eventSubject = PassthroughSubject<SynchronizerEvent, Never>()
    private let exchangeRateSubject = CurrentValueSubject<FiatCurrencyResult?, Never>(nil)

    // ── Public read-only state (nonisolated: subjects are thread-safe lets) ────
    public nonisolated var latestState: SynchronizerState { stateSubject.value }
    // TODO: [#1755] never updated (engine has no connection-state callback yet; P5).
    public nonisolated var connectionState: ConnectionState { .idle }
    public nonisolated var stateStream: AnyPublisher<SynchronizerState, Never> { stateSubject.eraseToAnyPublisher() }
    public nonisolated var eventStream: AnyPublisher<SynchronizerEvent, Never> { eventSubject.eraseToAnyPublisher() }
    public nonisolated var exchangeRateUSDStream: AnyPublisher<FiatCurrencyResult?, Never> { exchangeRateSubject.eraseToAnyPublisher() }

    // ── Broadcaster (Synchronizer protocol requirement) ────────────────────────
    public nonisolated var broadcaster: Broadcaster { broadcasterStorage }

    // ── Endpoint (mutable for switchTo) ───────────────────────────────────────
    // Tracks the endpoint currently in use — or, between a wipe and the next `prepare`, the one that
    // `prepare` will use. Successful endpoint changes publish this value together with
    // `initializer.endpoint` and the retained Swift service binding.
    private var currentEndpoint: LightWalletEndpoint
    // A published endpoint whose restart failed has not become an accepted route. Retain the
    // previous wallet route until a lifecycle owner restores it or a newer explicit switch succeeds.
    private var pendingEndpointReconciliation: LightWalletEndpoint?
    /// Whether a completed `wipe()` closed the engine and no `prepare` has opened it since. In that window
    /// the wallet database does not exist, and opening an engine handle opens the database, which SQLite
    /// would recreate before `prepare` has initialized it. So while this is set `switchTo(endpoint:)` only
    /// records the server, and `prepare` opens the engine at whatever was recorded.
    private var engineClosedByWipe = false
    /// Health tracks actual destruction even when a wipe or reopen subsequently fails.
    private var healthEngineClosed = false

    // ── Running state (for switchTo restart decision) ──────────────────────────
    private var isRunning: Bool = false

    // ── Polling task ───────────────────────────────────────────────────────────
    private var pollTask: Task<Void, Never>?
    /// [MOB-1850] Which poll LOOP a tick belongs to. `startPolling()` replaces the loop rather than
    /// adding one, and a replaced loop's last tick can still be suspended inside an engine call when
    /// its successor's first tick begins. Cancellation alone does not separate them — `Task.isCancelled`
    /// is observed only where the code looks, and a tick suspended in the engine resumes regardless —
    /// so each loop carries a number its ticks re-check. Together with `passGeneration` this is a
    /// tick's whole identity: which pass it was decided for, and which loop scheduled it.
    private var pollGeneration = 0

    // ── foundTransactions emission tracking (v2.1 E-4) ─────────────────────────
    // Last-seen `snap.txSetVersion` — the engine's monotonic tx-set version (per-handle,
    // survives start/stop cycles; reset only where the handle dies: wipe()/switchTo()).
    private var lastTxSetVersion: UInt64 = 0
    // The host reconcile FILTER's last-published scope (recovering on/off): the filter is
    // host policy (API v2 §0, applied in `droppingUnreconciled`), so its edge — which
    // changes the VISIBLE list with no engine write — is host-observed. Together with the
    // version compare this is the WHOLE emission rule.
    private var lastRevealRecovering = false
    // The fully scanned height the last read was taken at, and whether that read held a
    // transaction a later scan can still change (unmined, not yet expired). A send that expires
    // unmined bumps no `txSetVersion`, so the tick also re-reads when the scan advances past the
    // last read while such a row exists (`needsTransactionReadOnScanAdvance`).
    private var lastReadScannedHeight: BlockHeight = 0
    private var lastReadHadUnexpiredUnmined = false

    // [v2.1 Phase 2] The F2 boundary-refresh mirror and the [#1591] chain-tip-flag parity
    // machinery are GONE: the engine refreshes the unified summary at its own boundaries
    // (E-1) and owns tip freshness as `snapshot.tipFresh` (E-2).

    // ── B4 (#1755): stall watchdog ─────────────────────────────────────────────
    // Detects the silent-freeze failure mode (field, 2026-06-12): state stuck at
    // Syncing while NO engine counter moves — the sync task hung (transport stall)
    // or died (panic — now also surfaced by the Rust-side B1 supervisor). The
    // watchdog LOGS (Logger.error, once per stall episode) and reports the stall to
    // the poll loop, which restarts the pass under the bounded policy below
    // ([MOB-1850]). The stall FACT is engine-owned (`snap.stalledSeconds`, Phase D) —
    // Swift keeps the once-per-episode log policy and the recovery policy. Methods live in
    // SlipstreamSynchronizer+StallWatchdog.swift; the pure predicate is
    // `isSyncStalled` (+PureHelpers.swift). State is `internal` (not private) so
    // the extension file can reach it.
    var watchdogStallLogged = false
    /// When the CURRENT engine handle came up (stamped by `resetStallWatchdog()` at start /
    /// switchTo / wipe). The engine-owned stall span (`snap.stalledSeconds`) can survive a
    /// stop→start — a restarted handle's first snapshots surfaced a span accumulated before
    /// (and across) a deliberate stop, which fired the watchdog at the exact moment recovery
    /// was WORKING (field-caught 2026-08-02: a 497 s "stall" of which ~4.5 min was a
    /// gate-stopped engine). `checkStallWatchdog` clamps the reported span to this handle's
    /// own lifetime, so only stall time the CURRENT handle actually accrued can fire the log.
    var watchdogHandleStartedAt = Date()
    /// Logger accessor for same-type extensions in other files (`initializer` is
    /// private; the StallWatchdog extension needs the injected logger).
    var watchdogLogger: Logger { initializer.logger }
    /// Stall window before the watchdog fires: 120 s with zero counter movement
    /// while Syncing. The slowest legitimate counter gap observed in the field is
    /// ~36 s (iPad A10 worst chunk), so 120 s is comfortably out of reach for a
    /// healthy sync. `internal` so tests can reference the constant.
    static let stallWatchdogThresholdSeconds: TimeInterval = 120

    // ── [MOB-1850] Stall recovery: restart the pass, don't only log it ─────────
    // The watchdog above proved the failure mode is real and self-inflicted damage is not: a
    // stalled pass is a dead transport, and re-opening the engine handle against the same
    // endpoint fixes it. So the SDK now restarts the pass itself rather than leaving every host
    // to reimplement the same recovery. The restart is bounded on both axes — a cap per handle
    // and a doubling wait between attempts (the pure policy is `stallRecoveryDecision`) — because
    // the poll loop re-decides every 2 s and the stall fact stays true across ticks.
    //
    // A `.syncStalled` event accompanies every decision so the host can see what the SDK is
    // doing: attempt 1 is the SDK reconnecting uncontested, later attempts say the reconnect is
    // not sticking, and the give-up event says the SDK has stopped trying.

    /// How many times a stalled pass may be restarted before the SDK gives up for this handle.
    /// The budget is per HANDLE, so a `switchTo`, a `wipe` or an app-driven `start()` hands the
    /// new handle a fresh one — a different server deserves its own three chances.
    /// `internal` so tests can reference the constant, like `stallWatchdogThresholdSeconds`.
    static let maxStallRestartsPerHandle = 3
    /// The first backoff window after a recovery restart; it doubles per attempt. Three restarts
    /// have exactly two waits between them, so with the shipped cap the SDK waits at least 60 and
    /// then at least 120 seconds — the doubling never reaches a third window.
    ///
    /// "At least", because with the shipped constants the window is a floor rather than the
    /// binding constraint: a restart re-stamps `watchdogHandleStartedAt`, so the new pass cannot
    /// even be OBSERVED to stall until `stallWatchdogThresholdSeconds` (120 s) of its life have
    /// elapsed — at least as long as either reachable window. The cadence a field log shows is
    /// therefore ~120 s throughout, not 60 s and then 120 s. The floor is kept because it is the
    /// only bound that does not depend on the watchdog's threshold: it is what keeps a stall the
    /// SDK cannot fix from being met with one restart per 2 s poll tick, whatever that threshold
    /// becomes.
    static let stallRestartBackoffBase: TimeInterval = 60

    /// Recovery restarts already performed for the current handle. Reset with the watchdog
    /// whenever the handle changes (`switchTo`, `wipe`, an app-driven `start()`), NOT by the
    /// `start()` the recovery itself performs — see `resetStallWatchdog(resetRecoveryBudget:)`.
    private var stallRestartAttempts = 0
    /// When the last recovery restart fired, or nil while this handle has never been restarted
    /// (which is what makes the first restart immediate). Feeds the backoff window.
    private var lastStallRestartAt: Date?
    /// Whether the give-up event has been sent for this handle. Deliberately INDEPENDENT of
    /// `watchdogStallLogged`, which re-arms the moment any counter moves: a pass that flickers
    /// back to life for one tick and stalls again must not re-announce the give-up on every
    /// subsequent tick, because the budget it exhausted is still exhausted.
    private var stallGaveUpReported = false
    /// Whether a recovery restart has been requested and not yet finished. Guards against a second
    /// restart being asked for by the next poll tick, and — through `passIntendedRunning` — tells an
    /// account mutation that a pass is wanted even while the wallet momentarily has none.
    /// [MOB-1850] Set at REQUEST time by `requestStallRecovery`, cleared by the queued operation's
    /// `defer`, so it covers the whole span including the wait for the queue.
    private var stallRecoveryInFlight = false
    /// [MOB-1850] Which PASS the engine is currently living for. Every lifecycle operation bumps it
    /// as its first act on the queue — an app-driven start, a stop teardown, a switch, an account
    /// import or delete, a rewind, a wipe, and the recovery restart — so the number changes exactly
    /// when the answer to "whose engine is this?" changes.
    ///
    /// It replaces the old `stopGeneration`, which counted only teardowns and which the recovery
    /// re-read after each of its own suspension points. That was a check on the wrong thing at the
    /// wrong time: a poll tick captured the counter AFTER a stop had already bumped it, so the tick
    /// it produced looked current to every guard downstream and restarted a synchronizer the app had
    /// deliberately stopped. Now a tick captures this number when it BEGINS and re-validates it
    /// after every suspension, and the recovery validates it once, before it touches anything.
    ///
    /// Only equality is ever asked of it, so the fact that a single queued operation may bump it
    /// twice (once on entry, once again through the `startImpl` it performs) costs nothing.
    private var passGeneration = 0
    /// Bumped by the two operations that stop a pass and bring none of their own back up: the
    /// deliberate `stop()` a host asks for, and `wipe()`. [MOB-1850] Not absolutely, though: a
    /// `wipe()` the engine refuses for a non-quiescent stop restarts the pass right after this
    /// very bump, so the counter ends up bumped either by an operation that brings nothing back
    /// up or by one that was refused and restarted — a recovery decided once that restart lands
    /// still captures the already-bumped value, not the one the bump was meant to retire.
    ///
    /// `passGeneration` cannot tell those apart from a takeover: a switch, an account import or
    /// delete and a rewind bump it too, and every one of them restarts a pass afterwards. So a
    /// recovery asks THIS counter whether the pass it was decided for is meant to stay down — a
    /// moved stop request means the app really does want a stopped (or wiped) synchronizer, while a
    /// mere takeover means the taking-over path owns the pass and a recovery restart would either
    /// duplicate it or fight it.
    private var stopRequestGeneration = 0
    /// `stopRequestGeneration` as it stood when the in-flight recovery was decided; meaningful
    /// only while `stallRecoveryInFlight`, and read only by `passIntendedRunning`. Captured at the
    /// decision rather than inside the restart, so a stop landing between the two is visible: an
    /// account mutation that takes the queue in that window must not conclude that a pass is wanted
    /// when a deliberate stop has already retired the recovery that wanted it.
    private var stallRecoveryStopRequestGeneration = 0

    /// Whether a sync pass is MEANT to be up, which is not the same question as `isRunning`.
    ///
    /// A stall recovery clears `isRunning` for the length of its teardown and reopen, and every
    /// "stop, mutate the wallet, restart it if it was running" path samples that flag to decide
    /// whether to restart. Sampling it during that window reads a mid-restart wallet as an idle
    /// one, and the outcome is a wallet with no pass at all: the path mutates, reopens and skips
    /// its restart, while the recovery — whose generation that same path has just retired —
    /// abandons on the grounds that someone else is bringing a pass up. Reading the INTENT closes
    /// that hole: a recovery in flight means a pass is wanted, whatever `isRunning` says today.
    ///
    /// [MOB-1850] The lifecycle queue closes the same hole from the other side: a mutation queued
    /// behind a recovery no longer samples anything mid-restart, because the recovery has finished
    /// by the time the mutation runs. The intent term still matters for the other order — a
    /// mutation that took the queue while a recovery was merely REQUESTED reads `stallRecoveryInFlight`,
    /// which the poll tick sets at request time, and correctly concludes that a pass is wanted.
    ///
    /// Unless a deliberate stop has retired that recovery in the meantime. It is then on its way
    /// to abandoning and the pass is meant to stay down, so restarting it would undo the stop.
    private var passIntendedRunning: Bool {
        isRunning || (stallRecoveryInFlight && stallRecoveryStopRequestGeneration == stopRequestGeneration)
    }

    // ── [#1975] Background transaction resubmission ────────────────────────────
    // Parity with the old pipeline's `TxResubmissionAction`, which ran once per sync pass:
    // unmined, unexpired transactions are re-broadcast through their recorded submit plans,
    // and plans whose transactions expired are pruned. `SlipstreamSynchronizer` has no action
    // list, so the poll loop drives it — `tickPoll` asks `maybeRunTxResubmission` on every
    // 2 s tick and the guards below decide.
    //
    // Two cadences, deliberately: the CHECK runs at most every
    // `resubmissionCheckInterval` (60 s — it walks the transaction table and the plan store),
    // while the actual re-broadcast is throttled to 300 s INSIDE `TxResubmitter`
    // (`Constants.thresholdToTrigger`, shared with the old pipeline). The prune runs on every
    // check. This host duplicates neither number.
    //
    // Every lifecycle request (start, stop, switch, restart, wipe, prepare's engine step, account
    // import and delete, rewind, stall recovery, Tor retirement) cancels through the nonisolated
    // owner before it joins the queue. A Tor transition cancels when it is requested; its route
    // fence makes later passes fail admission quickly. The lifecycle turn still drains actual
    // retry work before it may publish a new route or remove files.
    // Generation ownership also covers cancellation between task creation and installation.
    // Only the fired task clears its actor handle after its queued work has unwound.
    //
    // The driver is also gated on the CALLER's cancellation (`isCancelled`, defaulted to
    // `Task.isCancelled` so it is evaluated in the caller's task context). `stopPolling()`
    // cancels `pollTask` without awaiting it, and teardown then suspends (`engine.stop()`,
    // `engine.close()`), so a `tickPoll` that was suspended mid-tick can RESUME inside the
    // teardown and walk on to this driver. Without that gate a wipe could spawn a fresh,
    // uncancelled check that reads `data.db` and re-creates the submit-plan database SQLite
    // just deleted (a connect resurrects the file), undoing [#1976] a few milliseconds later.
    /// Wall-clock stamp (`timeIntervalSince1970`) of the last check the driver FIRED; 0 = never.
    private var lastResubmissionCheckTime: TimeInterval = 0
    /// The in-flight check, if any. Doubles as the "one at a time" guard: a slow submit round
    /// must never be joined by a second concurrent pass over the same transactions.
    private var resubmissionTask: Task<Void, Never>?
    private nonisolated let retryCancellation: RetryCancellationOwner
    /// How often the poll loop may run a resubmission check: 60 s (the poll tick is 2 s).
    /// `internal` so tests can reference the constant, like `stallWatchdogThresholdSeconds`.
    static let resubmissionCheckInterval: TimeInterval = 60

    // [v2.1 E-3] The host-side summary cache is GONE: the engine caches the summary itself
    // (E-1) and the warm-start emissions it fed read the truthful-from-open snapshot instead.
    // [MOB-1850] Every pass-owning lifecycle operation runs here, one
    // at a time and in the order it was asked for. It generalises the `PendingStopSlot` it replaces:
    // that slot ordered stops against the next `start()`, which was the one instance of the problem
    // that had been found; this queue orders ALL of them, so a teardown can never interleave with a
    // start and an account mutation's stopped interval can never be entered by another operation.
    // A plain `let` of a Sendable lock-guarded object — reachable from the nonisolated `stop()`,
    // `rewind()` and `wipe()` as well as from the actor.
    private let lifecycle = LifecycleQueue()
    private let torTransition: TorRouteTransition
    private nonisolated let routeAdmission: TorNetworkAdmission
    private var torIntendedRunning: Bool?
    private var retiredTorRouteGeneration: UInt64?
    /// [#1755] Mirrors the wallet's deep-recovery state. Seeded from the persisted summary at
    /// prepare()/start(); ENGINE-OWNED during a run (tickPoll adopts `snap.isRecovering`, which embeds
    /// the terminal fail-safe latch — Done/Error force it 0). Drives the "Restoring"
    /// LABEL and the Activity gate: the Activity is gated PER-TRANSACTION by the `ext_slipstream_v_tx_reconciled`
    /// view (not held wholesale), so reconciled txs surface immediately while only the provisional ones
    /// wait. (Balance is NOT special-cased — live is correct on a fresh restore; see tickPoll.) Tracks the
    /// LIVE signal, so it self-corrects across rewind / truncate / stop.
    private var currentlyRecovering = false {
        didSet {
            // [#1755] Log only true⇄false transitions (every write site funnels through here). One line
            // per restore proves the engine's recovery→catch-up flip and the "Restoring"→"Syncing" label.
            guard currentlyRecovering != oldValue else { return }
            initializer.logger.info(
                currentlyRecovering
                    ? "[slipstream] recovery ACTIVE — restore backfill in progress (isRecovering=true)"
                    : "[slipstream] recovery COMPLETE — switching to catch-up sync (isRecovering=false)",
                file: #file,
                function: #function,
                line: #line
            )
        }
    }

    /// True while the [#1591] stale-tip mask is zeroing spendable — surfaced to clients as
    /// `SynchronizerState.isSpendableMasked`, which is the only signal that separates "cannot
    /// spend" from "not willing to say yet". [MOB-1852] Written by the poll loop's own tick,
    /// immediately before it emits, from the SAME flag value that emission's balances carry —
    /// never as a side effect of `walletBalanceSnapshots()` merely being called. It used to be
    /// the latter: a standalone caller (`getAccountsBalances()`) overwrote this on every call,
    /// which could desynchronize it from whatever balances the NEXT tick actually published.
    /// Mirrors `currentlyRecovering` above, including its transition logging.
    private var currentlySpendableMasked = false {
        didSet {
            // Both edges are logged, so the mask window can be measured straight off the log —
            // and a stall shows up as an APPLIED with no LIFTED after it. Transition-only: the
            // mask is re-evaluated per poll tick, so logging every evaluation would bury it.
            guard currentlySpendableMasked != oldValue else { return }
            initializer.logger.info(
                currentlySpendableMasked
                    ? "[#1591] stale-tip mask APPLIED — spendable hidden until the tip refreshes"
                    : "[#1591] stale-tip mask LIFTED — spendable is authoritative again",
                file: #file,
                function: #function,
                line: #line
            )
        }
    }

    // [v2.1 E-5] `forceCounterProgressUntilDone` is GONE: the ENGINE re-baselines its
    // session progress floor when the scan scope expands (an import with an older birthday,
    // a rewind), so the blessed `progressPermille` reads the re-scan as a genuine climb by
    // itself — no host-side floor bypass.

    // ── Init ───────────────────────────────────────────────────────────────────

    /// Creates a `SlipstreamSynchronizer` instance.
    /// - Parameters:
    ///   - initializer: the same `Initializer` used for `SDKSynchronizer`; the
    ///     `SlipstreamSynchronizer` writes to the same `data.db` and uses the same
    ///     `ZcashRustBackend` for all data-model queries.
    ///   - alternateEndpoints: [v0.7 P1b] the host's full known-server list (the
    ///     selected `initializer.endpoint` may be in it — the engine dedupes).
    ///     Non-empty ⇒ every sync pass opens with a ~1 s parallel health probe
    ///     (commit to the healthiest server for the pass) and arms mid-pass
    ///     wire-collapse failover. Empty (the default) ⇒ single-server behavior,
    ///     exactly as before. Ignored on Tor passes (probe/failover dial direct,
    ///     which would bypass the circuit).
    public init(initializer: Initializer, alternateEndpoints: [LightWalletEndpoint] = []) {
        self.init(
            initializer: initializer,
            alternateEndpoints: alternateEndpoints,
            engine: SlipstreamEngine(
                dbURL: initializer.dataDbURL,
                server: initializer.endpoint,
                alternates: alternateEndpoints
            )
        )
    }

    /// [MOB-1850] The injecting initializer, for tests only.
    ///
    /// The public initializer supplies a real `SlipstreamEngine` and the monotonic uptime clock,
    /// then calls straight through to here, so there is one construction path
    /// and a test's synchronizer is wired exactly like a shipped one. `alternateEndpoints` still
    /// arrives so the parameter list stays honest about what the engine was given, even though the
    /// engine itself is now the caller's.
    ///
    /// `internal` (not `private`) so `@testable` tests can hand in a gated fake and drive the
    /// lifecycle deterministically — see `SlipstreamEngineControlling` for why that seam exists.
    init(
        initializer: Initializer,
        alternateEndpoints: [LightWalletEndpoint],
        engine: any SlipstreamEngineControlling,
        torTransition: TorRouteTransition = TorRouteTransition(),
        retryCancellation: RetryCancellationOwner = RetryCancellationOwner(),
        makeEndpointService: @escaping (LightWalletEndpoint, TorClient, SDKFlags, NetworkType) -> LightWalletService = Dependencies.makeLightWalletService,
        torHTTPUptime: @escaping @Sendable () -> UInt64 = { DispatchTime.now().uptimeNanoseconds },
        restoreAnchor: @escaping SlipstreamAnchorResolver = { isRestore, birthday, fallbackCheckpoint, server, network, torDirPath in
            await SlipstreamEngine.restoreAnchor(
                isRestore: isRestore,
                birthday: birthday,
                fallbackCheckpointHeight: fallbackCheckpoint,
                server: server,
                network: network,
                torDirPath: torDirPath
            )
        }
    ) {
        // Dependencies installs the binding before Initializer eagerly captures its downloader.
        // Adopt it before constructing the encoder, broadcaster, or resubmitter. An injected raw
        // service is wrapped here as well, and its initializer downloader is rebound to it.
        let endpointService = initializer.lightWalletService as? RebindingLightWalletService
            ?? RebindingLightWalletService(service: initializer.lightWalletService)
        self.retryCancellation = retryCancellation
        self.endpointService = endpointService
        self.makeEndpointService = makeEndpointService
        initializer.lightWalletService = endpointService
        initializer.container.register(type: LightWalletService.self, isSingleton: true) { _ in endpointService }
        initializer.container.register(type: BlockDownloaderService.self, isSingleton: true) { di in
            BlockDownloaderServiceImpl(service: endpointService, storage: di.resolve(CompactBlockRepository.self))
        }
        initializer.blockDownloaderService = initializer.container.resolve(BlockDownloaderService.self)
        self.torTransition = torTransition
        self.routeAdmission = initializer.container.resolve(SDKFlags.self).routeAdmission
        self.engine = engine
        self.torHTTPUptime = torHTTPUptime
        self.restoreAnchor = restoreAnchor
        self.healthOwner = OHTTPHealthBinding(endpoint: initializer.endpoint)
        self.initializer = initializer
        self.currentEndpoint = initializer.endpoint
        self.transactionRepository = initializer.transactionRepository
        self.transactionEncoder = WalletTransactionEncoder(initializer: initializer)
        let eventSubjectRef = eventSubject
        let stateSubjectRef = stateSubject

        let logger = initializer.logger

        // `[weak initializer]` breaks the initializer -> container -> closure -> initializer cycle
        // (`initializer` owns `container`, and `container` would otherwise hold this closure -- and
        // therefore `initializer` -- for its own lifetime). The `nil` branch is unreachable: this
        // closure only ever runs synchronously from `resolve`, on the next line, while `initializer`
        // is still alive; by the time anything could resolve this singleton again, `resolve` has
        // already cached the instance and will not invoke the factory a second time. Mirrors
        // `SDKSynchronizer.init`'s registration exactly (a strong capture here is a known,
        // review-flagged retain cycle -- B-1 in the round's review).
        initializer.container.register(type: OrchardMigrationHost.self, isSingleton: true) { [weak initializer] _ in
            guard let initializer else {
                preconditionFailure("OrchardMigrationHost resolved after its Initializer was released")
            }
            return OrchardMigrationHost(initializer: initializer)
        }
        self.migrationHost = initializer.container.resolve(OrchardMigrationHost.self)

        let transactionEncoderRef = WalletTransactionEncoder(initializer: initializer)
        // [#1976] Resolved once here (it's a singleton) and stored on `self` so `wipeImpl(_:)`
        // can wipe it directly; the same instance is handed to `SDKBroadcaster` below.
        self.submitPlanStore = initializer.container.resolve(SubmitPlanStoring.self)
        // [#1975] Same container, same singletons the old pipeline's `TxResubmissionAction`
        // resolves — so both synchronizers resubmit through one implementation.
        self.txResubmitter = TxResubmitter(
            container: initializer.container, routeAdmission: routeAdmission
        )
        // [#1755] zcash #1757 (multiserver submission) reworked SDKBroadcaster's init: it now
        // takes submitPlanStore + multiEndpointSubmitter (resolved from the container, same as
        // SDKSynchronizer) and no longer takes sdkFlags. Mirror SDKSynchronizer exactly.
        self.broadcasterStorage = SDKBroadcaster(
            transactionEncoder: transactionEncoderRef,
            initializer: initializer,
            logger: logger,
            eventSubject: eventSubjectRef,
            submitPlanStore: submitPlanStore,
            multiEndpointSubmitter: initializer.container.resolve(MultiEndpointSubmitter.self),
            transactionRepository: initializer.transactionRepository,
            chainTip: { stateSubjectRef.value.latestBlockHeight },
            statusCheck: {}
        )
    }

    // ── prepare ────────────────────────────────────────────────────────────────

    /// Initialises the wallet database (same as `SDKSynchronizer.prepare`) and opens the
    /// engine handle.  Handles `SeedRequired` migrations identically to `SDKSynchronizer`.
    ///
    /// After a `wipe()`, provisioning uses the server a `switchTo(endpoint:)` recorded since the wipe and
    /// before this call, or without one the server in use before the wipe. The engine is opened in turn
    /// with switches, at the server recorded when its turn comes: a switch made during provisioning still
    /// decides the server it opens at, and one made while it is opening waits for it and then moves the
    /// engine.
    public func prepare(
        with seed: [UInt8]?,
        walletBirthday: BlockHeight?,
        name: String,
        keySource: String?
    ) async throws -> Initializer.InitializationResult {
        // Parity with `SDKSynchronizer.prepare`: an Initializer whose storage URLs were refused cannot
        // be prepared.
        if let initialisationError = initializer.urlsParsingError {
            throw initialisationError
        }
        // A custom network the Rust core refused is not registered: nothing can be prepared on it.
        if let customNetworkRefusal = initializer.customNetworkRefusal {
            throw customNetworkRefusal
        }
        torTransition.invalidate()
        torIntendedRunning = nil
        // Provisioning owns a route before capture, but releases it before entering the lifecycle
        // queue: a Tor transition in that queue must be able to drain this already-admitted work.
        let initialized = try await routeAdmission.withLease {
            // [v2.1 E-6] Route init-time provisioning (restore recover_until / new-wallet tree
            // state) through the engine's `restore_anchor` primitive — the offline fallback
            // policy and Tor privacy live ENGINE-side, one implementation for every host. The
            // legacy `SDKSynchronizer` path never sets this and keeps its frozen inline fetch.
            //
            // Read here, before the engine step takes its turn on the lifecycle queue, on purpose: the
            // anchor is wanted by `initializer.initialize` below, which runs outside the queue. A switch
            // that lands between this read and the engine step therefore provisions from the server
            // recorded when `prepare` began and opens the engine at the one recorded when the step's turn
            // comes (`SlipstreamWipeEndpointTests`). Queueing the anchor fetch as well would hold every
            // switch for the whole of provisioning; the two servers differing in that window is accepted.
            let anchorServer = currentEndpoint
            try OHTTPEndpoints.checkGatewayNetwork(host: anchorServer.host, network: initializer.network.networkType)
            let anchorNetwork = initializer.network
            let anchorTorDir = await slipstreamTorDirPath()
            let resolveAnchor = restoreAnchor
            initializer.slipstreamAnchorSource = { isRestore, birthday, fallbackCheckpoint in
                await resolveAnchor(
                    isRestore,
                    birthday,
                    fallbackCheckpoint,
                    anchorServer,
                    anchorNetwork,
                    anchorTorDir
                )
            }
            return try await initializer.initialize(
                with: seed,
                walletBirthday: walletBirthday,
                name: name,
                keySource: keySource
            )
        }
        if case .seedRequired = initialized { return .seedRequired }
        // The engine step is one lifecycle operation, in turn with every switch. A switch queued before
        // it has already recorded its server, and the step opens the engine at what is recorded when
        // its turn comes. A switch made while it runs waits for it and then moves the engine, so the
        // engine ends on the server of the last switch. Were the step to run outside the queue, a
        // switch overlapping its reopen would only record its server, because the engine counts as
        // closed until the reopen returns, and `prepare` would end with the engine on a server other
        // than the recorded one.
        try await retryCancellation.cancel {
            lifecycle.enqueueThrowing { try await self.openEngineOnLifecycleQueue() }
        }.value
        // [v2.1 E-3] The snapshot is truthful FROM OPEN: the engine seeds `isRecovering`,
        // the permille floor, the persisted chain tip and spendability from the wallet DB
        // (the same inputs the first suggest round would use), so the cold-launch emission
        // is a trivial snapshot→state mapping — the summary-derived warm-start math this
        // block used to carry (summaryProgress/isRecovering(summary)) is deleted. Balances
        // still come from the unified summary (recovery-safe at every phase, D-1/E-1).
        let snap = await engine.snapshot()
        currentlyRecovering = snap?.isRecovering == 1
        let summaries = await walletBalanceSnapshots()
        let summary = summaries.visible
        // [MOB-1852] From this call's OWN tuple, never from `currentlySpendableMasked`: this
        // emission's balances are `summary?.accountBalances ?? [:]` — freshly computed here, not
        // carried over from anywhere — so the flag describing them must come from the same place.
        // `false` alongside the `[:]` fallback: with no summary at all there is nothing to hide.
        stateSubject.send(SlipstreamSynchronizer.initialState(
            snapshot: snap,
            accountsBalances: summary?.accountBalances ?? [:],
            localAccountsBalances: summaries.local ?? [:],
            fullyScannedHeight: summary?.fullyScannedHeight,
            syncSessionID: UUID(),
            isSpendableMasked: summaries.isSpendableMasked ?? false
        ))
        return .success
    }

    /// The queued body of `prepare`'s engine step. It reads `currentEndpoint` and `engineClosedByWipe`
    /// here, in its own turn, so what it sees is what every switch queued before it left behind.
    private func openEngineOnLifecycleQueue() async throws {
        let healthTransition = healthEngineClosed ? healthOwner.beginTransition() : nil
        defer {
            if let healthTransition { healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint) }
        }
        if engineClosedByWipe {
            // The engine still holds the server it had before the wipe: a switch since then only
            // recorded the next one. `reopen` binds the fresh handle to the recorded server; the
            // close it starts with has nothing to free, because the wipe already closed the handle.
            try await engine.reopen(server: currentEndpoint, network: initializer.network)
            // Only a reopen that returned ends the window. One that threw leaves the engine closed
            // and the flag set, so the next `prepare` reopens it and a switch still only records.
            engineClosedByWipe = false
        } else {
            try await engine.open(network: initializer.network)
        }
        healthEngineClosed = false
    }

    // ── start ──────────────────────────────────────────────────────────────────

    /// Starts a Slipstream sync pass.
    /// The account is already imported in `data.db` from `prepare`, so UFVK is passed as `nil`
    /// (keyless update — engine calls `ensure_account` only when `ufvk=Some`).
    public nonisolated func start(retry: Bool = false) async throws {
        // [MOB-1850] On the lifecycle queue, like every other pass-owning operation. A start that
        // follows a stop therefore runs after that stop's teardown has finished — the stop-before-start
        // ordering contract `pendingStop` used to hold up by hand — and, more importantly, a start
        // cannot land in the middle of a switch, a wipe or an account mutation's stopped interval.
        try await retryCancellation.cancel {
            lifecycle.enqueueThrowing {
                try await self.startImpl(retry: retry, resetRecoveryBudget: true)
            }
        }.value
    }

    /// The queued body of `start(retry:)`, and the restart every other lifecycle operation performs
    /// for itself.
    ///
    /// Never call this from outside a queued operation, and never call the public `start(retry:)`
    /// from inside one: the queued call would wait for a queue its own operation is holding.
    ///
    /// - Parameters:
    ///   - retry: unused by this engine; kept for `Synchronizer` parity.
    ///   - resetRecoveryBudget: whether this start also clears the per-handle stall-recovery budget.
    ///     True when the app is starting a run of its own or a takeover is bringing up a new handle;
    ///     false for the `startImpl` a recovery restart performs, because that budget is what bounds
    ///     the restart calling it, and clearing it would make the cap unreachable.
    private func startImpl(
        retry: Bool,
        resetRecoveryBudget: Bool,
        routeTransition: Bool = false,
        torRequest: TorTransitionRequest? = nil,
        torStartup: (any SlipstreamTorStartupControlling)? = nil
    ) async throws {
        // T8.3 (T5.5 wart fix): a start() before prepare() must throw
        // .synchronizerNotPrepared — parity with SDKSynchronizer.start
        // (SDKSynchronizer.swift:189-192). Without this guard, start() reached
        // engine.start() on a nil handle and surfaced the internal
        // .rustSlipstreamNotOpen the user saw at launch. This makes that internal
        // error unreachable via the public Synchronizer API (it is kept only for
        // direct SlipstreamEngine misuse, covered by its own test).
        guard latestState.internalSyncStatus.isPrepared else {
            throw ZcashError.synchronizerNotPrepared
        }
        if !routeTransition,
           routeAdmission.selectedTor || routeAdmission.isFenced || pendingEndpointReconciliation != nil {
            let request = makeTorTransition(
                enabled: routeAdmission.selectedTor,
                startsSync: true,
                resetRecoveryBudget: resetRecoveryBudget
            )
            guard request.startsSync else { throw TorTransitionState.Failure.routeUnavailable }
            do {
                try await request.apply()
            } catch {
                await request.waitUntilOwnerFinishes()
                throw error
            }
            return
        }
        // A stopped or failed route request retains its fail-closed fence. Ordinary resume
        // above revalidates the latest intent under a fresh owner before networking is admitted.
        guard routeTransition || !routeAdmission.isFenced else {
            throw TorTransitionState.Failure.routeUnavailable
        }
        // Migration privacy gate — parity with SDKSynchronizer.start's `.stopped, .synced,
        // .disconnected, .error` branch: a sync session must not start while a migration
        // submission is still in flight. Only blocks a NEW start(); an already-running
        // engine is unaffected (this synchronizer has no separate "already syncing" branch to skip
        // into, unlike SDKSynchronizer's status switch), and stop() is untouched.
        if await migrationHost.isSyncBlocked() {
            throw ZcashError.migrationSyncBlocked
        }
        // [MOB-1850] Past the two refusals, so this start really is taking the pass over: every tick
        // decided for the previous one is retired here, before the first engine call. A start that
        // refused to run takes nothing over and retires nothing — it would otherwise cost the
        // running pass one silent poll tick every time a host started an already-started
        // synchronizer, or started one behind the migration gate.
        passGeneration += 1
        let birthday = BlockHeight(initializer.walletBirthday)
        // [v2.1 Phase 2] Tip freshness ([#1591]) is ENGINE-OWNED (snapshot.tipFresh, E-2):
        // the FFI start() captures the refresh baseline and keeps freshness across a stop→start
        // hop shorter than 1.6 target block intervals (120 s before NU7, 40 s from it) — the
        // SDKFlags.sdkStarted()/chainTipAtRunStart parity machinery this block used to carry is
        // deleted.
        // B4: a new run starts with a fresh stall-watchdog window. [MOB-1850] The recovery
        // BUDGET only resets when the app is starting a run of its own: the stall recovery
        // restarts the pass by calling this very method, and letting that call clear the
        // attempt count would make the cap unreachable and the restart loop unbounded. The caller
        // says which it is — a flag beats the old `!stallRecoveryInFlight` inference, which could
        // not tell a recovery's own restart from an app start that merely happened to overlap one.
        resetStallWatchdog(resetRecoveryBudget: resetRecoveryBudget)
        // TODO: [#1755] Consider passing ufvk=Some after T4.4 integration tests confirm
        //   idempotency. Current strategy: ufvk=nil (keyless) since prepare() already
        //   imported the account and stored its birthday treestate.
        let slipstreamTorDir = await slipstreamTorDirPath()
        if let torStartup, let torDir = slipstreamTorDir, let torEngine = engine as? any SlipstreamTorStarting {
            try await torEngine.startTor(birthday: birthday, torDir: torDir, startup: torStartup)
            try await torStartup.waitUntilReady()
        } else {
            try await engine.start(ufvk: nil, birthday: birthday, torDir: slipstreamTorDir)
        }
        if torStartup != nil { return }
        try await publishStartedPass(request: torRequest)
    }

    private func publishStartedPass(request: TorTransitionRequest? = nil) async throws {
        if let request { try torTransition.check(request) }
        // [v2.1 E-3] Warm start emission straight off the truthful snapshot: the engine
        // seeded the permille floor / recovery flag / persisted tip at open(), so this
        // state needs no summary math. A wallet that was synced when its last pass stopped
        // reads 100% here, on a launch or a return from the background; a catch-up of more
        // than 100 blocks drops to its own low reading at the pass's first scheduling round.
        // A wallet opened mid-catch-up reads 0 here; one resumed on the same handle reads its
        // catch-up's earlier position. Balances, and the mask flag describing them, carry
        // over from the last state — read from `latestState` rather than `currentlySpendableMasked`,
        // which the reentrant actor may have already moved past this snapshot's balances (e.g. a
        // concurrent `getAccountsBalances()` call between the `await` above and here).
        // The carried balances may predate the engine's own mask, though: a pass that starts
        // without a confirmed tip (after a stop longer than the freshness window, a reopen on a new
        // server or after a stall, or a wallet's first start) masks every live balance read from
        // then on. Those balances are masked here, with the flag, so this state never reports
        // unmasked balances while a read against the same engine would mask them. An empty carried
        // set raises the flag too, on purpose, unlike `prepare`'s no-summary state: the engine is
        // known to be masked here, and a client must not pair "not masked" with a masked read.
        // Balances that are already masked carry over as they are, even when the engine is fresh
        // again, until the next tick lifts the mask with a fresh read; masking them a second time
        // would lose the transparent amount the first mask moved into `awaitingResolution`.
        let snap = await engine.snapshot()
        if let request { try torTransition.check(request) }
        isRunning = true
        startPolling()
        currentlyRecovering = snap?.isRecovering == 1
        let masksCarriedBalances = Self.spendableMasked(by: snap) && !latestState.isSpendableMasked
        stateSubject.send(SynchronizerState(
            syncSessionID: UUID(),
            accountsBalances: masksCarriedBalances
                ? latestState.accountsBalances.mapValues { $0.withSpendableMasked() }
                : latestState.accountsBalances,
            localAccountsBalances: latestState.localAccountsBalances,
            internalSyncStatus: .syncing(
                Float(snap?.progressPermille ?? 0) / 1000,
                (snap?.spendableHint ?? 0) != 0
            ),
            latestBlockHeight: (snap?.chainTip).flatMap { $0 != 0 ? BlockHeight($0) : nil }
                ?? latestState.latestBlockHeight,
            // MOB-1912: carry the last known scanned height, as every in-pass state does. Without
            // it the client sees `fullyScannedHeight == 0` next to a real chain tip and reads the
            // whole chain as unsynced for the moment before the first in-pass state.
            fullyScannedHeight: latestState.fullyScannedHeight,
            isRecovering: currentlyRecovering,
            isSpendableMasked: latestState.isSpendableMasked || masksCarriedBalances
        ))
    }

    // ── stop ───────────────────────────────────────────────────────────────────

    /// Waits for earlier lifecycle operations and this stop's teardown to finish.
    /// A returned engine stop may still report non-quiescence, as for `stop()`.
    public nonisolated func stopAndWait() async {
        await retryCancellation.cancel {
            torTransition.invalidate()
            return lifecycle.enqueue { await self.stopImpl() }
        }.value
    }

    /// Stops the in-flight sync.
    ///
    /// The protocol member is synchronous, so on the actor it is `nonisolated`: it appends the
    /// isolated teardown to the lifecycle queue SYNCHRONOUSLY and returns. The observable state
    /// change (`.stopped` emission) lands moments later, once whatever is ahead of it on the queue
    /// has finished.
    ///
    /// [MOB-1850] "Once whatever is ahead has finished" is the whole semantics, and it is
    /// deliberate. A stop asked for while a stall recovery is bringing a pass up does not race that
    /// recovery and does not abandon it — it waits, and then stops the pass the recovery started.
    /// A deliberate stop stays authoritative; it simply becomes the last word rather than a
    /// competing one. This also keeps `stopRequestGeneration`'s bump where the stop actually
    /// happens, so a recovery still in the queue behind it sees the request and abandons instead.
    public nonisolated func stop() {
        retryCancellation.cancel {
            torTransition.invalidate()
            lifecycle.enqueue { await self.stopImpl() }
        }
    }

    /// The queued body of `stop()`.
    private func stopImpl() async {
        torIntendedRunning = nil
        // [MOB-1850] This teardown owns the engine now: retire every tick decided for the pass it
        // is taking down, before anything else happens.
        passGeneration += 1
        isRunning = false
        // [MOB-1850] The bump of the stop-REQUEST generation. `passGeneration` above says the
        // engine changed hands, which a switch, an import, a delete and a rewind all do too — and
        // every one of them brings a pass of its own back up. This counter separately records that
        // a stop was ASKED FOR, which is what a recovery queued behind this teardown needs in order
        // to tell "the app stopped me" from "another path took the engine over".
        stopRequestGeneration += 1
        stopPolling()
        // Earlier checks have drained on this queue. Cancel any later queued check; the fired
        // task remains the single owner that clears its handle (see the driver block).
        resubmissionTask?.cancel()
        // T8.3 (T5.5 wart fix): only emit .stopped if we were prepared. stop() on an
        // unprepared synchronizer (Zodl calls it unconditionally on didEnterBackground,
        // RootInitialization.swift:75-76) must NOT forge isPrepared by moving
        // .unprepared → .stopped — that springs the start-before-prepare wart on the
        // next foreground start(). The sdkStopped()/engine.stop() side effects below
        // stay unconditional (engine.stop() on a nil handle is a no-op). Mirrors
        // SDKSynchronizer.stop ordering (SDKSynchronizer.swift:243-249).
        publishStoppedState()
        // [v2.1 Phase 2] Re-masking after a stop is ENGINE-OWNED: the FFI stop() stamps the
        // moment, and a start() more than 1.6 target block intervals later (120 s before NU7,
        // 40 s from it) re-masks via snapshot.tipFresh (E-2).
        // [MOB-1850] Nothing is stacked on this stop — no wallet write, no second handle — so a
        // non-quiescent one changes nothing here beyond what a reader of the logs should know:
        // the pass is stopped either way, and an engine writer that outlives it has only the
        // engine's own file to finish with. [MOB-2184] This uses the ordinary stop because the
        // host is not changing the wallet. Both stops request interruption between blocks and
        // leave unfinished scan work for the next session to retry.
        let report = await engine.stop()
        if let reason = report.refusalReason {
            initializer.logger.warn(
                "SlipstreamSynchronizer.stop: the engine reported a non-quiescent stop: \(reason)",
                file: #file,
                function: #function,
                line: #line
            )
        }
    }

    private func publishStoppedState() {
        if latestState.internalSyncStatus.isPrepared {
            stateSubject.send(SynchronizerState(
                syncSessionID: latestState.syncSessionID,
                accountsBalances: latestState.accountsBalances,
                localAccountsBalances: latestState.localAccountsBalances,
                internalSyncStatus: .stopped,
                latestBlockHeight: latestState.latestBlockHeight,
                fullyScannedHeight: latestState.fullyScannedHeight,
                // Balances carry over verbatim here, so their masked-ness must carry with them
                // rather than silently reading as authoritative.
                isSpendableMasked: latestState.isSpendableMasked
            ))
        }
    }

    /// Test-only seam: overrides `latestState`'s `internalSyncStatus` directly, without touching the
    /// engine, the poll loop, or the lifecycle queue. `internal` (not `private`) so `@testable` tests can
    /// drive the actor into a specific status (e.g. `.disconnected` to satisfy `start(retry:)`'s
    /// `isPrepared` guard, or `.syncing` to exercise `throwIfSyncingForMigrationBroadcast()`)
    /// deterministically and instantly. `SDKSynchronizer` has an analogous production-code seam
    /// (`updateStatus(_:updateExternalStatus:)`) that its own tests reuse; `SlipstreamSynchronizer` has
    /// no equivalent single choke point (state is written from several call sites directly), and the
    /// only other way to reach a non-`.unprepared` status is the real `prepare()`/`start()` pair --
    /// which opens a real engine handle and spawns the real poll loop, unsuitable for fast, isolated
    /// migration-group tests (see `SlipstreamSynchronizerMigrationTests`: driving `.syncing` through a
    /// real `start()` left a background poll task whose `tickPoll()` → `engine.walletSummary()` call
    /// can run long against an unreachable server -- documented as unsafe "mid-scan" on `walletSummary()`
    /// itself -- and that in turn blocked `engine.stop()` behind it, since both share the
    /// `SlipstreamEngine` actor; the resulting slow teardown bled into unrelated later tests).
    func setInternalSyncStatusForTesting(_ status: InternalSyncStatus) {
        stateSubject.send(SynchronizerState(
            syncSessionID: latestState.syncSessionID,
            accountsBalances: latestState.accountsBalances,
            localAccountsBalances: latestState.localAccountsBalances,
            internalSyncStatus: status,
            latestBlockHeight: latestState.latestBlockHeight,
            fullyScannedHeight: latestState.fullyScannedHeight,
            // Status-only transition: the balances are the previous ones, so their masked-ness is too.
            isSpendableMasked: latestState.isSpendableMasked
        ))
    }

    // ── Polling (D8) ──────────────────────────────────────────────────────────

    /// [T-Tor.3 / E-6] The engine's dedicated Tor state directory when Tor is enabled, else
    /// nil (direct). A subdir of the SDK's torDirURL, SEPARATE from the old SDK's TorClient
    /// dir (arti holds a state lock). Used by both `start()` (sync metadata circuits) and
    /// the provisioning-anchor calls (identifying fetches ride Tor with the same state).
    /// The engine syncs at full speed regardless — bulk block fetch stays direct.
    private func slipstreamTorDirPath() async -> String? {
        let sdkFlags = initializer.container.resolve(SDKFlags.self)
        guard await sdkFlags.torEnabled else { return nil }
        let dir = initializer.torDirURL.appendingPathComponent("slipstream", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        return dir.path
    }

    private func startPolling() {
        // REPLACES the loop, never adds one: a stall recovery's restart and a concurrent takeover's
        // both reach this, and two live loops would tick the same engine twice, decide two stall
        // recoveries and emit every state and event in duplicate.
        pollTask?.cancel()
        // [MOB-1850] The replacement gets its own number, and every tick it spawns carries it. The
        // cancel above does not retire the outgoing loop's last tick: a tick suspended inside an
        // engine call resumes whether its task is cancelled or not, and would otherwise go on to
        // emit state for a pass this loop's successor now owns.
        pollGeneration += 1
        let generation = pollGeneration
        pollTask = Task { [weak self] in
            while !Task.isCancelled {
                // End the loop when the synchronizer is gone — without this the orphaned
                // task would keep sleeping/looping forever after dealloc.
                guard let self else { return }
                await self.tickPoll(pollGeneration: generation)
                try? await Task.sleep(nanoseconds: 2_000_000_000)
            }
        }
    }

    private func stopPolling() {
        pollTask?.cancel()
        pollTask = nil
        // [v2.1 Phase 2] No host-side summary tasks to cancel — the engine owns the
        // refresh lifecycle (E-1); its background thread is handle-scoped and Arc-safe.
    }

    /// One poll tick, executed on behalf of exactly one pass and one poll loop.
    ///
    /// [MOB-1850] A tick suspends inside every engine call it makes, and the actor is reentrant, so
    /// a lifecycle operation can run to completion between two lines of this method. When it does,
    /// everything the tick has decided — the stall verdict, the state to publish, whether to
    /// re-fetch transactions — describes a pass that no longer exists. Acting on it is how a
    /// deliberately stopped synchronizer came back to life, and how a wiped wallet was told it was
    /// syncing.
    ///
    /// So the tick carries an identity and re-checks it after EVERY suspension: the pass it was
    /// scheduled for (`passGeneration`), the loop that scheduled it (`pollGeneration`), its own
    /// task's cancellation, and the fact that a pass is running at all. A tick that fails the check
    /// returns having done nothing — no watchdog update, no emission, no recovery request, no
    /// resubmission, no `foundTransactions`. Its successor, two seconds later, will see the world
    /// as it now is.
    ///
    /// - Parameter pollGeneration: the loop this tick belongs to, stamped by `startPolling()`.
    private func tickPoll(pollGeneration: Int) async {
        let owner = passGeneration

        /// Whether this tick still speaks for a live pass. Cheap, actor-isolated, and correct only
        /// immediately after it is called — which is why it is called after every `await`.
        func isCurrent() -> Bool {
            !Task.isCancelled && passGeneration == owner && self.pollGeneration == pollGeneration && isRunning
        }

        guard isCurrent(), let snap = await engine.snapshot() else { return }
        guard isCurrent() else { return }
        // [E-4] Ring hygiene only: the tx signal is the snapshot-carried `txSetVersion`
        // (loss-proof — a cumulative counter can't be evicted the way ring events can);
        // the ring stays drained so overflow warnings never fire for an idle consumer.
        // [MOB-1850] The capacity is spelled out because the seam is a protocol now, and a protocol
        // requirement cannot carry a default. 64 is the value the concrete engine defaults to
        // (Rust's EVENT_RING_CAP), so the drain is unchanged.
        _ = await engine.drainEvents(capacity: 64)
        guard isCurrent() else { return }

        // B4: surface silent stalls (state==Syncing, zero counter movement) loudly.
        // [MOB-1850] And act on them: the watchdog reports the fact, the pure policy decides
        // whether this tick restarts the pass, waits out a backoff window, or has run out of
        // budget, and the branches below carry that decision out.
        let stalled = checkStallWatchdog(snap)
        let decision = Self.stallRecoveryDecision(
            isStalled: stalled,
            attemptsSoFar: stallRestartAttempts,
            maxAttempts: Self.maxStallRestartsPerHandle,
            secondsSinceLastRestart: lastStallRestartAt.map { Date().timeIntervalSince($0) },
            backoffBase: Self.stallRestartBackoffBase
        )
        switch decision {
        case .restart(let attempt):
            // One restart at a time: the poll loop re-decides every 2 s and `stopPolling()` inside
            // the restart only takes effect once this tick yields, so without the gate a second
            // tick could spawn a second teardown against the same handle.
            if !stallRecoveryInFlight {
                // [MOB-1850] The tick DECIDES; it no longer acts, and it no longer announces. The
                // request carries this tick's identity so the queued restart can check, at the
                // moment it actually runs, that the pass it was decided for is still the one the
                // engine is living for — and the `.syncStalled` announcement moves there with it,
                // because a restart that turns out to be stale must not have promised anything.
                requestStallRecovery(
                    observedPassGeneration: owner,
                    observedStopRequestGeneration: stopRequestGeneration,
                    attempt: attempt
                )
            }
        case .giveUp:
            // Once per handle. `watchdogStallLogged` cannot stand in for this: it re-arms the
            // moment any counter moves, so a pass that twitches and stalls again would re-announce
            // a give-up whose budget is still, and permanently, spent.
            if !stallGaveUpReported {
                stallGaveUpReported = true
                eventSubject.send(.syncStalled(attempt: stallRestartAttempts, gaveUp: true))
            }
        case .none:
            break
        }

        // [v2.1 Phase 2] ONE summary source, refreshed every tick: the engine rations the
        // walk internally (E-1), so this is a cached serve on non-boundary ticks and carries
        // phase-correct balances at every state — recovery-safe Σ-view values while
        // recovering (re-read per call ⇒ the mid-restore climb stays per-tick), upstream
        // passthrough otherwise, [#1591]-masked while snapshot.tipFresh == 0 (E-2).
        // [E-3] A plain local: the host-side summary CACHE is gone with the warm-start
        // machinery it fed (the engine serves its own cache; a nil here only means
        // "engine mid-close", and every consumer falls back to `latestState`).
        let summaries = await walletBalanceSnapshots()
        // [MOB-1850] The last suspension before this tick publishes anything. Everything from here
        // to the end of the method is one uninterrupted actor turn plus the `foundTransactions`
        // fetch, so this is the check that keeps a stale tick from emitting state for a pass that
        // is gone, driving the resubmission check into a wipe's deleted files, or announcing
        // transactions for a wallet that no longer has them.
        guard isCurrent() else { return }
        let summary = summaries.visible
        // [MOB-1852] Computed once, from the tuple THIS tick just fetched, and reused
        // by every branch below — never read from `currentlySpendableMasked` directly, which a
        // concurrent caller (e.g. a standalone `getAccountsBalances()`) could have last written for
        // balances that have nothing to do with this tick's own emission. `nil` means this tick has
        // no fresh summary of its own, so the flag falls back to `latestState` in lockstep with the
        // balances (`summary?.accountBalances ?? latestState.accountsBalances` in each branch
        // below) — never one without the other. Written back to `currentlySpendableMasked` right
        // here, before any branch emits, so the APPLIED/LIFTED transition log still fires exactly
        // once per real transition.
        let masked = summaries.isSpendableMasked ?? latestState.isSpendableMasked
        currentlySpendableMasked = masked

        // ── State-dispatch: Syncing vs Done vs other ──────────────────────────
        // Progress + spendability come from the snapshot (blessed `progressPermille` +
        // `spendableHint`); balances/fullyScannedHeight from the unified summary above.
        // The T5.5 no-walk-while-scanning protection lives in the ENGINE'S summary
        // rationing (E-1) — the walk never competes with rayon trial-decryption on
        // low-core devices regardless of how often the host asks.

        // [#1755] Deep-recovery gate. While the restore backfill is incomplete, Activity rows are
        // provisional (device data: phantom at every recov<100%, gone at 100%), so the reconcile
        // filter holds unlinked txs until their delta is final — forced, not a flag clients must
        // honor. A live signal ⇒ robust across rewind/truncate/stop.
        //
        // [Engine API v2 / Phase D] The recovery gate is ENGINE-OWNED: `snap.isRecovering` carries
        // the scheduler-computed flag WITH the fail-safe latch built in (terminal Done/Error force
        // 0 — the engine-side successor of the Swift resolveRecoveryGate/releasedByError machinery,
        // deleted in Phase E).
        // [E-3] Adopted UNCONDITIONALLY: the snapshot is truthful from open() (the engine seeds
        // the flag from the persisted `recover_until_height` + scan queue), so the first-seconds
        // adopt-guard that closed the pre-first-suggest lying window is retired.
        currentlyRecovering = snap.isRecovering == 1
        let recovering = currentlyRecovering

        // [v2.1 Phase 2] Balances come straight from the per-tick unified summary above —
        // the separate recovery Σ-computation (Direction B host-side) is DELETED; the engine
        // resolves the phase inside the FFI (same view, same mapping, one definition).

        if snap.state == 3 {
            // Done: emit .synced immediately.
            stateSubject.send(SynchronizerState(
                syncSessionID: latestState.syncSessionID,
                accountsBalances: summary?.accountBalances ?? latestState.accountsBalances,
                localAccountsBalances: summaries.local ?? latestState.localAccountsBalances,
                internalSyncStatus: .synced,
                latestBlockHeight: BlockHeight(snap.chainTip),
                fullyScannedHeight: summary?.fullyScannedHeight ?? latestState.fullyScannedHeight,
                isRecovering: recovering,
                isSpendableMasked: masked
            ))
            // Fall through to foundTransactions emission below (still needed on Done).
        } else if snap.state == 1 {
            // Syncing. [Engine API v2 / Phase E + v2.1 E-3/E-5] `progressPermille` is the ONE
            // blessed progress source: the pass-counter ratio, Done→100%, the session floor
            // (seeded truthful-from-open, E-3), the scope-expansion re-baseline (E-5 — an
            // import, or a rewind below the recovery height, re-scans as a genuine climb with
            // no host-side floor bypass), AND a catch-up's own 0→100% reading when more than
            // 100 blocks are queued (a rewind above the recovery height counts as a catch-up).
            let surfacedProgress = Float(snap.progressPermille) / 1000
            let spendable = snap.spendableHint != 0

            stateSubject.send(SynchronizerState(
                syncSessionID: latestState.syncSessionID,
                accountsBalances: summary?.accountBalances ?? latestState.accountsBalances,
                localAccountsBalances: summaries.local ?? latestState.localAccountsBalances,
                internalSyncStatus: .syncing(surfacedProgress, spendable),
                latestBlockHeight: BlockHeight(snap.chainTip),
                fullyScannedHeight: summary?.fullyScannedHeight ?? latestState.fullyScannedHeight,
                isRecovering: recovering,
                isSpendableMasked: masked
            ))
            // [v2.1 Phase 2] The F2 boundary refresh lives in the ENGINE now: the unified
            // summary refreshes itself (in a background thread) when ranges_completed moves,
            // and the per-tick call above serves it — no host-side boundary tracking.
        } else {
            // Disconnected (0) or Error (2): the per-tick unified summary keeps balances
            // fresh (engine-side 2 s idle TTL — the old host cadence, now engine-owned).
            let fullyScannedHeight = summary?.fullyScannedHeight ?? latestState.fullyScannedHeight
            let balances = summary?.accountBalances ?? latestState.accountsBalances

            // Read on every tick in the error state (a file of about a hundred bytes), so that each failed pass is
            // attributed by the state as it is then, whatever happened between two ticks.
            let envelopeState = snap.state == 2
                ? OHTTPEndpoints.envelopeV2StateStatus(for: initializer.network.networkType)
                : nil
            let newStatus: InternalSyncStatus = {
                switch snap.state {
                case 2:
                    // The engine reports every failed pass alike. A failing version 2 anti-rollback state is the one
                    // the app can act on (it is shared with the SDK's own OHTTP requests), so it gets its own error.
                    // The attribution is by the state's status, not by the engine's error (it reports none).
                    if let envelopeState, envelopeState.isFailing {
                        return .error(ZcashError.rustSlipstreamOhttpEnvelopeStateFailed(envelopeState))
                    }
                    return .error(ZcashError.rustSlipstreamSyncFailed(snap.chainTip))
                default: return .disconnected
                }
            }()

            stateSubject.send(SynchronizerState(
                syncSessionID: latestState.syncSessionID,
                accountsBalances: balances,
                localAccountsBalances: summaries.local ?? latestState.localAccountsBalances,
                internalSyncStatus: newStatus,
                latestBlockHeight: BlockHeight(snap.chainTip),
                fullyScannedHeight: fullyScannedHeight,
                isRecovering: recovering,
                isSpendableMasked: masked
            ))
        }

        // ── [#1975] Background resubmission ───────────────────────────────────
        // Non-blocking: the guards are evaluated inline and the work (if any) runs in its own
        // task, so a slow submit round can never stretch a poll tick.
        maybeRunTxResubmission(state: snap.state, chainTip: snap.chainTip)

        // ── foundTransactions: the E-4 one-line rule ──────────────────────────
        // The ENGINE versions the stored tx set (`snap.txSetVersion`: enhancement writes,
        // mempool hits, boundary reconcile-linkage transitions, post-submit pokes — a
        // cumulative counter carried in every snapshot, so nothing can be "lost" the way
        // ring events could). The HOST owns exactly one extra edge: its own reconcile
        // FILTER flipping scope (recovering on/off — visibility policy per API v2 §0,
        // applied in `droppingUnreconciled`), which changes the VISIBLE list with no
        // engine write. Version moved or filter flipped → re-fetch + publish. Replaces
        // the counter-watch + SyncDone-fallback + count-dedup strategy (R6).
        // The repository read happens BEFORE the mirrors advance and
        // before the re-check, not after: advancing `lastTxSetVersion`/`lastRevealRecovering` and
        // only then awaiting the repository (the old order) left a window in which a wipe landing
        // inside that await both retired the version bump AND still let the fetch complete and
        // publish — an announcement of transactions for a wallet whose files were, by then, gone.
        // Reading first and re-validating with `isCurrent()` after means a wipe in that window is
        // caught before either the mirrors move or anything is emitted; the version comparison
        // below still alone decides whether this tick has anything to report.
        // The third edge is the scan itself: a send that is never mined expires only as the scan
        // passes its expiry height, which bumps no version (the block that mines a stored send does
        // bump it). The expiry changes the published state, so the rows are read again when the
        // fully scanned height has moved past the last read while that read still held an unmined,
        // unexpired transaction.
        let fullyScannedHeight = latestState.fullyScannedHeight
        let scanAdvanced = Self.needsTransactionReadOnScanAdvance(
            lastReadHadUnexpiredUnmined: lastReadHadUnexpiredUnmined,
            lastReadScannedHeight: lastReadScannedHeight,
            fullyScannedHeight: fullyScannedHeight
        )
        if snap.txSetVersion != lastTxSetVersion || recovering != lastRevealRecovering || scanAdvanced {
            let txs = await droppingUnreconciled(await enhanceWithState((try? await transactionRepository.find(offset: 0, limit: 50, kind: .all)) ?? []))
            guard isCurrent() else { return }
            lastTxSetVersion = snap.txSetVersion
            lastRevealRecovering = recovering
            lastReadScannedHeight = fullyScannedHeight
            lastReadHadUnexpiredUnmined = Self.hasUnexpiredUnmined(txs)
            eventSubject.send(.foundTransactions(txs, nil))
        }
    }

    /// An explicit check gives an exhausted pass a fresh start while reusing healthy work.
    func shouldStartForGiftCardCheck() -> Bool {
        // Preparation can display syncing before any pass exists. Recovery intent still owns
        // a pass while its native teardown and reopen temporarily clear isRunning.
        guard passIntendedRunning else { return true }
        switch latestState.syncStatus {
        case .syncing:
            return stallGaveUpReported
        case .upToDate:
            return false
        case .unprepared, .stopped, .error:
            return true
        }
    }

    /// [MOB-1850] Clears the per-handle stall-recovery budget. Called from
    /// `resetStallWatchdog(resetRecoveryBudget:)` in the watchdog extension, which cannot reach
    /// these `private` counters itself.
    func resetStallRecoveryBudget() {
        stallRestartAttempts = 0
        lastStallRestartAt = nil
        stallGaveUpReported = false
    }

    /// [MOB-1850] Asks for a stall recovery on behalf of the tick that decided one is due.
    ///
    /// Synchronous. Beyond the two flags it only cancels a background retry pass and appends the
    /// restart to the lifecycle queue, then returns, so the tick that called it goes on to finish
    /// its own work rather than performing a teardown inside the poll task the teardown is about
    /// to cancel.
    ///
    /// The two flags are set HERE, at request time, not when the restart runs:
    ///
    /// - `stallRecoveryInFlight` closes the "one restart at a time" gate immediately, so the next
    ///   tick — two seconds later, and quite possibly before the restart has reached the front of
    ///   the queue — does not ask for a second one.
    /// - `stallRecoveryStopRequestGeneration` records the stop-request generation as it stood when
    ///   the decision was taken, which is what `passIntendedRunning` compares: an account mutation
    ///   that takes the queue ahead of this restart must read "a pass is wanted" rather than the
    ///   `isRunning == false` a mid-teardown wallet would show.
    ///
    /// `internal` so tests can request a recovery at a chosen moment without having to arrange a
    /// stalled snapshot and wait out a poll tick.
    func requestStallRecovery(observedPassGeneration: Int, observedStopRequestGeneration: Int, attempt: Int) {
        stallRecoveryInFlight = true
        stallRecoveryStopRequestGeneration = observedStopRequestGeneration
        retryCancellation.cancel {
            lifecycle.enqueue {
                await self.runStallRecovery(
                    expectedPassGeneration: observedPassGeneration,
                    expectedStopRequestGeneration: observedStopRequestGeneration,
                    attempt: attempt
                )
            }
        }
    }

    /// [MOB-1850] Restarts a stalled sync pass: tear the pass down, reopen the engine handle
    /// against the SAME endpoint, and start again.
    ///
    /// The endpoint is deliberately unchanged. A stall is a dead transport — the connection the
    /// engine holds stopped delivering while the engine still believes it is syncing — and a fresh
    /// handle against the same server fixes it. Choosing a different server is a separate decision
    /// with its own policy (`switchTo`, driven by the host's benchmark), and making it here would
    /// silently move a user off their configured server on a transient network glitch.
    ///
    /// This is the body of a QUEUED operation, and both halves of that matter:
    ///
    /// - It runs alone. No switch, wipe, account mutation, rewind, start or stop can interleave
    ///   with it, so the mid-flight generation re-checks the old restart carried around its
    ///   teardown and its reopen are gone: there is nothing left for them to catch.
    /// - It validates ONCE, before any side effect. Between the tick's decision and this turn, a
    ///   lifecycle operation may have run: a switch replaced the handle, a wipe deleted the
    ///   database, the app stopped the synchronizer. The old code tore the engine down FIRST and
    ///   compared generations after, which is precisely how a stale recovery stopped a pass a
    ///   switch had just brought up. The `.syncStalled` announcement moved here for the same
    ///   reason — a restart nobody performs must not be reported as one that is under way.
    ///
    /// - Parameters:
    ///   - expectedPassGeneration: `passGeneration` as the deciding tick saw it.
    ///   - expectedStopRequestGeneration: `stopRequestGeneration` as the deciding tick saw it. A
    ///     `stop()` or `wipe()` that has since been asked for moves this counter, and neither
    ///     brings a pass of its own back up, so this recovery must not either.
    ///   - attempt: the 1-based attempt number the policy decided on, carried into the event.
    ///
    /// `internal` (not `private`) so `@testable` tests can drive the restart directly, the way
    /// `maybeRunTxResubmission` and `setInternalSyncStatusForTesting` are reachable: the only
    /// production caller is `requestStallRecovery`, and a tick needs an engine snapshot, which needs
    /// a live FFI handle and therefore a real sync pass. Without the seam the whole failure half of
    /// this method — the half that decides whether a host is told anything at all — is untestable.
    func runStallRecovery(expectedPassGeneration: Int, expectedStopRequestGeneration: Int, attempt: Int) async {
        // Whatever happens below — abandon, failed reopen, failed start — the gate must reopen, or
        // no later stall of this handle could ever be recovered.
        defer { stallRecoveryInFlight = false }

        // Validate BEFORE any side effect. `isPrepared` is the third question and not a redundant
        // one: a wipe both bumps the stop-request generation and unprepares the synchronizer, but a
        // recovery reaching an unprepared wallet by any other route must also stop here, because
        // everything below it — the reopen, the restart, the error reporting — assumes a wallet
        // that exists.
        guard passGeneration == expectedPassGeneration,
              stopRequestGeneration == expectedStopRequestGeneration,
              latestState.internalSyncStatus.isPrepared else {
            initializer.logger.info(
                "[slipstream] stall recovery abandoned before it began: the pass it was decided for is no longer current",
                file: #file,
                function: #function,
                line: #line
            )
            return
        }

        // From here the recovery owns the pass, so it retires the ticks of the one it is replacing.
        passGeneration += 1
        stallRecoveryStopRequestGeneration = stopRequestGeneration
        // Announced only now, after validation: `attempt: 1` reads as "the SDK is reconnecting",
        // and it is only ever said when the SDK really is about to.
        eventSubject.send(.syncStalled(attempt: attempt, gaveUp: false))

        stopPolling()
        isRunning = false
        // [MOB-1850] A recovery REOPENS the handle, so a stop it could not prove quiescent must
        // stop it here: two handles onto a wallet the first may still be writing is the very
        // collision the recovery exists to clear. Thrown into the reopen's own failure handling,
        // so the attempt counts as spent and the host hears the give-up exactly as it would from
        // an endpoint that could not be reopened at all. [MOB-2184] Reopening a handle onto the same
        // wallet identifies wallet-change intent, so it uses that stop entry point. Both stops
        // request interruption between blocks; reopening still requires proof of quiescence.
        let report = await engine.stopForWalletChange()

        var healthTransition: UUID?
        defer {
            if let healthTransition { healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint) }
        }
        do {
            guard report.isQuiescent else {
                throw ZcashError.slipstreamEngineNotQuiescent(report)
            }
            healthTransition = healthOwner.beginTransition()
            healthEngineClosed = true
            try await engine.reopen(server: currentEndpoint, network: initializer.network)
            healthEngineClosed = false
        } catch {
            // A reopen that failed still spent an attempt. Not counting it would leave the backoff
            // unarmed and the cap unreachable, so an endpoint that cannot be reopened at all would
            // be retried on every poll tick for as long as the app stays in the foreground.
            stallRestartAttempts += 1
            lastStallRestartAt = Date()
            initializer.logger.error(
                "[slipstream] stall recovery could not reopen the engine handle: \(error.localizedDescription)",
                file: #file,
                function: #function,
                line: #line
            )
            // This is the end of the road, so it must be announced here — see
            // `reportStallRecoveryStopped(error:)` for why silence would strand the host.
            reportStallRecoveryStopped(error: error)
            return
        }

        // The new handle's engine-side counters start at zero, so the emission mirrors must too —
        // otherwise the first tick of the new pass reads the reset `txSetVersion` as "unchanged".
        lastTxSetVersion = 0
        lastRevealRecovering = false
        lastReadScannedHeight = 0
        // `lastReadHadUnexpiredUnmined` stays: it describes the rows last published, which a reopen
        // does not change. Only `wipe` clears it. With the height at 0 the first tick reads once.
        // Re-arm the log and the handle-lifetime clamp for the new pass, but KEEP the recovery
        // budget: it is what bounds this very restart, and a full re-arm would clear it.
        resetStallWatchdog(resetRecoveryBudget: false)
        stallRestartAttempts += 1
        lastStallRestartAt = Date()

        do {
            // `startImpl`, not the public `start()`: this operation is holding the queue, and a
            // queued call would wait for itself.
            try await startImpl(retry: false, resetRecoveryBudget: false)
            // No post-start re-stop, and none is needed. The old code had to ask, after its
            // `start()`, whether a deliberate stop had landed while the pass was coming up — the
            // stop ran concurrently and could be overtaken by the very pass it meant to prevent.
            // A stop asked for during this operation is now simply queued behind it and stops the
            // pass this restart just started, which is the same outcome reached in one place
            // instead of two.
        } catch {
            initializer.logger.error(
                "[slipstream] stall recovery restarted the handle but could not start the pass: \(error.localizedDescription)",
                file: #file,
                function: #function,
                line: #line
            )
            // A failed start leaves no poll loop to re-decide, so this is the last chance to tell
            // the host that the SDK has stopped trying — on the FIRST attempt as much as on the
            // last. `startImpl` throws before it reaches `startPolling()` on every one of its exits
            // (the `isPrepared` guard, the migration gate, and `engine.start()` itself, which is
            // exactly what a dead transport fails), so what ends the recovery here is the absence
            // of a loop, not the exhaustion of the budget. A migration-blocked start is reported
            // the same way: the recovery is over either way, and the host's own migration-gate
            // handling is what starts sync again once the gate reopens.
            reportStallRecoveryStopped(error: error)
        }
    }

    /// [MOB-1850] Test seam: `passGeneration` as a poll tick would capture it.
    func passGenerationForTesting() -> Int {
        passGeneration
    }

    /// [MOB-1850] Test seam: `stopRequestGeneration` as a poll tick would capture it.
    func stopRequestGenerationForTesting() -> Int {
        stopRequestGeneration
    }

    /// [MOB-1850] Test seam: recovery restarts spent on the current handle. The only way to tell a
    /// restart that preserved its budget from one that quietly reset it.
    func stallRestartAttemptsForTesting() -> Int {
        stallRestartAttempts
    }

    /// [MOB-1850] Test seam: `currentEndpoint` is private, so a test asserting `restartSync(at:)`
    /// recorded the right endpoint (or reusing the current one to rebuild a nil handle) needs a way
    /// to read it back.
    func currentEndpointForTesting() -> LightWalletEndpoint {
        currentEndpoint
    }

    /// [MOB-1850] Test seam: `isRunning` as `wasRunning` would sample it from the lifecycle queue.
    func isRunningForTesting() -> Bool {
        isRunning
    }

    /// Test seam: how many lifecycle operations are on the queue, running or waiting, so a test can tell
    /// that an operation it started has joined the queue behind one it holds, instead of guessing with a sleep.
    nonisolated func lifecycleQueueDepthForTesting() -> Int {
        lifecycle.depth
    }

    /// [MOB-1850] Ends a recovery restart that could not complete, and tells the host so.
    ///
    /// Both failure exits of `runStallRecovery` land here, and both are terminal in the
    /// same way: `stopPolling()` has already run and no pass came up, so there is no tick left to
    /// re-decide and the `.giveUp` branch — which lives in `tickPoll` — can never fire. A host
    /// that has just received `.syncStalled(attempt: 1, gaveUp: false)` would otherwise wait
    /// forever for a resolution that nothing in the SDK can produce. That is why the report is
    /// NOT gated on the restart cap: what ends the recovery here is the missing loop, not a spent
    /// budget, and a failure on attempt 1 silences the synchronizer exactly as thoroughly as one
    /// on attempt 3.
    ///
    /// - Parameter error: the failure that ended the restart, carried on the state stream so a
    ///   host watching only `stateStream` sees it too.
    private func reportStallRecoveryStopped(error: Error) {
        // The guard keeps the give-up once per handle, as everywhere else. `stallRestartAttempts`
        // has already been incremented by the caller, so it names the attempt that just failed.
        if !stallGaveUpReported {
            stallGaveUpReported = true
            eventSubject.send(.syncStalled(attempt: stallRestartAttempts, gaveUp: true))
        }
        publishStoppedWithError(error)
    }

    /// [MOB-1850] Puts the pass back the way a REFUSED lifecycle operation found it.
    ///
    /// Every stop-then-write operation stops the pass before it looks at the engine's answer, so a
    /// refusal arrives with the pass already down. Nothing about the wallet changed — that is the
    /// whole point of refusing — so leaving it down would turn a protective refusal into an
    /// outage. A restart that itself fails has no caller to throw to (the refusal is what the
    /// caller is about to be told), so it goes on the state stream, exactly as a restart failure
    /// after a SUCCESSFUL mutation does.
    ///
    /// The restarted pass runs alongside the writer the engine could not account for. That is
    /// safe because the refused mutation never happened: the pass that comes back resumes the same
    /// durable scan queue over the same wallet it was already sharing with that writer, so nothing
    /// new races it, and a transient `database is locked` is absorbed by the wallet connections'
    /// busy timeout.
    private func restartAfterARefusedOperation(wasRunning: Bool) async {
        guard wasRunning else { return }
        do {
            try await startImpl(retry: false, resetRecoveryBudget: true)
        } catch {
            publishStoppedWithError(error)
        }
    }

    /// [MOB-1850] Publishes `.error(error)` on the state stream in place of whatever status was last
    /// showing, for any lifecycle path that stops owning the pass because a restart failed.
    ///
    /// Shared by `reportStallRecoveryStopped(error:)` and by the restart that follows a successful
    /// account import, delete, or rewind: the mutation itself already succeeded, so there is no
    /// thrown error for its caller to see, and the state stream is the only channel left for a
    /// restart failure that would otherwise leave the host watching a `.syncing` that nothing is
    /// producing. Mirrors `tickPoll`'s own error surfacing. Gated on `isPrepared` for the same
    /// reason `stopImpl` gates its `.stopped` emission — a `wipe` that landed while the caller was
    /// suspended has already published `.unprepared`, and `.error` would forge prepared-ness back
    /// onto a wiped wallet.
    private func publishStoppedWithError(_ error: Error) {
        if latestState.internalSyncStatus.isPrepared {
            stateSubject.send(SynchronizerState(
                syncSessionID: latestState.syncSessionID,
                accountsBalances: latestState.accountsBalances,
                localAccountsBalances: latestState.localAccountsBalances,
                internalSyncStatus: .error(error),
                latestBlockHeight: latestState.latestBlockHeight,
                fullyScannedHeight: latestState.fullyScannedHeight,
                isRecovering: currentlyRecovering,
                // Balances carry over verbatim here too, so their masked-ness must carry with them —
                // same reasoning as `stopImpl`'s `.stopped` emission above.
                isSpendableMasked: latestState.isSpendableMasked
            ))
        }
    }

    /// [#1975] The poll loop's background-resubmission driver: decides (via the pure
    /// `resubmissionCheckDue` gate) whether this tick runs a resubmission check, and if so fires
    /// it in `resubmissionTask`. Synchronous and non-blocking — the caller's tick never waits on
    /// the check. See the driver block at the top of the type for the two cadences and the
    /// cancel-only teardown rule.
    ///
    /// `internal` (not `private`) so `@testable` tests can drive the gate directly, mirroring
    /// `setInternalSyncStatusForTesting`; production's only caller is `tickPoll`.
    ///
    /// - Parameters:
    ///   - state: `snap.state` (0 = disconnected, 1 = syncing, 2 = error, 3 = done).
    ///   - chainTip: `snap.chainTip` — the resubmission candidates are selected `upTo:` it.
    ///   - isCancelled: whether the CALLING task is cancelled. Defaulted to `Task.isCancelled`,
    ///     which — because default arguments are evaluated at the call site — reads the poll
    ///     task's own flag when `tickPoll` calls this. A tick that resumes after teardown
    ///     cancelled `pollTask` therefore fires nothing; see the driver block above for the
    ///     wipe-resurrects-the-plan-database failure this closes. Tests pass it explicitly.
    func maybeRunTxResubmission(state: UInt8, chainTip: UInt64, isCancelled: Bool = Task.isCancelled) {
        let now = Date().timeIntervalSince1970
        guard SlipstreamSynchronizer.resubmissionCheckDue(
            isCancelled: isCancelled,
            state: state,
            chainTip: chainTip,
            secondsSinceLastCheck: now - lastResubmissionCheckTime,
            inFlight: resubmissionTask != nil
        ) else { return }

        // Stamped at FIRE time, not at completion: the cadence is "a check every 60 s", and a
        // check that takes a while must not push the next one further out.
        lastResubmissionCheckTime = now
        let latestBlockHeight = BlockHeight(chainTip)
        let generation = passGeneration
        let id = retryCancellation.begin()
        let task = Task { [weak self] in
            guard let self else { return }
            await self.runResubmissionCheck(latestBlockHeight: latestBlockHeight, generation: generation, id: id)
        }
        resubmissionTask = task
        retryCancellation.install(task, id: id)
    }

    /// Retry execution and endpoint publication share the existing lifecycle boundary: a switch
    /// cannot complete while an earlier retry can still send through the old public route.
    private func runResubmissionCheck(latestBlockHeight: BlockHeight, generation: Int, id: UUID) async {
        defer {
            retryCancellation.finish(id: id)
            finishResubmissionCheck()
        }
        let queued = lifecycle.enqueue {
            await self.runResubmissionOnLifecycleQueue(latestBlockHeight: latestBlockHeight, generation: generation)
        }
        // Queue tasks are unstructured, so explicitly carry teardown cancellation across the boundary.
        await withTaskCancellationHandler {
            await queued.value
        } onCancel: {
            queued.cancel()
        }
    }

    private func runResubmissionOnLifecycleQueue(latestBlockHeight: BlockHeight, generation: Int) async {
        guard !Task.isCancelled, generation == passGeneration else { return }
        let privateEndpoint = OHTTPEndpoints.isGateway(currentEndpoint.host) ? currentEndpoint : nil
        // TxResubmitter retains eligibility, consent, throttling and per-transaction error handling.
        await SubmissionBudget.$legacyTimeoutMilliseconds.withValue(currentEndpoint.singleCallTimeoutInMillis) {
            await txResubmitter.checkAndResubmit(latestBlockHeight: latestBlockHeight, privateEndpoint: privateEndpoint)
        }
    }

    /// Clears the in-flight handle. THE single writer that nils `resubmissionTask` (teardown only
    /// cancels) — see the driver block for why that ordering is what keeps the spawn guard sound.
    private func finishResubmissionCheck() {
        resubmissionTask = nil
    }

    /// Test-only seam: awaits the in-flight resubmission check (if any) and returns the stamp of
    /// the last check the driver FIRED (0 = never). Lets `@testable` tests observe the interval
    /// gate deterministically instead of sleeping, and guarantees a follow-up call is gated by
    /// the interval rather than merely by "in flight". `internal`, never called by production.
    func awaitResubmissionCheckForTesting() async -> TimeInterval {
        await resubmissionTask?.value
        return lastResubmissionCheckTime
    }

    /// Test-only seam: whether a check is in flight. Pins the single-writer invariant — after a
    /// completed check this must read false (the task's own `finishResubmissionCheck()` cleared
    /// the handle), and it must NOT be false merely because teardown nil'd it. `internal`.
    var resubmissionCheckInFlightForTesting: Bool { resubmissionTask != nil }

    /// Controls the existing retry throttle in deterministic lifecycle tests.
    func setResubmissionTimeForTesting(_ time: TimeInterval) {
        txResubmitter.latestResolvedTime = time
    }

    /// Test-only seam: lets the driver fire again at once, as it would once its 60 s cadence has
    /// elapsed after a pass a lifecycle request cancelled. `internal`, never called by production.
    func elapseResubmissionCadenceForTesting() {
        lastResubmissionCheckTime = 0
    }

    /// Pure gate for the background-resubmission driver. Static + pure so the truth table is
    /// unit-testable without an engine, mirroring `isSyncStalled`.
    ///
    /// - Parameters:
    ///   - isCancelled: whether the calling task is cancelled. Checked FIRST: a cancelled poll
    ///     task means teardown is in progress (possibly a `wipe()` deleting the very databases a
    ///     check would touch), so nothing else about the tick can make a check legitimate.
    ///   - state: `snap.state`. Only Syncing (1) and Done (3) check — those are the states with
    ///     a live server connection, and they mirror the old pipeline, which ran
    ///     `TxResubmissionAction` once per sync pass. Disconnected (0) / Error (2) have no
    ///     network, so a check there could only burn a database walk and log failures.
    ///   - chainTip: `snap.chainTip`; 0 means the server tip is not known yet, and candidates
    ///     are selected `upTo:` that height, so there is nothing to resolve.
    ///   - secondsSinceLastCheck: elapsed wall time since the last check FIRED (an elapsed span
    ///     rather than two timestamps, mirroring `isSyncStalled`). Enormous before the first
    ///     check (the stamp starts at 0), so the first eligible tick always fires; a backwards
    ///     clock adjustment can make it negative, which merely defers the next check.
    ///   - inFlight: whether a check is already running.
    /// - Returns: true when this tick should run a resubmission check.
    static func resubmissionCheckDue(
        isCancelled: Bool,
        state: UInt8,
        chainTip: UInt64,
        secondsSinceLastCheck: TimeInterval,
        inFlight: Bool
    ) -> Bool {
        guard !isCancelled else { return false }
        guard state == 1 || state == 3 else { return false }
        guard chainTip > 0 else { return false }
        guard !inFlight else { return false }
        return secondsSinceLastCheck >= resubmissionCheckInterval
    }

    /// [MOB-1852] The result of one `walletBalanceSnapshots()` call — see that function's doc for
    /// what `nil` means on each member.
    private struct WalletBalanceSnapshots {
        let visible: WalletSummary?
        let local: [AccountUUID: AccountBalance]?
        let isSpendableMasked: Bool?
    }

    /// [v2.1 Phase 2] THE summary source for the slipstream path: the engine's unified
    /// phase-resolving summary (`zcashlc_slipstream_wallet_summary`, ENGINE_API_V2.md §0.5) —
    /// correct at EVERY phase (recovering ⇒ per-account Σ-reconciled balances, never over-shows;
    /// else ⇒ upstream passthrough), and freely callable (per poll tick included): the engine
    /// rations the expensive walk internally (E-1 — serve-cached + background refresh at
    /// boundaries/idle-TTL; the recovery view is re-read every call, so the mid-restore climb
    /// stays per-tick).
    ///
    /// The [#1591] stale-tip spendable mask keys on the ENGINE-OWNED fact `snapshot.tipFresh`
    /// (E-2); only the 3-line transform stays host-side (the C `AccountBalance` cannot express
    /// the awaiting-resolution shift). Recovery balances are never masked — parity with the
    /// old path, where the recovery display bypassed the legacy summary's mask entirely.
    /// The visible summary is engine-owned and recovery-safe. The local snapshot always comes
    /// directly from the shared wallet database and is display-only; it remains available while
    /// the engine handle is closed during server replacement.
    ///
    /// [MOB-1852] No side effects: `isSpendableMasked` is returned rather than written
    /// to `currentlySpendableMasked` directly, so the flag this call computed can never be read by
    /// anyone other than the caller that asked for it, and can never be overwritten mid-air by an
    /// unrelated concurrent call before ITS caller gets to read it. `nil` means no visible summary
    /// was obtained (the engine mid-close, say); every caller then carries its own previous
    /// balances AND their mask flag forward together, never one without the other.
    ///
    /// A named result type rather than a tuple — SwiftLint's `large_tuple` caps tuples at 2
    /// members — but every call site's `.visible` / `.local` / `.isSpendableMasked` member access
    /// reads identically either way.
    ///
    /// `includeLocal: false` skips the local snapshot for callers that only read `visible`. The local
    /// read is a full, uncached `get_wallet_summary` walk of the wallet database, which takes seconds
    /// on a wallet with a long history, so a caller that discards it must not pay for it.
    private func walletBalanceSnapshots(includeLocal: Bool = true) async -> WalletBalanceSnapshots {
        // [MOB-1850] The policy is spelled out for the same reason the drain capacity is: it is the
        // concrete engine's own default, restated because a protocol requirement cannot carry one.
        let summary = await engine.walletSummary(confirmationsPolicy: ConfirmationsPolicy.defaultTransferPolicy())
        let local: [AccountUUID: AccountBalance]?
        if includeLocal, let provider = initializer.rustBackend as? LocalBalanceProviding {
            local = try? await sharedLocalAccountBalances(provider: provider)
        } else {
            local = nil
        }
        guard let summary else {
            return WalletBalanceSnapshots(visible: nil, local: local, isSpendableMasked: nil)
        }
        let snap = await engine.snapshot()
        if Self.spendableMasked(by: snap) {
            return WalletBalanceSnapshots(visible: summary.withSpendableMasked(), local: local, isSpendableMasked: true)
        }
        return WalletBalanceSnapshots(visible: summary, local: local, isSpendableMasked: false)
    }

    /// Whether the [#1591] stale-tip mask applies to balances read against this engine snapshot:
    /// the engine has not confirmed its chain tip this run and is not recovering. A missing
    /// snapshot counts as masked, because nothing proves the tip is fresh. Both places that decide
    /// whether published balances are masked, a fresh read and the start of a pass, ask this one
    /// rule, so a state never reports unmasked balances while a fresh read against the same engine
    /// would mask them.
    private static func spendableMasked(by snapshot: SlipstreamSnapshot?) -> Bool {
        snapshot?.isRecovering != 1 && snapshot?.tipFresh != 1
    }

    // ── Accounts / Balances ────────────────────────────────────────────────────

    public func getAccountsBalances() async throws -> [AccountUUID: AccountBalance] {
        // [v2.1 Phase 2] ONE call, correct at every phase: the engine resolves recovery
        // (Σ-reconciled view values) vs normal (upstream passthrough) inside the unified
        // summary FFI and rations the expensive walk itself — no host-side branching.
        // Only `visible` is returned, so the local snapshot is not read at all.
        let summaries = await walletBalanceSnapshots(includeLocal: false)
        return summaries.visible?.accountBalances ?? [:]
    }

    public func getLocalAccountBalances() async throws -> [AccountUUID: AccountBalance]? {
        guard latestState.internalSyncStatus.isPrepared else { return nil }
        guard let provider = initializer.rustBackend as? LocalBalanceProviding else { return nil }
        return try await sharedLocalAccountBalances(provider: provider)
    }

    /// The local-balance read that is in flight, shared by every caller that arrives while it runs.
    private var inFlightLocalAccountBalances: Task<Result<[AccountUUID: AccountBalance], Error>, Never>?

    /// Reads the local balances once for all concurrent callers.
    ///
    /// The read is a blocking `get_wallet_summary` FFI call that takes seconds on a wallet with a
    /// long history. When the app returns to the foreground, the poll tick and several features ask
    /// for balances at once. Each used to start its own walk, and while the walks ran on the
    /// cooperative pool they filled it and stalled all other Swift work until they finished. The
    /// backend now runs the walk on a GCD thread, but concurrent walks still contend for the same
    /// database, so a caller that arrives while a read is running waits for that read instead and at
    /// most one walk runs at a time. Every waiter receives the same result or the same error.
    /// Cancelling a caller does not cancel the read or affect the other waiters, because the read
    /// is an unstructured task that the FFI call cannot interrupt anyway. A read is shared only with
    /// callers that arrive before the wallet next changes: see `forgetSharedLocalBalanceRead()`.
    private func sharedLocalAccountBalances(
        provider: LocalBalanceProviding
    ) async throws -> [AccountUUID: AccountBalance] {
        if let inFlight = inFlightLocalAccountBalances {
            return try await inFlight.value.get()
        }
        let read = Task<Result<[AccountUUID: AccountBalance], Error>, Never> {
            do {
                return .success(try await provider.getLocalAccountBalances())
            } catch {
                return .failure(error)
            }
        }
        inFlightLocalAccountBalances = read
        let result = await read.value
        // The actor may have started a newer read while this one was awaited; only clear our own.
        if inFlightLocalAccountBalances == read {
            inFlightLocalAccountBalances = nil
        }
        return try result.get()
    }

    /// Stops sharing the local-balance read that is running, once a wallet change has landed.
    ///
    /// A read that began before a wipe, rewind, account import or account deletion reports the
    /// wallet as it was, so a caller that arrives after the change must start a read of its own
    /// instead of joining that one. The restarted pass and `prepare()` are such callers. Call this
    /// after the change and before the pass restarts, on the failure path too, since a failed
    /// change may have written part of it. Callers already waiting on the old read still receive its
    /// result, and the read's creator only clears the slot if it still holds its own read.
    private func forgetSharedLocalBalanceRead() {
        inFlightLocalAccountBalances = nil
    }

    public func transactionSubmissionStatus(for rawID: Data) async -> TransactionSubmissionStatus? {
        await submitPlanStore.plan(for: rawID)?.submissionStatus
    }

    public nonisolated var rejectedTransactionIdsStream: AnyPublisher<Set<Data>, Never> {
        submitPlanStore.rejectedTransactionIds
    }

    public func listAccounts() async throws -> [Account] {
        try await initializer.rustBackend.listAccounts()
    }

    public func findAccountSharingKeyComponents(_ ufvk: UnifiedFullViewingKey) async throws -> AccountKeyOverlap? {
        try await initializer.rustBackend.findAccountKeyOverlap(ufvk: ufvk)
    }

    // swiftlint:disable:next function_parameter_count
    public func importAccount(
        ufvk: String,
        seedFingerprint: [UInt8]?,
        zip32AccountIndex: Zip32AccountIndex?,
        purpose: AccountPurpose,
        name: String,
        keySource: String?,
        birthday: BlockHeight? = nil
    ) async throws -> AccountUUID {
        let checkpointSource = initializer.container.resolve(CheckpointSource.self)
        // [v2.1 E-6] recover_until comes from the engine's `restore_anchor` primitive (live
        // tip; offline ⇒ the engine's max(checkpoint, birthday+1) fallback — an offline
        // import now keeps its recovery identity instead of provisioning recover_until=NULL).
        // Identifying fetches ride Tor when enabled (same engine state dir as start()).
        // [MOB-2184] Resolved through `restoreAnchor`, as `prepare` resolves its anchor: the
        // resolver a shipped synchronizer is built with is exactly that primitive, and a test can
        // hand in one that needs no server.
        let fallbackCheckpoint = checkpointSource.birthday(for: BlockHeight.max).height
        let anchor = try await routeAdmission.withLease {
            await restoreAnchor(
                true, // a restore: the anchor is the account's recover-until height
                birthday ?? 0,
                fallbackCheckpoint,
                currentEndpoint,
                initializer.network,
                await slipstreamTorDirPath()
            )
        }
        let chainTipHeight = anchor.map { UInt32($0.height) }
        let effectiveBirthday = birthday ?? (chainTipHeight.map { BlockHeight($0) } ?? initializer.walletBirthday)

        // [MOB-1850] Everything from here on is one lifecycle operation. The anchor fetch above
        // stays OUTSIDE it deliberately: it is a network round trip with the engine still live and
        // no wallet write of its own, and holding the queue across it would make an unrelated
        // `stop()` wait on a server.
        return try await retryCancellation.cancel {
            lifecycle.enqueueThrowing {
                try await self.importAccountOnLifecycleQueue(
                    request: AccountImportRequest(
                        ufvk: ufvk,
                        seedFingerprint: seedFingerprint,
                        zip32AccountIndex: zip32AccountIndex,
                        purpose: purpose,
                        name: name,
                        keySource: keySource
                    ),
                    effectiveBirthday: effectiveBirthday,
                    recoverUntil: chainTipHeight
                )
            }
        }.value
    }

    /// The identity `importAccount` hands to its queued turn. A struct, not six more parameters:
    /// the queued body already carries the two derived heights, and SwiftLint's parameter cap is a
    /// reasonable proxy for "this call is no longer readable".
    private struct AccountImportRequest {
        let ufvk: String
        let seedFingerprint: [UInt8]?
        let zip32AccountIndex: Zip32AccountIndex?
        let purpose: AccountPurpose
        let name: String
        let keySource: String?
    }

    /// The queued body of `importAccount`: stop the pass, write the account, restart if a pass was
    /// wanted. Runs alone, so the stopped interval it opens is genuinely uninterrupted.
    private func importAccountOnLifecycleQueue(
        request: AccountImportRequest,
        effectiveBirthday: BlockHeight,
        recoverUntil: UInt32?
    ) async throws -> AccountUUID {
        passGeneration += 1
        let checkpointSource = initializer.container.resolve(CheckpointSource.self)
        let checkpoint = checkpointSource.birthday(for: effectiveBirthday)

        // [#1755 H2 / SCENARIO_MATRIX S22] Serialize with the engine BEFORE the wallet write.
        // The import force-re-queues [birthday, tip] as Historic (upstream `add_account`) so
        // already-scanned blocks get re-scanned with the new key — but with a pass still
        // running, an in-flight (uncancellable) write-behind commit could mark one of those
        // ranges Scanned AFTER the import's re-queue, and that range would never be re-scanned
        // with the new account's key: silently missing notes. Stopping first guarantees any
        // orphan commit lands BEFORE the import transaction (both serialize on the SQLite
        // write lock), so the force-re-queue is the last writer.
        // [MOB-1850] The INTENT, not the instantaneous flag: a stall recovery requested before this
        // turn clears `isRunning`, so sampling that alone would read this wallet as idle and skip
        // the restart below, leaving nothing running once the recovery abandons on the generation
        // this turn has just retired. See `passIntendedRunning`.
        let wasRunning = passIntendedRunning
        // [MOB-1850 hardening] Without this, `isRunning` stayed `true` and the poll loop stayed
        // alive across the stopped interval below: a tick spawned fresh by that still-alive loop
        // captures `passGeneration` at the top of its OWN call, so the `passGeneration += 1` above
        // does not retire it, and `isRunning` was the only guard left standing between it and
        // publishing state for an engine that is mid-import. `startImpl` (below, when `wasRunning`)
        // restores both.
        stopPolling()
        isRunning = false
        // [MOB-1850] The whole point of the stop above is that the engine's own writer is gone
        // before the import writes. When the engine cannot confirm that, the import must NOT
        // proceed on the assumption: an orphan commit landing after the force-re-queue is exactly
        // the silent scope loss this serialization exists to prevent. Leave the wallet untouched,
        // put the pass back the way it was found, and tell the caller.
        // [MOB-2184] Every operation below that changes the wallet or reopens a handle onto it
        // identifies that intent with the wallet-change stop. Both stops interrupt between blocks,
        // and unfinished scan work is retried. Mutation still requires a quiescent report.
        let report = await engine.stopForWalletChange()
        guard report.isQuiescent else {
            await restartAfterARefusedOperation(wasRunning: wasRunning)
            throw ZcashError.slipstreamEngineNotQuiescent(report)
        }

        let uuid: AccountUUID
        do {
            uuid = try await initializer.rustBackend.importAccount(
                ufvk: request.ufvk,
                seedFingerprint: request.seedFingerprint,
                zip32AccountIndex: request.zip32AccountIndex,
                treeState: checkpoint.treeState(),
                recoverUntil: recoverUntil,
                purpose: request.purpose,
                name: request.name,
                keySource: request.keySource
            )
            forgetSharedLocalBalanceRead()
        } catch {
            forgetSharedLocalBalanceRead()
            // A failed import must not leave the engine dead. The import's own error is what the
            // caller gets; a restart that fails on top of it is reported on the state stream, the
            // same way the success path below reports it, so the host never keeps seeing
            // `.syncing` for a pass that is not running.
            if wasRunning {
                do {
                    try await startImpl(retry: false, resetRecoveryBudget: true)
                } catch let restartError {
                    publishStoppedWithError(restartError)
                }
            }
            throw error
        }

        // [#1755 → v2.1 E-5] Make the new account's re-scan VISIBLE + prompt. The re-scan's
        // progress needs NO host help anymore: the ENGINE detects the scope expansion (the
        // new account's older birthday drops the suggest-round seed far below the session
        // floor) and re-baselines the floor, so the blessed `progressPermille` reads the
        // re-scan as a genuine 0→100% climb (the `forceCounterProgressUntilDone` host bypass
        // is deleted). One host job remains: RESTART the pass — the follow loop only
        // re-syncs when the server tip advances (`session.rs` `should_resync`), so without a
        // restart the re-scan would wait for the next block (about 75 s before NU7, 25 s from it).
        // A restart hiccup must never fail an otherwise-successful import, so it is not rethrown
        // here — but it must not go unreported either, so `publishStoppedWithError` puts it on the
        // state stream.
        initializer.logger.debug(
            "[#1755] importAccount: wasRunning=\(wasRunning) "
            + (wasRunning ? "→ restarting sync pass now to surface the re-scan" : "→ next start() will re-scan")
        )
        if wasRunning {
            do {
                try await startImpl(retry: false, resetRecoveryBudget: true)
            } catch {
                publishStoppedWithError(error)
            }
        }

        return uuid
    }

    public func deleteAccount(_ accountUUID: AccountUUID) async throws {
        // [MOB-1850] One lifecycle operation: the stopped interval below exists so that no pass
        // scans across the deletion, and only the queue can make that interval real — a recovery
        // restart used to complete its `engine.start()` inside it.
        try await retryCancellation.cancel {
            lifecycle.enqueueThrowing {
                try await self.deleteAccountOnLifecycleQueue(accountUUID)
            }
        }.value
    }

    /// The queued body of `deleteAccount(_:)`.
    private func deleteAccountOnLifecycleQueue(_ accountUUID: AccountUUID) async throws {
        passGeneration += 1
        // [#1755 B4-16] Serialize with the engine — a raw pass-through here killed the wallet:
        // an in-flight pass scans with a PER-RANGE snapshot of the UFVK map + nullifier views
        // (`WriteBehindFacade::seed`, whose documented invariant is "accounts mutate only via
        // import/create, which cannot run during a range"). Deleting mid-range made the next
        // `put_blocks` write notes for a vanished account → non-transient pass error. So:
        // stop the engine first, delete, then restart. The restarted pass re-seeds without
        // the deleted key, and `WalletSession::open` prunes the account's orphaned Historic
        // scan ranges — a deep-birthday import's restore does NOT grind on after its account
        // is gone. `wasRunning` mirrors importAccount's restart contract, intent included.
        let wasRunning = passIntendedRunning
        // [MOB-1850 hardening] See the identical comment in `importAccountOnLifecycleQueue`: without
        // this, `isRunning` and the poll loop both survive the stopped interval below, and a tick the
        // still-alive loop spawns fresh can publish state for the engine mid-delete. `startImpl`
        // (below, when `wasRunning`) restores both.
        stopPolling()
        isRunning = false
        // [MOB-1850] See `importAccountOnLifecycleQueue`: deleting an account whose key an
        // in-flight pass may still be writing notes for is what killed the wallet in the first
        // place, so a stop the engine could not prove refuses the delete rather than risking it.
        let report = await engine.stopForWalletChange()
        guard report.isQuiescent else {
            await restartAfterARefusedOperation(wasRunning: wasRunning)
            throw ZcashError.slipstreamEngineNotQuiescent(report)
        }

        do {
            try await initializer.rustBackend.deleteAccount(accountUUID)
            forgetSharedLocalBalanceRead()
            // `delete_account` removes the account's transactions — bump `tx_set_version`
            // (tag-5 poke) so hosts re-fetch and Activity drops the dead rows on the next tick.
            await engine.notifyTxChange()
            if wasRunning {
                do {
                    try await startImpl(retry: false, resetRecoveryBudget: true)
                } catch {
                    publishStoppedWithError(error)
                }
            }
        } catch {
            forgetSharedLocalBalanceRead()
            // A failed delete must not leave the engine dead either — mirrors importAccount's
            // catch-restart and rewind's restart-on-both-outcomes, which this path lacked.
            if wasRunning {
                do {
                    try await startImpl(retry: false, resetRecoveryBudget: true)
                } catch {
                    publishStoppedWithError(error)
                }
            }
            throw error
        }
    }

    /// Unlike `deleteAccount(_:)`, a rename neither stops nor restarts the sync pass, so it does not take the lifecycle
    /// queue: it changes only the account's name, which the engine never reads.
    public func renameAccount(_ accountUUID: AccountUUID, name: String) async throws {
        try await initializer.rustBackend.setAccountName(accountUUID, name: name)
    }

    // ── Addresses ─────────────────────────────────────────────────────────────

    public func getUnifiedAddress(accountUUID: AccountUUID) async throws -> UnifiedAddress {
        try await initializer.rustBackend.getCurrentAddress(accountUUID: accountUUID)
    }

    public func getSaplingAddress(accountUUID: AccountUUID) async throws -> SaplingAddress {
        try await getUnifiedAddress(accountUUID: accountUUID).saplingReceiver()
    }

    public func getTransparentAddress(accountUUID: AccountUUID) async throws -> TransparentAddress {
        try await getUnifiedAddress(accountUUID: accountUUID).transparentReceiver()
    }

    public func getCustomUnifiedAddress(accountUUID: AccountUUID, receivers: Set<ReceiverType>) async throws -> UnifiedAddress {
        try await initializer.rustBackend.getNextAvailableAddress(accountUUID: accountUUID, receiverFlags: receivers.toFlags())
    }

    public func getSingleUseTransparentAddress(accountUUID: AccountUUID) async throws -> SingleUseTransparentAddress {
        try await initializer.rustBackend.getSingleUseTransparentAddress(accountUUID: accountUUID)
    }

    // ── Proposals / Spending ──────────────────────────────────────────────────

    public func proposeTransfer(
        accountUUID: AccountUUID,
        recipient: Recipient,
        amount: Zatoshi,
        memo: Memo?
    ) async throws -> Proposal {
        try await proposeTransfer(accountUUID: accountUUID, recipient: recipient, amount: amount, memo: memo, sizeBound: .consensus)
    }

    public func proposeTransfer(
        accountUUID: AccountUUID,
        recipient: Recipient,
        amount: Zatoshi,
        memo: Memo?,
        sizeBound: TransactionSizeBound
    ) async throws -> Proposal {
        // Parity with `start()`'s guard above and with `SDKSynchronizer.proposeTransfer`'s
        // `throwIfUnprepared()`: the encoder path below never touches the engine handle, so
        // without this check an unprepared call would fall straight through to the rust
        // backend instead of failing with the documented `synchronizerNotPrepared`.
        guard latestState.internalSyncStatus.isPrepared else {
            throw ZcashError.synchronizerNotPrepared
        }
        try recipient.ensureMemoIsAllowed(memo)
        return try await transactionEncoder.proposeTransfer(
            accountUUID: accountUUID,
            recipient: recipient.stringEncoded,
            amount: amount,
            memoBytes: memo?.asMemoBytes(),
            sizeBound: sizeBound
        )
    }

    public func proposeSendMax(
        accountUUID: AccountUUID,
        recipient: Recipient,
        memo: Memo?,
        mode: MaxSpendMode
    ) async throws -> Proposal {
        try await proposeSendMax(accountUUID: accountUUID, recipient: recipient, memo: memo, mode: mode, sizeBound: .consensus)
    }

    public func proposeSendMax(
        accountUUID: AccountUUID,
        recipient: Recipient,
        memo: Memo?,
        mode: MaxSpendMode,
        sizeBound: TransactionSizeBound
    ) async throws -> Proposal {
        // Parity with `start()`'s guard above and with `SDKSynchronizer.proposeSendMax`'s
        // `throwIfUnprepared()`: the encoder path below never touches the engine handle, so
        // without this check an unprepared call would fall straight through to the rust
        // backend instead of failing with the documented `synchronizerNotPrepared`.
        guard latestState.internalSyncStatus.isPrepared else {
            throw ZcashError.synchronizerNotPrepared
        }
        try recipient.ensureMemoIsAllowed(memo)
        return try await transactionEncoder.proposeSendMax(
            accountUUID: accountUUID,
            recipient: recipient.stringEncoded,
            memoBytes: memo?.asMemoBytes(),
            mode: mode,
            sizeBound: sizeBound
        )
    }

    @_spi(QuantumSafe)
    public func quantumSafeAvailability(accountUUID: AccountUUID) async -> QuantumSafeAvailability {
        // A failed read, such as an account the wallet does not know, is `.notSupported`, never an error.
        QuantumSafeGate.availability(
            conditions: try? await initializer.rustBackend.quantumSafeConditions(accountUUID: accountUUID)
        )
    }

    @_spi(QuantumSafe)
    public func quantumSafeConditions(accountUUID: AccountUUID) async throws -> QuantumSafeConditions {
        try await initializer.rustBackend.quantumSafeConditions(accountUUID: accountUUID)
    }

    @_spi(QuantumSafe)
    public func quantumSafeAddress(accountUUID: AccountUUID) async throws -> QuantumSafeAddress {
        try await initializer.rustBackend.quantumSafeAddress(accountUUID: accountUUID)
    }

    @_spi(QuantumSafe)
    public func quantumSafeMovableFunds(accountUUID: AccountUUID) async throws -> QuantumSafeMovableFunds {
        // A failed read, such as an account the wallet does not know, propagates: this call throws, and
        // reporting it as "not supported" would hide the failure behind the answer for an account, network
        // or chain state in which no move can happen.
        let conditions = try await initializer.rustBackend.quantumSafeConditions(accountUUID: accountUUID)
        guard conditions.allHold else {
            throw ZcashError.quantumSafeNotSupported
        }
        let balances = try await getAccountsBalances()
        // `AccountBalance.unshielded` counts transparent outputs at any confirmation depth; a move can spend
        // only those the transfer confirmations policy allows, the policy it selects every input under, so
        // that is the policy this read applies. `spendable(in:transparent:)` caps this value at the balance,
        // which the stale-tip mask zeroes, because this read is not masked.
        let transparent = try await initializer.rustBackend.getTransferVerifiedTransparentBalance(accountUUID: accountUUID)
        return QuantumSafeMovableFunds.spendable(in: balances[accountUUID], transparent: Zatoshi(transparent))
    }

    @_spi(QuantumSafe)
    public func quantumSafeMoveFee(
        accountUUID: AccountUUID,
        sources: Set<QuantumSafeMoveSource>
    ) async throws -> Zatoshi {
        try await initializer.rustBackend.quantumSafeMoveFee(accountUUID: accountUUID, sources: sources)
    }

    @_spi(QuantumSafe)
    public func provisionQuantumSafeReceivers(accountUUID: AccountUUID, seed: WalletSeed) async throws {
        try await initializer.rustBackend.provisionQuantumSafeReceivers(accountUUID: accountUUID, seed: seed)
    }

    @_spi(QuantumSafe)
    public func proposeQuantumSafeMove(
        accountUUID: AccountUUID,
        sources: Set<QuantumSafeMoveSource>
    ) async throws -> QuantumSafeMoveProposal {
        let proposal = try await initializer.rustBackend.proposeQuantumSafeMove(accountUUID: accountUUID, sources: sources)
        return QuantumSafeMoveProposal(proposal: Proposal(inner: proposal), sources: sources)
    }

    @_spi(QuantumSafe)
    public func submitQuantumSafeMove(
        _ proposal: QuantumSafeMoveProposal,
        spendingKey: UnifiedSpendingKey
    ) async throws -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        // A proposal built by hand carries nothing the wallet could create a transaction from.
        guard let proposal = proposal.proposal else {
            throw ZcashError.quantumSafeMoveProposalNotSubmittable
        }
        return try await createProposedTransactions(proposal: proposal, spendingKey: spendingKey)
    }

    public func proposeOrchardToIronwoodMigration(accountUUID: AccountUUID) async throws -> Proposal {
        // Parity with `start()`'s guard above and with `SDKSynchronizer.proposeOrchardToIronwoodMigration`'s
        // `throwIfUnprepared()`: the encoder path below never touches the engine handle, so
        // without this check an unprepared call would fall straight through to the rust
        // backend instead of failing with the documented `synchronizerNotPrepared`.
        guard latestState.internalSyncStatus.isPrepared else {
            throw ZcashError.synchronizerNotPrepared
        }
        return try await transactionEncoder.proposeOrchardToIronwoodMigration(accountUUID: accountUUID)
    }

    public func proposeShielding(
        accountUUID: AccountUUID,
        shieldingThreshold: Zatoshi,
        memo: Memo,
        transparentReceiver: TransparentAddress? = nil
    ) async throws -> Proposal? {
        // Parity with `start()`'s guard above and with `SDKSynchronizer.proposeShielding`'s
        // `throwIfUnprepared()`: the encoder path below never touches the engine handle, so
        // without this check an unprepared call would fall straight through to the rust
        // backend instead of failing with the documented `synchronizerNotPrepared`.
        guard latestState.internalSyncStatus.isPrepared else {
            throw ZcashError.synchronizerNotPrepared
        }
        return try await transactionEncoder.proposeShielding(
            accountUUID: accountUUID,
            shieldingThreshold: shieldingThreshold,
            memoBytes: memo.asMemoBytes(),
            transparentReceiver: transparentReceiver?.stringEncoded
        )
    }

    public func proposefulfillingPaymentURI(
        _ uri: String,
        accountUUID: AccountUUID
    ) async throws -> Proposal {
        try await proposefulfillingPaymentURI(uri, accountUUID: accountUUID, sizeBound: .consensus)
    }

    public func proposefulfillingPaymentURI(
        _ uri: String,
        accountUUID: AccountUUID,
        sizeBound: TransactionSizeBound
    ) async throws -> Proposal {
        // Parity with `start()`'s guard above and with `SDKSynchronizer.proposefulfillingPaymentURI`'s
        // `throwIfUnprepared()`: the encoder path below never touches the engine handle, so
        // without this check an unprepared call would fall straight through to the rust
        // backend instead of failing with the documented `synchronizerNotPrepared`.
        guard latestState.internalSyncStatus.isPrepared else {
            throw ZcashError.synchronizerNotPrepared
        }

        return try await transactionEncoder.proposeFulfillingPaymentFromURI(
            uri,
            accountUUID: accountUUID,
            sizeBound: sizeBound
        )
    }

    public func createProposedTransactions(
        proposal: Proposal,
        spendingKey: UnifiedSpendingKey
    ) async throws -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        try await createProposedTransactions(proposal: proposal, spendingKey: spendingKey, ovkPolicy: .sender)
    }

    public func createProposedTransactions(
        proposal: Proposal,
        spendingKey: UnifiedSpendingKey,
        ovkPolicy: OvkPolicy
    ) async throws -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        try await createProposedTransactions(proposal: proposal, spendingKey: spendingKey, ovkPolicy: ovkPolicy, sizeBound: .consensus)
    }

    public func createProposedTransactions(
        proposal: Proposal,
        spendingKey: UnifiedSpendingKey,
        ovkPolicy: OvkPolicy,
        sizeBound: TransactionSizeBound
    ) async throws -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        let transactions = try await broadcaster.createProposedTransactions(
            proposal: proposal,
            spendingKey: spendingKey,
            ovkPolicy: ovkPolicy,
            sizeBound: sizeBound
        )
        return submitTransactions(transactions)
    }

    public func createProposedTransactions(
        proposal: Proposal,
        spendingKey: UnifiedSpendingKey,
        ovkPolicy: OvkPolicy,
        sizeBound: TransactionSizeBound,
        seed: WalletSeed
    ) async throws -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        let transactions = try await broadcaster.createProposedTransactions(
            proposal: proposal,
            spendingKey: spendingKey,
            ovkPolicy: ovkPolicy,
            sizeBound: sizeBound,
            seed: seed
        )
        return submitTransactions(transactions)
    }

    // ── PCZT ──────────────────────────────────────────────────────────────────

    public func createPCZTFromProposal(accountUUID: AccountUUID, proposal: Proposal) async throws -> Pczt {
        try await createPCZTFromProposal(accountUUID: accountUUID, proposal: proposal, sizeBound: .consensus)
    }

    public func createPCZTFromProposal(accountUUID: AccountUUID, proposal: Proposal, sizeBound: TransactionSizeBound) async throws -> Pczt {
        // Captured before creation, so a `wipe()` meanwhile drops the migration mark below.
        let lifecycle = await submitPlanStore.currentLifecycle()
        let pczt = try await initializer.rustBackend.createPCZTFromProposal(
            accountUUID: accountUUID,
            proposal: proposal.inner,
            sizeBound: sizeBound
        )
        await submitPlanStore.markMigrationPCZT(
            pczt,
            of: proposal,
            rustBackend: initializer.rustBackend,
            lifecycle: lifecycle,
            logger: initializer.logger
        )
        return pczt
    }

    public func redactPCZTForSigner(pczt: Pczt) async throws -> Pczt {
        try await initializer.rustBackend.redactPCZTForSigner(pczt: pczt)
    }

    public func PCZTRequiresSaplingProofs(pczt: Pczt) async -> Bool {
        await initializer.rustBackend.PCZTRequiresSaplingProofs(pczt: pczt)
    }

    public func addProofsToPCZT(pczt: Pczt) async throws -> Pczt {
        return try await routeAdmission.withLease {
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            let container = initializer.container
            try await SaplingParameterDownloader.downloadParamsIfnotPresent(
                spendURL: initializer.spendParamsURL,
                spendSourceURL: initializer.saplingParamsSourceURL.spendParamFileURL,
                outputURL: initializer.outputParamsURL,
                outputSourceURL: initializer.saplingParamsSourceURL.outputParamFileURL,
                logger: initializer.logger,
                torClientProvider: {
                    let isTorEnabled = await sdkFlags.torEnabled
                    return isTorEnabled ? container.resolve(TorClient.self) : nil
                }
            )
            return try await initializer.rustBackend.addProofsToPCZT(pczt: pczt)
        }
    }

    public func createTransactionFromPCZT(pcztWithProofs: Pczt, pcztWithSigs: Pczt) async throws -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        let transactions = try await broadcaster.createTransactionFromPCZT(
            pcztWithProofs: pcztWithProofs,
            pcztWithSigs: pcztWithSigs
        )
        return submitTransactions(transactions)
    }

    // swiftlint:disable:next function_parameter_count
    public func signPCZTWithLedger(
        pczt: Pczt,
        accountUUID: AccountUUID,
        binding: LedgerAccountBinding,
        siblingAccounts: [LedgerSiblingAccount],
        transport: LedgerAPDUTransport,
        progress: (@Sendable (LedgerSigningProgress) -> Void)?
    ) async throws -> Pczt {
        try await LedgerSigner(rustBackend: initializer.rustBackend, logger: initializer.logger).sign(
            pczt: pczt,
            accountUUID: accountUUID,
            binding: binding,
            siblingAccounts: siblingAccounts,
            transport: transport,
            progress: progress
        )
    }

    // ── Transactions ──────────────────────────────────────────────────────────

    public var transactions: [ZcashTransaction.Overview] {
        get async { (try? await allTransactions()) ?? [] }
    }

    public var sentTransactions: [ZcashTransaction.Overview] {
        get async { (try? await allSentTransactions()) ?? [] }
    }

    public var receivedTransactions: [ZcashTransaction.Overview] {
        get async { (try? await allReceivedTransactions()) ?? [] }
    }

    public nonisolated func paginatedTransactions(of kind: TransactionKind = .all) -> PaginatedTransactionRepository {
        PagedTransactionRepositoryBuilder.build(initializer: initializer, kind: kind)
    }

    public func allTransactions() async throws -> [ZcashTransaction.Overview] {
        await droppingUnreconciled(try await enhanceWithState(transactionRepository.find(offset: 0, limit: Int.max, kind: .all)))
    }

    public func allTransactions(from transaction: ZcashTransaction.Overview, limit: Int) async throws -> [ZcashTransaction.Overview] {
        await droppingUnreconciled(try await enhanceWithState(transactionRepository.find(from: transaction, limit: limit, kind: .all)))
    }

    /// [#1755] During a recent-first RESTORE the scheduler scans a recent block that spends an older note
    /// before that note's origin block, so a self-send's change reads as a phantom "+receive" until the
    /// spend links. `ext_slipstream_v_tx_reconciled` flags those still-provisional txs, and we hold them out of
    /// the Activity list until their delta is final (genuine receives + already-linked sends still surface
    /// as soon as they appear).
    ///
    /// GATED ON `currentlyRecovering`: outside an active recovery this is a hard no-op — and we skip the
    /// view query entirely (this is the Activity-fetch hot path). A mined tx on an up-to-date wallet is real
    /// and must never be hidden. In the field the view was seen flagging a fresh Keystone send whose
    /// just-spent note stayed unlinked even after full sync AND an app restart, dropping the confirmed tx
    /// from Activity indefinitely — the "vanishing transaction" bug. The earlier "empty set outside
    /// recovery" assumption did not hold, so the recovery scope is now explicit (the transient dangling this
    /// guards against is a property of recent-first recovery scanning, not of a synced wallet).
    private func droppingUnreconciled(_ txs: [ZcashTransaction.Overview]) async -> [ZcashTransaction.Overview] {
        let recovering = currentlyRecovering
        // Optimization + fix: outside recovery `reconciledVisible` returns `txs` unchanged, so skip the
        // view query rather than fetch-then-discard on every Activity refresh.
        guard recovering else { return txs }
        let unreconciled = (try? await transactionRepository.unreconciledTxids()) ?? []
        let kept = Self.reconciledVisible(txs, unreconciled: unreconciled, recovering: recovering)
        // [#1755] Fires only during recovery now — provisional txs are gated and released as their spends
        // link, not held wholesale.
        initializer.logger.debug(
            "[slipstream] reconcile: holding \(txs.count - kept.count) provisional tx(s), surfacing \(kept.count)/\(txs.count)",
            file: #file,
            function: #function,
            line: #line
        )
        return kept
    }

    /// Pure: which txs the Activity list shows. Outside recovery (or with nothing flagged) every tx passes;
    /// during recovery the unreconciled txids (a dangling shielded spend per `ext_slipstream_v_tx_reconciled`)
    /// are held back until their delta is final. Static + pure so it is unit-testable.
    static func reconciledVisible(
        _ txs: [ZcashTransaction.Overview],
        unreconciled: Set<Data>,
        recovering: Bool
    ) -> [ZcashTransaction.Overview] {
        guard recovering, !unreconciled.isEmpty else { return txs }
        return txs.filter { !unreconciled.contains($0.rawID) }
    }

    /// T8.3.6 (UX): populate `ZcashTransaction.Overview.state` on fetched transactions (the
    /// Slipstream equivalent of `SDKSynchronizer.enhanceRawTransactionsWithState`). `find`
    /// leaves `state == nil`, so without this Zashi maps an INCOMING tx via
    /// `transaction.state == .pending` → `nil == .pending` → false → ".received" — a 0-conf
    /// mempool tx then wrongly shows "received" instead of "receiving". Pure mapping lives in
    /// `transactionsWithState`; here we just resolve the heights it needs: the chain tip for
    /// confirmations, and the fully scanned height for expiry. The engine reports that height
    /// through the wallet summary, so before the first summary it is 0 and no unmined transaction
    /// is expired, which is the right answer for a wallet that has not told us what it scanned.
    private func enhanceWithState(_ raw: [ZcashTransaction.Overview]) async -> [ZcashTransaction.Overview] {
        let tip = latestState.latestBlockHeight
        let currentHeight = tip != 0 ? tip : ((try? await initializer.rustBackend.maxScannedHeight()) ?? .zero)
        return Self.transactionsWithState(raw, currentHeight: currentHeight, scannedHeight: latestState.fullyScannedHeight)
    }

    public func getMemos(for rawID: Data) async throws -> [Memo] {
        try await transactionRepository.findMemos(for: rawID)
    }

    public func getMemos(for transaction: ZcashTransaction.Overview) async throws -> [Memo] {
        try await transactionRepository.findMemos(for: transaction.rawID)
    }

    public func getRecipients(for transaction: ZcashTransaction.Overview) async -> [TransactionRecipient] {
        (try? await transactionRepository.getRecipients(for: transaction.rawID)) ?? []
    }

    public func getTransactionOutputs(for transaction: ZcashTransaction.Overview) async -> [ZcashTransaction.Output] {
        (try? await transactionRepository.getTransactionOutputs(for: transaction.rawID)) ?? []
    }

    public func getTransactionOutputs(for transactions: [ZcashTransaction.Overview]) async -> [Data: [ZcashTransaction.Output]] {
        (try? await transactionRepository.getTransactionOutputs(for: transactions.map(\.rawID))) ?? [:]
    }

    public func fetchTxidsWithMemoContaining(searchTerm: String) async throws -> [Data] {
        try await transactionRepository.fetchTxidsWithMemoContaining(searchTerm: searchTerm)
    }

    public func enhanceTransactionBy(txId: TxId) async throws {
        return try await routeAdmission.withLease {
            let txIdData = txId.id.data
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            let response = try await initializer.blockDownloaderService.fetchTransaction(
                txId: txIdData,
                mode: await sdkFlags.ifTor(ServiceMode.txIdGroup(prefix: "fetch", txId: txIdData))
            )
            if response.status == .txidNotRecognized {
                try await initializer.rustBackend.setTransactionStatus(txId: txIdData, status: .txidNotRecognized)
            } else if let fetchedTransaction = response.tx {
                _ = try await initializer.rustBackend.decryptAndStoreTransaction(
                    txBytes: fetchedTransaction.raw.bytes,
                    minedHeight: fetchedTransaction.minedHeight
                )
            }
        }
    }

    // Immediate incoming transactions: straight to the wallet database, like
    // `SDKSynchronizer`; see `TrustedTransactionRecording`.

    func recordTrustedTransaction(_ rawTransaction: Data, txId: TxId) async throws {
        let storedTxId = try await initializer.rustBackend.decryptAndStoreTransaction(
            txBytes: rawTransaction.bytes,
            minedHeight: nil
        )
        guard storedTxId == Data(txId.id) else {
            throw ZcashError.synchronizerTrustedTransactionIdMismatch
        }
        try await initializer.rustBackend.setTransactionTrust(txId: storedTxId, trusted: true)
    }

    /// Marks a stored transaction as trusted or untrusted (ZIP 315). Internal to the SDK.
    func setTransactionTrust(txId: TxId, trusted: Bool) async throws {
        try await initializer.rustBackend.setTransactionTrust(txId: Data(txId.id), trusted: trusted)
    }

    // ── Height queries ────────────────────────────────────────────────────────

    public func latestHeight() async throws -> BlockHeight {
        return try await routeAdmission.withLease {
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            return try await initializer.lightWalletService.latestBlockHeight(mode: await sdkFlags.ifTor(.uniqueTor))
        }
    }

    // ── UTXO refresh ──────────────────────────────────────────────────────────

    public func refreshUTXOs(address: TransparentAddress, from height: BlockHeight) async throws -> RefreshedUTXOs {
        return try await routeAdmission.withLease {
            // Delegate via blockDownloaderService — same path as CompactBlockProcessor.refreshUTXOs.
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            let stream = try initializer.blockDownloaderService.fetchUnspentTransactionOutputs(
                tAddress: address.stringEncoded,
                startHeight: height,
                mode: await sdkFlags.ifTor(.uniqueTor)
            )
            var utxos: [UnspentTransactionOutputEntity] = []
            for try await utxo in stream {
                utxos.append(utxo)
            }
            var inserted: [UnspentTransactionOutputEntity] = []
            var skipped: [UnspentTransactionOutputEntity] = []
            for utxo in utxos {
                do {
                    try await initializer.rustBackend.putUnspentTransparentOutput(
                        txid: utxo.txid.bytes,
                        index: utxo.index,
                        script: utxo.script.bytes,
                        value: Int64(utxo.valueZat),
                        height: utxo.height
                    )
                    inserted.append(utxo)
                } catch {
                    skipped.append(utxo)
                }
            }
            return RefreshedUTXOs(inserted: inserted, skipped: skipped)
        }
    }

    // ── Exchange rate ─────────────────────────────────────────────────────────

    public nonisolated func refreshExchangeRateUSD() {
        Task {
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            guard await sdkFlags.exchangeRateEnabled else { return }
            let torClient = initializer.container.resolve(TorClient.self)
            do {
                try await sdkFlags.routeAdmission.withLease {
                    let isolatedClient = try await torClient.isolatedClient()
                    exchangeRateSubject.send(try await isolatedClient.getExchangeRateUSD())
                }
            } catch {
                // swallow exchange rate fetch errors (best-effort)
            }
        }
    }

    // ── Rescan / Rewind ───────────────────────────────────────────────────────

    public func rescanFrom(height: BlockHeight) async throws {
        let saplingActivationHeight = initializer.network.networkType == .mainnet
            ? ZcashMainnet().constants.saplingActivationHeight
            : ZcashTestnet().constants.saplingActivationHeight
        guard height >= saplingActivationHeight else {
            throw ZcashError.rescanFromHeightBellowSaplingActivation
        }
        let checkpointSource = initializer.container.resolve(CheckpointSource.self)
        let checkpoint = checkpointSource.birthday(for: height)
        try await initializer.rustBackend.truncateToChainState(chainState: checkpoint.treeState())
    }

    public nonisolated func rewind(_ policy: RewindPolicy) -> AnyPublisher<Void, Error> {
        let subject = PassthroughSubject<Void, Error>()
        Task {
            await self.rewindImpl(policy, subject)
        }
        return subject.eraseToAnyPublisher()
    }

    /// The actor-isolated body of `rewind(_:)`.
    private func rewindImpl(_ policy: RewindPolicy, _ subject: PassthroughSubject<Void, Error>) async {
        let height: BlockHeight?
        switch policy {
        case .quick:
            height = nil
        case .birthday:
            height = initializer.walletBirthday
        case .height(let rewindHeight):
            height = rewindHeight
        case .transaction(let transaction):
            guard let txHeight = transaction.anchor(network: initializer.network) else {
                subject.send(completion: .failure(ZcashError.synchronizerRewindUnknownArchorHeight))
                return
            }
            height = txHeight
        }

        // [MOB-1850] The stop/truncate/restart below is one lifecycle operation. The policy→height
        // resolution above is not: it touches no engine state and can fail the publisher outright.
        await retryCancellation.cancel {
            lifecycle.enqueue {
                await self.rewindOnLifecycleQueue(to: height, subject)
            }
        }.value
    }

    /// The queued body of `rewindImpl(_:_:)`, from the teardown to the restart.
    private func rewindOnLifecycleQueue(to height: BlockHeight?, _ subject: PassthroughSubject<Void, Error>) async {
        passGeneration += 1

        // [#1755 H1 / SCENARIO_MATRIX S15] Serialize with the engine — the same contract as
        // deleteAccount/importAccount: truncating while a pass is mid-write would let the
        // in-flight pass commit against the truncated chain state (the old SDK stopped the
        // processor inside `blockProcessor.rewind`; slipstream lost that parity). Stop →
        // truncate → restart. The restarted pass re-suggests from the truncated queue, and
        // the engine's scope-expansion re-baseline (E-5) makes the re-scan read as a genuine
        // climb. Restart on BOTH outcomes — a failed truncate must not leave the engine dead.
        let wasRunning = passIntendedRunning
        // [MOB-1850 hardening] See the identical comment in `importAccountOnLifecycleQueue`: without
        // this, `isRunning` and the poll loop both survive the stopped interval below, and a tick the
        // still-alive loop spawns fresh can publish state for the engine mid-truncate. `startImpl`
        // (below, on both outcomes when `wasRunning`) restores both.
        stopPolling()
        isRunning = false
        // [MOB-1850] Same contract as the account mutations: truncating the chain state under a
        // writer the engine could not account for is precisely what stopping first is meant to
        // rule out, so an unproved stop refuses the truncate instead of gambling on it. Reported
        // on the subject, the channel every other rewind failure uses.
        let report = await engine.stopForWalletChange()
        guard report.isQuiescent else {
            await restartAfterARefusedOperation(wasRunning: wasRunning)
            subject.send(completion: .failure(ZcashError.slipstreamEngineNotQuiescent(report)))
            return
        }

        do {
            let checkpointSource = initializer.container.resolve(CheckpointSource.self)
            if let height {
                let checkpoint = checkpointSource.birthday(for: height)
                try await initializer.rustBackend.truncateToChainState(chainState: checkpoint.treeState())
            } else {
                // Quick rewind: truncate to nearest checkpoint at the current latestBlockHeight.
                let currentHeight = latestState.latestBlockHeight
                let checkpoint = checkpointSource.birthday(for: currentHeight)
                try await initializer.rustBackend.truncateToChainState(chainState: checkpoint.treeState())
            }
            forgetSharedLocalBalanceRead()
            // [audit SDK-5 → E-3] No host cache to reset after a truncate: the summary is
            // engine-served per call (E-1). Engine COUNTERS are NOT reset here on purpose:
            // the handle survives a rewind, so `enhancedTxs`/`rangesCompleted` stay monotonic
            // and the SDK mirrors keep tracking them (mirrors reset only where the handle
            // dies: `wipe()` / `switchTo()`).
            if wasRunning {
                do {
                    try await startImpl(retry: false, resetRecoveryBudget: true)
                } catch {
                    publishStoppedWithError(error)
                }
            }
            subject.send(completion: .finished)
        } catch {
            forgetSharedLocalBalanceRead()
            if wasRunning {
                do {
                    try await startImpl(retry: false, resetRecoveryBudget: true)
                } catch {
                    publishStoppedWithError(error)
                }
            }
            subject.send(completion: .failure(error))
        }
    }

    /// Wipes all wallet data managed by this synchronizer.
    ///
    /// Mirrors `SDKSynchronizer.wipe()` + `CompactBlockProcessor.doWipe()`:
    /// 1. Wait for earlier lifecycle work, including retries, then stop the poll loop and cancel
    ///    later queued retry checks — none may access the files step 4 deletes.
    /// 2. `engine.stopForWalletChange()` — cancel any in-flight sync task, its scan at the next block.
    /// 3. `engine.close()` — free the Rust handle so no Rust-side state survives file deletion.
    /// 4. Delete `data.db` + its WAL (`-wal`) and shared-memory (`-shm`) siblings.
    /// 5. Delete the `fsBlockDbRoot` directory (parity with old SDK's `storage.clear()` +
    ///    FS-cache directory removal; Slipstream does not use it but the app may have created it).
    /// 6. Delete the submit-plan-store database file (`submitPlanStore.wipe()`) — restores the
    ///    documented `Synchronizer.wipe()` contract ("`Synchronizer.wipe()` deletes the plan
    ///    database file", MIGRATING.md) that only `SDKSynchronizer` used to honor ([#1976]).
    /// 7. Reset the state subject to `.zero` (status `.unprepared`), and keep the engine closed until
    ///    the next `prepare` opens it: a `switchTo(endpoint:)` before that only records the server.
    /// 8. Complete the returned publisher — or fail it if any file-removal throws.
    ///
    /// The publisher uses a `PassthroughSubject` driven by the lifecycle queue task.
    public nonisolated func wipe() -> AnyPublisher<Void, Error> {
        retryCancellation.cancel {
            torTransition.invalidate()
            let subject = PassthroughSubject<Void, Error>()
            lifecycle.enqueue { [weak self] in
                guard let self else {
                    subject.send(completion: .finished)
                    return
                }
                await self.wipeOnLifecycleQueue(subject)
            }
            return subject.eraseToAnyPublisher()
        }
    }

    /// The queued body of `wipe()`.
    private func wipeOnLifecycleQueue(_ subject: PassthroughSubject<Void, Error>) async {
        torIntendedRunning = nil
        passGeneration += 1
        // [MOB-1850] Captured before `isRunning` is cleared, for the same reason every account
        // mutation captures it: a wipe this method refuses must leave the pass as it found it.
        let wasRunning = passIntendedRunning
        // 1. Stop polling.
        stopPolling()
        // [MOB-1850] Every other teardown clears `isRunning` here too; wipe was the one path left standing.
        isRunning = false
        // Earlier retries have already drained before this lifecycle turn. Cancel later queued
        // retries, which also validate their pass generation before any store access. Joining here
        // would deadlock waiting for a retry whose lifecycle turn is behind this wipe.
        resubmissionTask?.cancel()

        // 2. Stop the in-flight sync (non-blocking cancel in Rust).
        // [MOB-1850] A wipe is a deliberate stop that brings no pass of its own back up, so a
        // recovery queued behind it must treat it like `stop()` and abandon: hence the stop-REQUEST
        // bump, on top of the `passGeneration` bump every takeover makes.
        stopRequestGeneration += 1
        // [MOB-1850] A wipe deletes the files every other operation reads, so it is the operation
        // that most needs the stop it is standing on to have been real. On an unproved stop it
        // frees nothing and deletes nothing: closing the handle under a live writer, or removing
        // the database out from under one, is worse than any wipe that did not happen.
        let report = await engine.stopForWalletChange()
        guard report.isQuiescent else {
            await restartAfterARefusedOperation(wasRunning: wasRunning)
            subject.send(completion: .failure(ZcashError.slipstreamEngineNotQuiescent(report)))
            return
        }

        // 3. Free the engine handle (exact-once — close() guards against double-free).
        let healthTransition = healthOwner.beginTransition(walletReset: true)
        pendingEndpointReconciliation = nil
        healthEngineClosed = true
        await engine.close()

        // 3a. Reset the per-handle tx-set-version mirror: the engine handle is being
        //     destroyed, so the Rust-side monotonic counter restarts at 0 on next open().
        lastTxSetVersion = 0
        lastRevealRecovering = false
        lastReadScannedHeight = 0
        lastReadHadUnexpiredUnmined = false

        // 3a-B4. Re-arm the stall watchdog: the handle is destroyed.
        resetStallWatchdog()

        // 3b. Close Swift-side DB connections before deleting files — mirrors
        //     SDKSynchronizer.wipe() prewipe closure (SDKSynchronizer.swift:759-760).
        transactionEncoder.closeDBConnection()
        transactionRepository.closeDBConnection()

        do {
            let fileManager = FileManager.default

            // 4. Remove data.db and its SQLite WAL/SHM siblings.
            // E.g. /path/data.db  → /path/data.db-wal, /path/data.db-shm.
            let dataDb = initializer.dataDbURL
            for suffix in ["", "-wal", "-shm"] {
                let targetURL = suffix.isEmpty
                    ? dataDb
                    : URL(fileURLWithPath: dataDb.path + suffix)
                if fileManager.fileExists(atPath: targetURL.path) {
                    try fileManager.removeItem(at: targetURL)
                }
            }

            // 5. Remove the fsBlockDbRoot directory tree (parity with old SDK wipe).
            let fsRoot = initializer.fsBlockDbRoot
            if fileManager.fileExists(atPath: fsRoot.path) {
                try fileManager.removeItem(at: fsRoot)
            }

            // 6. Delete the submit-plan-store database file — mirrors SDKSynchronizer.wipe()
            //    (SDKSynchronizer.swift:815-818), which wipes the plan store only when the
            //    wallet wipe succeeded (this `do` block only reaches here on success).
            await submitPlanStore.wipe()

            // 7. Reset state to unprepared/zero, stop sharing any read of the deleted files, and keep
            //    the engine closed until the next `prepare` opens it: a switch before that only
            //    records its server (`engineClosedByWipe`).
            forgetSharedLocalBalanceRead()
            engineClosedByWipe = true
            stateSubject.send(.zero)

            // 8. Signal completion after the selected route has settled.
            healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint)
            subject.send(completion: .finished)
        } catch {
            forgetSharedLocalBalanceRead()
            healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint)
            subject.send(completion: .failure(error))
        }
    }

    // ── Migration (Orchard -> Ironwood) ────────────────────────────────────────
    //
    // Thin forwards to `migrationHost.migration(for:)`'s per-account `OrchardMigration` actor (or,
    // for the three wallet-scope gate members, to the host itself) -- mirrors `SDKSynchronizer`'s
    // "MARK: Migration" section exactly. The two members that can broadcast (`submitNoteSplit`,
    // `performMigrationBroadcast`) are guarded here by `throwIfSyncingForMigrationBroadcast()`
    // -- an advisory point-in-time check, not a hard mutual-exclusion lock: sync and migration
    // broadcasts must never share a session, and hosts still sequence sessions themselves.
    // `proveMigrationTransactions` is deliberately NOT guarded: proving is what a SYNC session is
    // for. Neither is `takeMigrationPreparation`, which only RETRIEVES -- a proved preparation's
    // submission is the app's own ordinary path, not a delivery session of the engine's.
    // `recordMigrationPreparationBroadcast` is likewise unguarded: it RECORDS an outcome the app
    // already produced -- refusing the record because a sync is open would only delay the
    // engine's knowledge of a broadcast that already happened.

    public func migrationAdvanceStep(accountUUID: AccountUUID) async throws -> MigrationAdvance? {
        try await migrationHost.migration(for: accountUUID).advanceStep()
    }

    public func setMigrationNetworkUpgradeGateBypass(_ isBypassed: Bool) async {
        // Wallet-scoped: the host's one holder is shared by every account's migration.
        await migrationHost.setUpgradeGateBypass(isBypassed)
    }

    public func migrationAvailability() async throws -> MigrationAvailability {
        // Wallet-scoped (the gate depends on the chain alone), so this lives on the host, which
        // passes its own bypass holder's value, not on a per-account actor.
        try await migrationHost.migrationAvailability()
    }

    public func migrationProgress(accountUUID: AccountUUID) async throws -> MigrationProgress? {
        try await migrationHost.migration(for: accountUUID).migrationProgress()
    }

    public func proveMigrationTransactions(
        accountUUID: AccountUUID,
        _ instruction: [MigrationProveTarget],
        maxProofs: Int
    ) async throws -> MigrationProveOutcome {
        try await migrationHost.migration(for: accountUUID).proveTransactions(instruction, maxProofs: maxProofs)
    }

    public func takeMigrationPreparation(accountUUID: AccountUUID, byTxid txid: Data) async throws -> PreparedMigrationTransfer {
        // Captured before the preparation is taken, so a `wipe()` meanwhile drops the mark below.
        let lifecycle = await submitPlanStore.currentLifecycle()
        let prepared = try await migrationHost.migration(for: accountUUID).takePreparation(byTxid: txid)
        // Its submission keeps main's resubmission until expiry, even if every server rejects it.
        await submitPlanStore.markMigrationPreparation(txId: prepared.txid, lifecycle: lifecycle)
        return prepared
    }

    public func recordMigrationPreparationBroadcast(
        accountUUID: AccountUUID,
        _ prepared: PreparedMigrationTransfer,
        result: MigrationTransferResult
    ) async throws {
        try await migrationHost.migration(for: accountUUID).recordPreparationBroadcast(prepared, result: result)
    }

    public func migrationSyncWakeups(accountUUID: AccountUUID) async throws -> [MigrationSyncWakeup] {
        try await migrationHost.migration(for: accountUUID).syncWakeups()
    }

    public func estimatedMigrationChainTip() async throws -> BlockHeight {
        // Wallet-scoped (the samples come from the shared blocks table), so this lives on the
        // host, not on a per-account actor.
        try await migrationHost.estimatedChainTip()
    }

    public func estimatedMigrationSecondsPerBlock() async throws -> Double {
        try await migrationHost.estimatedSecondsPerBlock()
    }

    public func migrationTransactionStatuses(accountUUID: AccountUUID) async throws -> [MigrationTransactionStatus] {
        try await migrationHost.migration(for: accountUUID).transactionStatuses()
    }

    public func isNoteSplitNeeded(accountUUID: AccountUUID) async throws -> Bool {
        try await migrationHost.migration(for: accountUUID).isNoteSplitNeeded()
    }

    public func prepareNoteSplit(accountUUID: AccountUUID) async throws -> NoteSplitProposal {
        try await migrationHost.migration(for: accountUUID).prepareNoteSplit()
    }

    public func submitNoteSplit(
        accountUUID: AccountUUID,
        proposal: NoteSplitProposal,
        usk: UnifiedSpendingKey,
        options: MigrationNetworkPrivacyOptions
    ) async throws -> MigrationTransferResult {
        return try await routeAdmission.withLease {
            try throwIfSyncingForMigrationBroadcast()
            return try await migrationHost.migration(for: accountUUID).submitNoteSplit(proposal: proposal, usk: usk, options: options)
        }
    }

    public func proposeMigrationTransfers(accountUUID: AccountUUID) async throws -> MigrationSchedule {
        try await migrationHost.migration(for: accountUUID).proposeMigrationTransfers()
    }

    public func proposeImmediateMigration(
        accountUUID: AccountUUID,
        sourcePool: MigrationSourcePool
    ) async throws -> ImmediateMigrationProposal {
        try await migrationHost.migration(for: accountUUID).proposeImmediateMigration(sourcePool: sourcePool)
    }

    public func recordImmediateMigration(accountUUID: AccountUUID, txid: Data) async throws {
        try await migrationHost.migration(for: accountUUID).recordImmediateMigration(txid: txid)
    }

    public func residualAfterMigration(accountUUID: AccountUUID) async throws -> Zatoshi? {
        try await migrationHost.migration(for: accountUUID).residualAfterMigration()
    }

    public func lockMigrationResidual(accountUUID: AccountUUID) async throws -> Zatoshi {
        try await migrationHost.migration(for: accountUUID).lockMigrationResidual()
    }

    public func unlockMigrationResidual(accountUUID: AccountUUID) async throws -> Int {
        try await migrationHost.migration(for: accountUUID).unlockMigrationResidual()
    }

    public func estimateMigrationRuns(accountUUID: AccountUUID) async throws -> MigrationRunEstimate {
        try await migrationHost.migration(for: accountUUID).estimateMigrationRuns()
    }

    public func signAndStoreMigrationSchedule(accountUUID: AccountUUID, _ schedule: MigrationSchedule, usk: UnifiedSpendingKey) async throws {
        try await migrationHost.migration(for: accountUUID).signAndStoreMigrationSchedule(schedule, usk: usk)
    }

    public func performMigrationBroadcast(
        accountUUID: AccountUUID,
        _ instruction: MigrationBroadcastInstruction,
        options: MigrationNetworkPrivacyOptions
    ) async throws -> MigrationTransferResult {
        return try await routeAdmission.withLease {
            try throwIfSyncingForMigrationBroadcast()
            return try await migrationHost.migration(for: accountUUID).performBroadcast(instruction, options: options)
        }
    }

    public func isMigrationSyncBlocked() async -> Bool {
        await migrationHost.isSyncBlocked()
    }

    public nonisolated var migrationSyncBlockedStream: AnyPublisher<Bool, Never> {
        migrationHost.syncBlockedStream
    }

    public func hasOverdueMigrationTransfers(accountUUID: AccountUUID, useEstimatedTip: Bool) async throws -> Bool {
        try await migrationHost.migration(for: accountUUID).hasOverdueTransfers(useEstimatedTip: useEstimatedTip)
    }

    public func hasInvalidMigrationTransfers(accountUUID: AccountUUID) async throws -> Bool {
        try await migrationHost.migration(for: accountUUID).hasInvalidTransfers()
    }

    public func restartCurrentMigrationStep(accountUUID: AccountUUID) async throws -> MigrationRestartOutcome {
        try await migrationHost.migration(for: accountUUID).restartCurrentMigrationStep()
    }

    public func cancelMigrationRun(accountUUID: AccountUUID) async throws {
        try await migrationHost.migration(for: accountUUID).cancelMigrationRun()
    }

    public func refreshStaleMigrationTransfers(accountUUID: AccountUUID, usk: UnifiedSpendingKey?) async throws -> MigrationSchedule {
        try await migrationHost.migration(for: accountUUID).refreshStaleTransfers(usk: usk)
    }

    public func createUnsignedNoteSplitPCZTs(
        accountUUID: AccountUUID,
        for schedule: MigrationSchedule
    ) async throws -> [MigrationUnsignedTransferPczt] {
        try await migrationHost.migration(for: accountUUID).createUnsignedNoteSplitPCZTs(for: schedule)
    }

    public func storeSignedNoteSplitPCZTs(accountUUID: AccountUUID, _ signed: [MigrationSignedTransferPczt]) async throws -> PreparedMigrationTransfer {
        try await migrationHost.migration(for: accountUUID).storeSignedNoteSplitPCZTs(signed)
    }

    public func createUnsignedMigrationTransferPCZTs(
        accountUUID: AccountUUID,
        for schedule: MigrationSchedule
    ) async throws -> [MigrationUnsignedTransferPczt] {
        try await migrationHost.migration(for: accountUUID).createUnsignedTransferPCZTs(for: schedule)
    }

    public func storeSignedMigrationSchedulePCZTs(accountUUID: AccountUUID, _ signed: [MigrationSignedTransferPczt]) async throws {
        try await migrationHost.migration(for: accountUUID).storeSignedSchedulePCZTs(signed)
    }

    // ── Migration Keystone batch-signing (external signer ceremony) ───────────
    //
    // DB-free, account-free: unlike the migration group above, these forward straight to
    // `initializer.rustBackend` (no `migrationHost.migration(for:)` per-account actor) -- the same
    // way the ordinary PCZT operations above do (`createPCZTFromProposal`, `redactPCZTForSigner`,
    // ...) -- mirrors `SDKSynchronizer`'s "MARK: Migration Keystone batch-signing" section exactly.

    /// See ``Synchronizer/batchMigrationPcztsForSigning(_:maxActionsPerSession:)`` for the contract.
    public func batchMigrationPcztsForSigning(
        _ pczts: [MigrationUnsignedTransferPczt],
        maxActionsPerSession: Int
    ) async throws -> [[MigrationUnsignedTransferPczt]] {
        try await OrchardMigration.batchPcztsForSigning(
            welding: initializer.rustBackend,
            pczts: pczts,
            maxActionsPerSession: maxActionsPerSession
        )
    }

    /// See ``Synchronizer/buildKeystoneSignBatchQRParts(requestId:pczts:maxFragmentLen:)`` for the contract.
    public func buildKeystoneSignBatchQRParts(
        requestId: Data,
        pczts: [MigrationUnsignedTransferPczt],
        maxFragmentLen: Int
    ) async throws -> [String] {
        try await initializer.rustBackend.migrationKeystoneBuildSignBatchQrParts(
            requestId: requestId,
            pczts: pczts,
            maxFragmentLen: maxFragmentLen
        )
    }

    /// See ``Synchronizer/resetKeystoneSignBatchDecoder()`` for the contract.
    public func resetKeystoneSignBatchDecoder() async {
        await initializer.rustBackend.migrationKeystoneResetSignBatchDecoder()
    }

    /// See ``Synchronizer/decodeKeystoneSignBatchPart(_:expectedRequestId:)`` for the contract.
    public func decodeKeystoneSignBatchPart(_ part: String, expectedRequestId: Data) async throws -> KeystoneBatchDecodeResult {
        try await initializer.rustBackend.migrationKeystoneDecodeSignBatchPart(part, expectedRequestId: expectedRequestId)
    }

    /// See ``Synchronizer/applyKeystoneBatchSignatures(pczts:batchSignResponse:)`` for the contract.
    public func applyKeystoneBatchSignatures(
        pczts: [MigrationUnsignedTransferPczt],
        batchSignResponse: Data
    ) async throws -> [MigrationSignedTransferPczt] {
        try await initializer.rustBackend.migrationKeystoneApplyBatchSignatures(pczts: pczts, batchSignResponse: batchSignResponse)
    }

    /// Throws ``ZcashError/migrationBroadcastDuringSync`` when the synchronizer is actively syncing.
    ///
    /// Guards the two migration entry points that broadcast (``submitNoteSplit(accountUUID:proposal:usk:options:)``
    /// and ``performMigrationBroadcast(accountUUID:_:options:)``): sync and migration
    /// broadcasts must never share a session. Reads `latestState.internalSyncStatus` -- the same
    /// nonisolated status surface `start(retry:)`'s unprepared guard reads -- so the guard triggers on
    /// the syncing case only; unprepared/stopped/synced/disconnected/error all proceed. Advisory,
    /// point-in-time enforcement, not a hard mutual-exclusion lock: hosts still sequence sync and
    /// migration-broadcast sessions themselves.
    private func throwIfSyncingForMigrationBroadcast() throws {
        if case .syncing = latestState.internalSyncStatus {
            throw ZcashError.migrationBroadcastDuringSync
        }
    }

    // ── Server switch ─────────────────────────────────────────────────────────

    /// Switches the synchronizer to `endpoint` by re-opening the engine handle.
    ///
    /// Sequence:
    /// 1. F2: No-op immediately if `endpoint` equals `currentEndpoint` (same host + port + secure).
    ///    Prevents AutoServerSelection from restarting a sync pass when the benchmark selects the
    ///    same server already in use.
    /// 2. Between a completed `wipe()` and the moment the next `prepare` opens the engine: store
    ///    `endpoint` in `currentEndpoint` and return. Reopening the engine there would recreate the
    ///    deleted wallet database before `prepare` has initialized it; `prepare` instead provisions the
    ///    next wallet from the server recorded when it began and opens the engine at the one recorded
    ///    when its turn on the lifecycle queue comes. This is how a host names the server a reset wallet
    ///    uses. A switch made while `prepare` is opening the engine waits for it and is then an ordinary
    ///    switch, from step 1, so the engine ends on the server of the last switch.
    /// 3. Snapshot whether the sync was running (to decide whether to restart).
    /// 4. F3: If a sync is active, log a warning — the pass will restart from the current scan
    ///    queue position (no data loss, but a brief latency cost until the engine reconnects).
    /// 5. Stop polling + await `engine.stopForWalletChange()` — cancel any in-flight sync task, its
    ///    scan at the next block.
    /// 6. `engine.reopen(server:network:)` — close old handle + open new one bound
    ///    to the new endpoint (frees Rust-side tokio runtime, then allocates a fresh one).
    /// 7. Store `endpoint` in `currentEndpoint`.
    /// 8. If the engine was running before the switch, restart via `start(retry: false)`.
    public nonisolated func switchTo(endpoint: LightWalletEndpoint) async throws {
        // [MOB-1850] One lifecycle operation, the no-op check included: `currentEndpoint` is what
        // the check reads and what a queued switch ahead of this one may be about to change, so the
        // comparison belongs in this operation's own turn rather than before it.
        try await retryCancellation.cancel {
            torTransition.invalidate()
            return lifecycle.enqueueThrowing {
                try await self.switchToOnLifecycleQueue(endpoint: endpoint)
            }
        }.value
    }

    /// The queued body of `switchTo(endpoint:)`.
    private func switchToOnLifecycleQueue(endpoint: LightWalletEndpoint) async throws {
        torIntendedRunning = nil
        try OHTTPEndpoints.checkGatewayNetwork(host: endpoint.host, network: initializer.network.networkType)
        // F2: No-op on identical endpoint — avoids an unnecessary restart. Same-server rule:
        // host, port and TLS flag must all match (`isSameServer`). [MOB-1850] Checked BEFORE the
        // generation bump: a switch that turns out to be a no-op changes nothing about who owns the
        // engine, so it must not retire the running pass's in-flight tick.
        if endpoint.isSameServer(as: currentEndpoint), pendingEndpointReconciliation == nil {
            initializer.logger.debug(
                "switchTo: endpoint unchanged (\(endpoint.host):\(endpoint.port)) — no-op",
                file: #file, function: #function, line: #line
            )
            return
        }

        // After a wipe the engine stays closed until `prepare`, which opens it at this server. Nothing
        // runs and no handle exists, so the switch changes no owner and moves no generation.
        if engineClosedByWipe {
            let healthTransition = healthOwner.beginTransition()
            rebindEndpointServices(to: endpoint)
            healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint)
            initializer.logger.debug(
                "switchTo after wipe: \(endpoint.host):\(endpoint.port) recorded for the next prepare, engine stays closed",
                file: #file,
                function: #function,
                line: #line
            )
            return
        }

        // [MOB-1850] A real switch: it owns the engine from here, so it retires the ticks decided
        // for the pass it is replacing — including any stall recovery those ticks asked for.
        passGeneration += 1
        let wasRunning = passIntendedRunning

        // F3: Warn when a switch fires while sync is active — the pass will restart.
        // This is not an error: the scan queue is durable and resumes after reopen.
        // The warning surfaces in device logs so we can correlate slow-progress reports
        // with mid-sync server switches (H-B investigation).
        if wasRunning {
            initializer.logger.warn(
                "switchTo during active sync — pass will restart (old: \(currentEndpoint.host):\(currentEndpoint.port), new: \(endpoint.host):\(endpoint.port))",
                file: #file, function: #function, line: #line
            )
        }

        // Stop poll loop and cancel in-flight sync (also cancels in-flight summary task).
        // [MOB-1850] The `passGeneration` bump at the top of this turn is what retires a recovery
        // decided for the pass being replaced: it would otherwise interleave a second reopen
        // against the OLD endpoint with this one.
        stopPolling()
        isRunning = false
        // [MOB-1850] A switch REOPENS the handle, and a second handle onto a wallet the first one
        // may still be writing is a collision no endpoint change is worth. On an unproved stop the
        // switch is refused and the pass is put back where it was found.
        let report = await engine.stopForWalletChange()
        guard report.isQuiescent else {
            await restartAfterARefusedOperation(wasRunning: wasRunning)
            throw ZcashError.slipstreamEngineNotQuiescent(report)
        }

        // Re-open the engine handle against the new endpoint.
        let previousEndpoint = pendingEndpointReconciliation ?? currentEndpoint
        let healthTransition = healthOwner.beginTransition()
        defer { healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint) }
        healthEngineClosed = true
        try await engine.reopen(server: endpoint, network: initializer.network)
        healthEngineClosed = false

        // Publish the engine and Swift RPC route in the same lifecycle turn.
        rebindEndpointServices(to: endpoint)

        // Also reset the tx-set-version mirror: the new handle's counter starts from zero.
        lastTxSetVersion = 0
        lastRevealRecovering = false
        lastReadScannedHeight = 0
        // `lastReadHadUnexpiredUnmined` stays: it describes the rows last published, which a reopen
        // does not change. Only `wipe` clears it. With the height at 0 the first tick reads once.
        // B4: re-arm the stall watchdog for the new handle.
        resetStallWatchdog()

        // Restart if the engine was previously running.
        try await startAfterPublishingEndpoint(previousEndpoint: previousEndpoint, startsSync: wasRunning)
    }

    /// Publication is accepted only after its required restart succeeds. Subsequent route choices
    /// and ordinary resumes must restore the prior endpoint after a failed host rollback.
    private func startAfterPublishingEndpoint(previousEndpoint: LightWalletEndpoint, startsSync: Bool) async throws {
        pendingEndpointReconciliation = nil
        guard startsSync else { return }
        do {
            try await startImpl(retry: false, resetRecoveryBudget: true)
        } catch {
            pendingEndpointReconciliation = previousEndpoint
            // Off may have arrived during reopen, before this restart even began. Preserve it
            // while withholding the unaccepted endpoint from both Tor and Direct requests.
            routeAdmission.fence()
            throw error
        }
    }

    /// Called only after this lifecycle owner proves the engine stopped. Failure leaves the
    /// original target retained and networking fenced, including for the next ordinary resume.
    private func reconcileEndpointBeforeTorStart() async throws {
        guard let endpoint = pendingEndpointReconciliation else { return }
        let healthTransition = healthOwner.beginTransition()
        defer { healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint) }
        healthEngineClosed = true
        try await engine.reopen(server: endpoint, network: initializer.network)
        healthEngineClosed = false
        rebindEndpointServices(to: endpoint)
        lastTxSetVersion = 0
        lastRevealRecovering = false
        lastReadScannedHeight = 0
        // `lastReadHadUnexpiredUnmined` stays: it describes the rows last published, which a reopen
        // does not change. Only `wipe` clears it. With the height at 0 the first tick reads once.
        resetStallWatchdog()
        pendingEndpointReconciliation = nil
    }

    /// Called only after a successful reopen, or while a wipe keeps the engine closed. No
    /// suspension separates replacement from endpoint publication or the subsequent restart.
    private func rebindEndpointServices(to endpoint: LightWalletEndpoint) {
        let service = makeEndpointService(
            endpoint,
            initializer.container.resolve(TorClient.self),
            initializer.container.resolve(SDKFlags.self),
            initializer.network.networkType
        )
        endpointService.replace(with: service)
        currentEndpoint = endpoint
        initializer.endpoint = endpoint
        healthOwner.recordPublishedEndpoint(endpoint)
    }

    // ── Bounded rebuild (restartSync) ───────────────────────────────────────────

    /// [MOB-1850] Rebuilds the engine at `endpoint` and starts a pass regardless of whether one was
    /// running. See `Synchronizer.restartSync(at:)`'s doc for when a host calls this.
    public nonisolated func restartSync(at endpoint: LightWalletEndpoint) async throws {
        // A caller cancelled while this restart is still queued — the app backgrounding while a
        // terminal rebuild waits its turn — must not have the restart run behind the stop that
        // background enqueued: the queued task is unstructured and inherits no cancellation, so the
        // flag carries the caller's cancellation across the queue boundary. Once the restart has
        // begun executing it completes; a stop queued behind it then has the final word.
        let callerCancelled = CancellationFlag()
        try await withTaskCancellationHandler {
            try await retryCancellation.cancel {
                try OHTTPEndpoints.checkGatewayNetwork(host: endpoint.host, network: initializer.network.networkType)
                torTransition.invalidate()
                return lifecycle.enqueueThrowing {
                    if callerCancelled.isCancelled {
                        throw CancellationError()
                    }
                    try await self.restartSyncImpl(at: endpoint)
                }
            }.value
        } onCancel: {
            callerCancelled.markCancelled()
        }
    }

    /// The queued body of `restartSync(at:)`. `switchToOnLifecycleQueue`'s sibling: the same
    /// teardown/reopen/reset shape, but with neither of that operation's two conditions —
    /// `restartSync` is called precisely because the ordinary paths declined to rebuild: there is no
    /// same-endpoint no-op (the point is to rebuild a handle a failed reopen may have left closed,
    /// even at the endpoint already in use), and it starts unconditionally rather than only when
    /// `wasRunning` (the host calls this after a stall recovery gave up and stopped the pass, so
    /// nothing IS running by the time this runs).
    private func restartSyncImpl(at endpoint: LightWalletEndpoint) async throws {
        torIntendedRunning = nil
        try OHTTPEndpoints.checkGatewayNetwork(host: endpoint.host, network: initializer.network.networkType)
        guard latestState.internalSyncStatus.isPrepared else {
            throw ZcashError.synchronizerNotPrepared
        }
        // [MOB-1850] Past the guard, so this really is taking the pass over: retire every tick
        // decided for whatever the engine was doing before (a live pass, or the aftermath of a
        // recovery that already gave up).
        passGeneration += 1
        let wasRunning = passIntendedRunning
        stopPolling()
        isRunning = false
        // [MOB-1850] `switchToOnLifecycleQueue`'s reasoning verbatim: this rebuilds the handle, so
        // an unproved stop must not be built on. Unlike a switch this is usually called when
        // nothing is running, in which case there is nothing to put back.
        let report = await engine.stopForWalletChange()
        guard report.isQuiescent else {
            await restartAfterARefusedOperation(wasRunning: wasRunning)
            throw ZcashError.slipstreamEngineNotQuiescent(report)
        }

        let previousEndpoint = pendingEndpointReconciliation ?? currentEndpoint
        let healthTransition = healthOwner.beginTransition()
        defer { healthOwner.settle(transition: healthTransition, endpoint: currentEndpoint) }
        healthEngineClosed = true
        try await engine.reopen(server: endpoint, network: initializer.network)
        healthEngineClosed = false
        rebindEndpointServices(to: endpoint)

        // The new handle's engine-side counters start at zero, so the emission mirrors must too —
        // same reasoning as `switchToOnLifecycleQueue` and the recovery restart.
        lastTxSetVersion = 0
        lastRevealRecovering = false
        lastReadScannedHeight = 0
        // `lastReadHadUnexpiredUnmined` stays: it describes the rows last published, which a reopen
        // does not change. Only `wipe` clears it. With the height at 0 the first tick reads once.
        resetStallWatchdog(resetRecoveryBudget: true)

        // `startImpl`, not the public `start()`: this operation is holding the queue, and a queued
        // call would wait for itself. Unconditional — unlike `switchToOnLifecycleQueue`'s
        // `if wasRunning`, this is the one lifecycle operation that starts a pass regardless of
        // whether one was running, which is the whole point of a "restart after nothing is left
        // running" API.
        try await startAfterPublishingEndpoint(previousEndpoint: previousEndpoint, startsSync: true)
    }

    /// [v0.7 P1b] Replaces the alternate-server list at runtime — the host calls this
    /// when the user's server-selection consent changes (e.g. Automatic ⇄ Manual).
    /// A non-empty list arms per-pass probe-then-commit + wire failover; an EMPTY list
    /// revokes it (probe skipped, failover disarmed — the configured endpoint is used
    /// exclusively, exact single-server behavior). Takes effect from the NEXT sync
    /// pass; an in-flight pass keeps the config it started with.
    public func setAlternateEndpoints(_ endpoints: [LightWalletEndpoint]) async {
        await engine.setAlternates(endpoints)
    }

    // ── Seed check ────────────────────────────────────────────────────────────

    public func isSeedRelevantToAnyDerivedAccount(seed: [UInt8]) async throws -> Bool {
        try await initializer.rustBackend.isSeedRelevantToAnyDerivedAccount(seed: seed)
    }

    // ── Server evaluation ─────────────────────────────────────────────────────

    /// Bounds every server-benchmark probe (`probe(_:timeoutSeconds:using:)`) so a slow or
    /// unreachable candidate cannot hold up `evaluateBestOf` / `evaluateServerSwitch` past this
    /// many seconds — the endpoint's own gRPC single-call default is a much longer 30 s, which
    /// is fine for a real request but far too slow for a benchmark that must return promptly.
    /// Matches the app-side `evaluationTimeoutSeconds`. `internal` so tests can reference it.
    static let serverProbeTimeoutSeconds: Double = 5
    /// Probe bound with Tor enabled: a fresh circuit plus a TLS handshake through it routinely
    /// takes longer than the direct bound, and a benchmark that times out every clearnet fallback
    /// leaves the wallet with nowhere to go when the gateway is down.
    static let serverProbeTimeoutSecondsOverTor: Double = 20

    public func evaluateBestOf(
        endpoints: [LightWalletEndpoint],
        fetchThresholdSeconds: Double = 60.0,
        nBlocksToFetch: UInt64 = 100,
        kServers: Int = 3,
        network: NetworkType = .mainnet
    ) async -> [LightWalletEndpoint] {
        let measured = await measureEndpoints(endpoints: endpoints, network: network)
        return measured
            .prefix(kServers)
            .map { $0.endpoint }
    }

    /// Slipstream benchmarks by a single `getInfo` round trip per candidate —
    /// `fetchThresholdSeconds` and `nBlocksToFetch` are accepted for protocol conformance but
    /// unused, because this conformer has no block-fetch phase.
    public func evaluateServerSwitch(
        current: LightWalletEndpoint,
        candidates: [LightWalletEndpoint],
        fetchThresholdSeconds _: Double,
        nBlocksToFetch _: UInt64,
        network: NetworkType
    ) async -> LightWalletEndpoint? {
        await ServerSwitchDecision.evaluate(
            current: current,
            candidates: candidates,
            thresholds: .roundTrip,
            logger: initializer.logger
        ) { endpoints in
            await self.measureEndpoints(endpoints: endpoints, network: network)
        }
    }

    /// Measures one candidate's `getInfo` round trip, bounded to `timeoutSeconds` so a slow or
    /// unreachable server cannot hold up the benchmark it is part of. Returns `nil` on timeout
    /// or any error — the caller ranks only the survivors. Closes `service`'s connections on
    /// every path: a bounded probe that leaked its ephemeral gRPC connection on timeout would
    /// defeat the point of bounding it. `internal` so tests can exercise it directly.
    static func probe(
        _ endpoint: LightWalletEndpoint,
        timeoutSeconds: Double,
        using service: LightWalletService,
        mode: ServiceMode = .direct
    ) async -> (roundTrip: TimeInterval, info: LightWalletdInfo)? {
        let start = DispatchTime.now()
        let info = try? await withTaskTimeout(UInt64(timeoutSeconds * 1_000_000_000)) {
            try await service.getInfo(mode: mode)
        }
        let elapsed = DispatchTime.now().secondsSince(start)
        await service.closeConnections()
        guard let info else { return nil }
        return (roundTrip: elapsed, info: info)
    }

    /// Ranks `endpoints` by `getInfo` round-trip time, ascending (best first), applying the
    /// same health checks as `SDKSynchronizer`'s benchmark: chain name, consensus branch id,
    /// and the loose synced-height check. A custom-parameter network may reach servers that
    /// identify with a different base chain and report a nonstandard consensus branch id, so
    /// only the chain-name and branch-id checks are skipped for it, mirroring
    /// `ValidateServerAction`; the synced-height check runs for every network. Delegates to
    /// ephemeral connections from `SDKSynchronizer.makeService`, retaining OHTTP gateway routing
    /// and Tor privacy for every probe.
    private func measureEndpoints(
        endpoints: [LightWalletEndpoint],
        network: NetworkType
    ) async -> [ServerSwitchDecision.MeasuredEndpoint] {
        do {
            return try await routeAdmission.withLease {
                await self.measureAdmittedEndpoints(endpoints: endpoints, network: network)
            }
        } catch {
            return []
        }
    }

    private func measureAdmittedEndpoints(
        endpoints: [LightWalletEndpoint],
        network: NetworkType
    ) async -> [ServerSwitchDecision.MeasuredEndpoint] {
        var results: [ServerSwitchDecision.MeasuredEndpoint] = []
        let torClient = initializer.container.resolve(TorClient.self)
        let sdkFlags = initializer.container.resolve(SDKFlags.self)
        let probeTimeout = await sdkFlags.torEnabled ? Self.serverProbeTimeoutSecondsOverTor : Self.serverProbeTimeoutSeconds

        await withTaskGroup(of: (LightWalletEndpoint, TimeInterval, LightWalletdInfo)?.self) { group in
            for endpoint in endpoints {
                group.addTask {
                    // S7: pass wallet network on every production path
                    let service = SDKSynchronizer.makeService(endpoint: endpoint, tor: torClient, sdkFlags: sdkFlags, networkType: network)
                    let mode = await sdkFlags.ifTor(ServiceMode.torInGroup("SlipstreamSynchronizer.evaluateBestOf(\(endpoint))"))
                    guard let probed = await Self.probe(
                        endpoint,
                        timeoutSeconds: probeTimeout,
                        using: service,
                        mode: mode
                    ) else {
                        return nil
                    }
                    return (endpoint, probed.roundTrip, probed.info)
                }
            }

            let isCustomNetwork = initializer.network.customActivationHeights != nil
            let spacing = TargetBlockSpacing(network: initializer.network)

            for await result in group {
                guard let (endpoint, elapsed, info) = result, elapsed > 0 else { continue }

                // Rule out servers that report a tip the SDK can't use. This comes before anything converts or adds to the
                // height, and it applies to custom networks too, which skip the branch id check below.
                guard let tipHeight = BlockHeight(serverHeight: info.blockHeight) else { continue }

                if !isCustomNetwork {
                    guard (info.chainName == "main" && network == .mainnet)
                        || (info.chainName == "test" && network == .testnet)
                        || (info.chainName == "regtest" && network == .regtest) else {
                        continue
                    }

                    guard
                        let localBranchID = try? initializer.rustBackend.consensusBranchIdFor(
                            height: Int32(tipHeight)
                        ),
                        let remoteBranchID = ConsensusBranchID.fromString(info.consensusBranchID),
                        remoteBranchID == localBranchID
                    else {
                        continue
                    }
                }

                // Rule out servers that are syncing, stuck, or probably on the wrong fork.
                // Deliberately loose — `info.estimatedHeight` may be quite inaccurate; see `ServerSyncCheck`.
                guard ServerSyncCheck.isSynced(blockHeight: info.blockHeight, estimatedHeight: info.estimatedHeight, spacing: spacing) else {
                    continue
                }

                results.append(ServerSwitchDecision.MeasuredEndpoint(endpoint: endpoint, score: elapsed))
            }
        }

        return results.sorted { $0.score < $1.score }
    }

    // ── Birthday / timestamp ──────────────────────────────────────────────────

    public nonisolated func estimateBirthdayHeight(for date: Date) -> BlockHeight {
        initializer.container.resolve(CheckpointSource.self).estimateBirthdayHeight(for: date)
    }

    public nonisolated func estimateTimestamp(for height: BlockHeight) -> TimeInterval? {
        initializer.container.resolve(CheckpointSource.self).estimateTimestamp(for: height)
    }

    // ── Tor ───────────────────────────────────────────────────────────────────

    public nonisolated var torTransitionState: TorTransitionState? { torTransition.snapshot }

    public nonisolated func torTransitionUpdates() -> AsyncStream<TorTransitionState> { torTransition.updates() }

    public nonisolated func requestTorTransition(enabled: Bool) -> TorTransitionRequest {
        makeTorTransition(enabled: enabled)
    }

    private nonisolated func makeTorTransition(
        enabled: Bool,
        startsSync: Bool = false,
        resetRecoveryBudget: Bool = true
    ) -> TorTransitionRequest {
        return retryCancellation.cancel {
            torTransition.begin(
                enabled: enabled,
                health: healthOwner,
                startsSync: startsSync,
                resetRecoveryBudget: resetRecoveryBudget
            ) { request in
                self.routeAdmission.require(enabled)
                request.configure(
                    activate: { [weak self, weak request] in
                        guard let self, let request else { return Task { throw CancellationError() } }
                        if startsSync {
                            return Task { try await self.applyTorMode(request) }
                        }
                        return self.lifecycle.enqueueThrowing { try await self.applyTorMode(request) }
                    },
                    cancellation: { [weak self, weak request] in
                        guard let self, let request, !request.hasAcquired else { return }
                        self.scheduleTorRetirement(request)
                    },
                    dormantCancelled: { [weak self, weak request] in
                        guard let self, let request else { return }
                        self.torTransition.publish(request, phase: .cancelled)
                        self.scheduleTorRetirement(request)
                    }
                )
            }
        }
    }

    /// Owns native-only cleanup independently of the already-completed request observer.
    /// Also used by tests to deliver a delayed retirement through the real lifecycle boundary.
    ///
    /// First cancels the background retry pass, then queues the retirement. This may run under
    /// `TorRouteTransition`'s lock, so retry-path cancellation handlers must never call back into
    /// the Tor coordinator.
    @discardableResult
    nonisolated func scheduleTorRetirement(_ request: TorTransitionRequest) -> Task<Void, Never> {
        retryCancellation.cancel {
            lifecycle.enqueue { await self.retireNativePassAfterFailedAcquisition(request) }
        }
    }

    private func retireNativePassAfterFailedAcquisition(_ request: TorTransitionRequest) async {
        guard request.isCancelled, !request.hasAcquired,
              routeAdmission.isFenced,
              torTransition.canRetirePredecessor(of: request),
              retiredTorRouteGeneration != request.retiringRouteGeneration else { return }
        retiredTorRouteGeneration = request.retiringRouteGeneration
        guard passIntendedRunning else { return }
        torIntendedRunning = torIntendedRunning ?? passIntendedRunning
        passGeneration += 1
        isRunning = false
        stopPolling()
        // This stops only the native sync loop. Broadcasts the app already admitted keep their
        // HTTP/runtime resources and original route: no close, rebind or free. The background
        // retry pass was cancelled when `scheduleTorRetirement` queued this turn.
        let report = await engine.stop()
        publishStoppedState()
        if let reason = report.refusalReason {
            initializer.logger.warn(
                "Tor acquisition retirement could not prove native quiescence: \(reason)",
                file: #file,
                function: #function,
                line: #line
            )
        }
    }

    public nonisolated func tor(enabled: Bool) async throws {
        try await requestTorTransition(enabled: enabled).apply()
    }

    private func applyTorMode(_ request: TorTransitionRequest) async throws {
        let sdkFlags = initializer.container.resolve(SDKFlags.self)
        let torClient = initializer.container.resolve(TorClient.self)
        var ownsEngine = false
        do {
            try torTransition.check(request)
            try await sdkFlags.routeAdmission.drain(deadline: request.acquisitionDeadline)
            try torTransition.check(request)
            try torTransition.acquired(request)
            ownsEngine = true
            let wasRunning = request.startsSync || (torIntendedRunning ?? passIntendedRunning)
            torIntendedRunning = wasRunning
            passGeneration += 1
            isRunning = false
            stopPolling()
            let report = await engine.stop()
            try torTransition.check(request)
            publishStoppedState()
            await sdkFlags.torFlagUpdate(request.enabled)
            try torTransition.check(request)
            guard report.isQuiescent else { throw TorTransitionState.Failure.nonquiescent }
            try await reconcileEndpointBeforeTorStart()
            try torTransition.check(request)
            torTransition.publish(request, phase: .starting)
            let deadline = DispatchTime.now().uptimeNanoseconds + 60_000_000_000
            if request.enabled {
                // Cancelling the owned task cancels its structured preparation waiter immediately.
                // Runtime close stays in awaited cleanup so no delayed close can retire a successor.
                try torTransition.check(request)
                let native = wasRunning ? try (engine as? any SlipstreamTorStarting)?.makeTorStartup(deadline: deadline) : nil
                if wasRunning && native == nil { throw TorTransitionState.Failure.startupFailed }
                if let native { request.onCancellation { native.cancel() } }
                do {
                    try await withThrowingTaskGroup(of: Void.self) { group in
                        group.addTask { try await torClient.prepare(deadline: deadline) }
                        if let native {
                            group.addTask {
                                try await self.startImpl(
                                    retry: false,
                                    resetRecoveryBudget: request.resetRecoveryBudget,
                                    routeTransition: true,
                                    torStartup: native
                                )
                            }
                        }
                        do {
                            while try await group.next() != nil {}
                        } catch {
                            native?.cancel()
                            group.cancelAll()
                            try? await torClient.close()
                            throw error
                        }
                    }
                } catch {
                    native?.cancel()
                    throw error
                }
            } else {
                if !(await sdkFlags.exchangeRateEnabled) { try await torClient.close() }
                try torTransition.check(request)
                if wasRunning { try await startImpl(retry: false, resetRecoveryBudget: true, routeTransition: true, torRequest: request) }
            }
            try torTransition.check(request)
            torTransition.publish(request, phase: .applying)
            if request.enabled && wasRunning { try await publishStartedPass(request: request) }
            try torTransition.commit(request, health: healthOwner, endpoint: currentEndpoint) {
                rebindEndpointServices(to: currentEndpoint)
                sdkFlags.routeAdmission.install(request.enabled)
            }
            torIntendedRunning = nil
            retiredTorRouteGeneration = nil
        } catch {
            if ownsEngine {
                stopPolling()
                isRunning = false
                _ = await engine.stop()
                try? await torClient.close()
            }
            if error is CancellationError {
                torTransition.publish(request, phase: .cancelled)
                if !ownsEngine { request.cancel(error: error) }
                throw error
            }
            let failure = error as? TorTransitionState.Failure
                ?? ((error as? URLError)?.code == .timedOut ? .startupTimedOut : .startupFailed)
            torTransition.publish(request, phase: .failed, failure: failure)
            if !ownsEngine { request.cancel(error: failure) }
            throw failure
        }
    }

    public func exchangeRateOverTor(enabled: Bool) async throws {
        let sdkFlags = initializer.container.resolve(SDKFlags.self)
        let torClient = initializer.container.resolve(TorClient.self)
        if enabled {
            try await torClient.prepare()
        } else {
            // Only close if plain Tor is also disabled.
            let torEnabled = await sdkFlags.torEnabled
            if !torEnabled {
                try await torClient.close()
            }
        }
        await sdkFlags.exchangeRateFlagUpdate(enabled)
    }

    public func isTorSuccessfullyInitialized() async -> Bool? {
        if routeAdmission.selectedTor, let state = torTransition.snapshot, state.requestedEnabled {
            switch state.phase {
            case .ready: return true
            case .failed: return false
            default: return nil
            }
        }
        let sdkFlags = initializer.container.resolve(SDKFlags.self)
        return await sdkFlags.torClientInitializationSuccessfullyDone
    }

    /// Makes an HTTP request through the OHTTP relay and gateway, inside the route admission: a Tor switch
    /// waits for it to end, and a switch in progress refuses it.
    ///
    /// A passthrough host is admitted by the gateway's host list before anything is sent for it. The list is
    /// fetched only through OHTTP, on this request's own route (over Tor when the request rides Tor), and a
    /// host it does not carry is refused with `ZcashError.ohttpUnsupportedHost`: nothing is reached directly.
    public func httpRequestOverOHTTP(for request: URLRequest, viaTor: Bool) async throws -> (data: Data, response: HTTPURLResponse) {
        return try await routeAdmission.withLease {
            let network = initializer.network.networkType
            guard let url = request.url, let host = url.host else {
                throw ZcashError.ohttpUnsupportedHost
            }
            // A host that is not a fixed destination needs the list of the wallet's gateway, so OHTTP on for it.
            guard OHTTPThirdPartyHosts.isFixedDestination(url, host: host) || OHTTPEndpoints.gatewayHost(for: network) != nil else {
                throw ZcashError.ohttpUnsupportedHost
            }
            let route = try OHTTPEndpoints.proxyRoute(for: host, network: network)
            // Tor mode puts every relay leg on Tor, whatever the caller asked for.
            let torMode = await initializer.container.resolve(SDKFlags.self).torEnabled
            let transport = externalOHTTPTransport(route: route, viaTor: viaTor || torMode)
            // The inner request: the caller's fields without the connection's own, the alias credentials the
            // gateway injects stripped, the body read out of its stream when it has one.
            let bhttp = try OHTTPExternalHTTP.innerRequest(for: request)
            // The list is refreshed over this transport, so on the request's own route and inside this lease.
            try await OHTTPThirdPartyHosts.admit(
                url: url,
                host: host,
                network: network,
                exchange: OHTTPThirdPartyHosts.exchange(through: transport, timeoutMS: OHTTPThirdPartyHosts.admissionRefreshTimeoutMS)
            )
            let response = try await transport.roundTrip(request: bhttp, timeoutMS: 30_000)
            OHTTPThirdPartyHosts.noteAnswer(status: response.status, body: response.body, host: host, network: network)
            guard let httpResp = HTTPURLResponse(
                url: url,
                statusCode: response.status,
                httpVersion: "HTTP/1.1",
                headerFields: Dictionary(response.headers, uniquingKeysWith: { $1 })
            ) else { throw ZcashError.ohttpResponseError }
            return (response.body, httpResp)
        }
    }

    /// The transport of an HTTP request to a host the gateway serves, on `route`. With `viaTor` the relay POST
    /// and the key-configuration GET ride Tor circuits; otherwise they go to the relay on clearnet.
    private func externalOHTTPTransport(route: (gatewayHost: String, relayURL: String), viaTor: Bool) -> OHTTPTransport {
        // Pluggable sender: when viaTor is true, the relay POST (and key-config GET) ride Tor circuits.
        let httpSender: OHTTPTransport.HTTPSender
        if viaTor {
            // C-08: a sealed request is never resent (the gateway answers a repeated nonce with 409); it is
            // tried again, on a new circuit, only when it failed before any of it was sent.
            httpSender = { [weak self] request, maxBytes in
                guard let self else { throw ZcashError.ohttpTransportError }
                return try await self.httpTorClient().isolatedClient().httpRequestSentOnce(for: request, maxBytes: maxBytes)
            }
        } else {
            httpSender = { request, maxBytes in
                // S4: use boundedDataWithDeadline for 100s timeout
                let (data, response) = try await OHTTPTransport.boundedDataWithDeadline(
                    for: request,
                    maxBytes: maxBytes
                )
                guard let httpResponse = response as? HTTPURLResponse else {
                    throw OHTTPError.transportError("Invalid response type")
                }
                return (data, httpResponse)
            }
        }

        return OHTTPTransport(
            gatewayHost: route.gatewayHost,
            relayURL: route.relayURL,
            clientTraceIdPrefix: OHTTPEndpoints.effectiveClientTraceIdPrefix,
            walletNetwork: initializer.network.networkType,
            viaTor: viaTor,
            httpSender: httpSender
        )
    }

    public func httpStreamOverOHTTP(for request: URLRequest, viaTor: Bool) async throws -> OHTTPStreamedResponse {
        let admission = routeAdmission
        let lease = try admission.acquire()
        let streamed = try await TorNetworkAdmission.$current.withValue(lease) {
        // Tor mode puts every relay leg on Tor, whatever the caller asked for.
        let torMode = await initializer.container.resolve(SDKFlags.self).torEnabled
        return try await OHTTPExternalHTTP.stream(
            request,
            network: initializer.network.networkType,
            viaTor: viaTor || torMode,
            torSender: { [weak self] request, maxBytes in
                guard let self else { throw ZcashError.ohttpTransportError }
                return try await self.httpTorClient().isolatedClient().httpRequestSentOnce(for: request, maxBytes: maxBytes)
            },
            torStreamSender: { [weak self] request, maxBytes in
                guard let self else { throw ZcashError.ohttpTransportError }
                return try await self.httpTorClient().isolatedClient().httpPostStream(for: request, maxBytes: maxBytes)
            }
        )
        }
        let body = TorAdmittedResponseBody(body: streamed.body, lease: lease)
        return OHTTPStreamedResponse(response: streamed.response, body: AsyncThrowingStream(unfolding: { try await body.next() }))
    }

    // swiftlint:disable function_parameter_count
    /// This synchronizer owns a Tor client of its own, so it makes the Tor decision itself
    /// rather than taking the protocol default's blanket refusal — the same gate and the same
    /// ownership as `SDKSynchronizer`. The runtime never leaves the `TorClient` actor: it opens
    /// the session, and the crate takes an isolated client of its own while doing so.
    ///
    /// A direct session to the predefined servers with OHTTP on for the wallet's network keeps only the servers
    /// the gateway carries: a passthrough host is admitted by the gateway's host list. That list is refreshed
    /// first, fetched only through OHTTP on the route the wallet's HTTP requests take (over Tor in Tor mode),
    /// inside the route admission; when the refresh fails, or a Tor switch is in progress, the list held is
    /// used. Nothing is reached directly for it.
    public func makeVotingRoundSession(
        backend: VotingRustBackend,
        inputs: VotingSessionInputs,
        binding: VotingSessionBinding,
        route: VotingTransportRoute,
        isCustomServer: Bool,
        epoch: UInt64
    ) async throws -> VotingRoundSession {
        switch route {
        case .direct:
            // A Tor switch in progress refuses the lease: the refresh is skipped and the session opens on the
            // list held.
            try? await routeAdmission.withLease {
                let network = initializer.network.networkType
                if OHTTPThirdPartyHosts.refreshesBeforeSessionOpen(route: route, isCustomServer: isCustomServer, network: network),
                   let gateway = OHTTPEndpoints.gatewayHost(for: network),
                   let proxy = try? OHTTPEndpoints.proxyRoute(for: gateway, network: network) {
                    // Tor mode puts the refresh on Tor, as it does every relay leg of the HTTP requests.
                    let torMode = await initializer.container.resolve(SDKFlags.self).torEnabled
                    let transport = externalOHTTPTransport(route: proxy, viaTor: torMode)
                    await OHTTPThirdPartyHosts.refresh(
                        network: network,
                        exchange: OHTTPThirdPartyHosts.exchange(through: transport, timeoutMS: OHTTPThirdPartyHosts.sessionRefreshTimeoutMS)
                    )
                }
            }
            return try backend.makeSession(
                inputs: inputs,
                binding: binding,
                torRuntime: nil,
                isCustomServer: isCustomServer,
                epoch: epoch
            )
        case .tor:
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            let torEnabled = await sdkFlags.torEnabled
            let exchangeRateEnabled = await sdkFlags.exchangeRateEnabled

            guard torEnabled || exchangeRateEnabled else {
                throw ZcashError.torNotEnabled
            }

            let torClient = initializer.container.resolve(TorClient.self)

            return try await torClient.makeVotingRoundSession(
                backend: backend,
                inputs: inputs,
                binding: binding,
                isCustomServer: isCustomServer,
                epoch: epoch
            )
        }
    }
    // swiftlint:enable function_parameter_count

    /// `Synchronizer.httpRequestOverTor` (public API, unchanged): bounded at the relay response limit.
    public func httpRequestOverTor(for request: URLRequest, retryLimit: UInt8) async throws -> (data: Data, response: HTTPURLResponse) {
        return try await routeAdmission.withLease {
            try await httpRequestOverTor(for: request, maxBytes: OHTTPTransport.maxRelayResponseBytes, retryLimit: retryLimit)
        }
    }

    public func httpRequestOverTor(for request: URLRequest, maxBytes: Int, retryLimit: UInt8) async throws -> (data: Data, response: HTTPURLResponse) {
        return try await routeAdmission.withLease {
            try await httpTorClient().isolatedClient().httpRequest(for: request, maxBytes: maxBytes, retryLimit: retryLimit)
        }
    }

    /// The Tor client the HTTP requests over Tor isolate theirs from. Throws unless Tor or the
    /// exchange-rate Tor client is enabled.
    private func httpTorClient() async throws -> TorClient {
        let sdkFlags = initializer.container.resolve(SDKFlags.self)
        let torEnabled = await sdkFlags.torEnabled
        let exchangeRateEnabled = await sdkFlags.exchangeRateEnabled
        guard torEnabled || exchangeRateEnabled else {
            throw ZcashError.torNotEnabled
        }
        return initializer.container.resolve(TorClient.self)
    }

    public nonisolated func httpGetOverTor(
        for request: URLRequest,
        retryLimit: UInt8,
        timeoutMilliseconds: UInt64
    ) async throws -> (data: Data, response: HTTPURLResponse) {
        let deadline = try TorHTTPRequestExecutor.deadline(
            timeoutMilliseconds: timeoutMilliseconds,
            now: torHTTPUptime()
        )
        let context = TorHTTPRequestContext(deadlineUptime: deadline, now: torHTTPUptime)
        return try await context.run { context in
            try await self.routeAdmission.withLease {
                let torClient = try await self.httpGetClient(context: context)
                return try await torClient.httpGet(for: request, retryLimit: retryLimit, context: context)
            }
        }
    }

    private func httpGetClient(context: TorHTTPRequestContext) async throws -> TorClient {
        try context.checkCancellation()
        let sdkFlags = initializer.container.resolve(SDKFlags.self)
        let torEnabled = await sdkFlags.torEnabled
        let exchangeRateEnabled = await sdkFlags.exchangeRateEnabled
        guard torEnabled || exchangeRateEnabled else {
            throw ZcashError.torNotEnabled
        }
        return initializer.container.resolve(TorClient.self)
    }

    // ── Transparent / UTXO helpers ────────────────────────────────────────────

    // [G1, docs/slipstream/2026-07-08-grpc-privacy-map.md] These helpers send
    // wallet-identifying data (transparent addresses, UTXO queries) — with Tor
    // enabled they MUST ride isolated circuits, exactly like the old
    // SDKSynchronizer. The thin-host port hardcoded `.direct` here; restored
    // to `ifTor(.uniqueTor)` old-SDK parity 2026-07-08.

    public func checkSingleUseTransparentAddresses(accountUUID: AccountUUID) async throws -> TransparentAddressCheckResult {
        return try await routeAdmission.withLease {
            let dbData = initializer.dataDbURL.osStr()
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            return try await initializer.lightWalletService.checkSingleUseTransparentAddresses(
                dbData: dbData,
                networkType: initializer.network.networkType,
                accountUUID: accountUUID,
                mode: await sdkFlags.ifTor(.uniqueTor)
            )
        }
    }

    public func updateTransparentAddressTransactions(address: String) async throws -> TransparentAddressCheckResult {
        return try await routeAdmission.withLease {
            let dbData = initializer.dataDbURL.osStr()
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            return try await initializer.lightWalletService.updateTransparentAddressTransactions(
                address: address,
                start: 0,
                end: -1,
                dbData: dbData,
                networkType: initializer.network.networkType,
                mode: await sdkFlags.ifTor(.uniqueTor)
            )
        }
    }

    public func fetchUTXOsBy(address: String, accountUUID: AccountUUID) async throws -> TransparentAddressCheckResult {
        return try await routeAdmission.withLease {
            let dbData = initializer.dataDbURL.osStr()
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            return try await initializer.lightWalletService.fetchUTXOsByAddress(
                address: address,
                dbData: dbData,
                networkType: initializer.network.networkType,
                accountUUID: accountUUID,
                mode: await sdkFlags.ifTor(.uniqueTor)
            )
        }
    }

    // ── Tree state ────────────────────────────────────────────────────────────

    public func getTreeState(height: UInt64) async throws -> Data {
        return try await routeAdmission.withLease {
            let sdkFlags = initializer.container.resolve(SDKFlags.self)
            let treeState = try await initializer.lightWalletService.getTreeState(
                BlockID(height: height),
                mode: await sdkFlags.ifTor(.uniqueTor)
            )
            return try treeState.serializedData()
        }
    }

    // ── Database debug ────────────────────────────────────────────────────────

    public nonisolated func debugDatabase(sql: String) -> String {
        transactionRepository.debugDatabase(sql: sql)
    }
}

// MARK: - Private helpers

private extension SlipstreamSynchronizer {
    func allSentTransactions() async throws -> [ZcashTransaction.Overview] {
        try await enhanceWithState(transactionRepository.findSent(offset: 0, limit: Int.max))
    }

    func allReceivedTransactions() async throws -> [ZcashTransaction.Overview] {
        try await enhanceWithState(transactionRepository.findReceived(offset: 0, limit: Int.max))
    }

    // [#1755] Mirrors SDKSynchronizer.submitTransactions after zcash #1757 (multiserver
    // submission): consumes [CreatedTransaction] (was [ZcashTransaction.Overview]) and adopts the
    // "trust the network over the submit-side error" recovery branch. Submission is shared SDK
    // logic — slipstream only owns the sync path — so this stays byte-for-byte the SDK behaviour.
}

extension SlipstreamSynchronizer {
    func submitTransactions(_ transactions: [CreatedTransaction]) -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        let health = OHTTPHealthFailureOwner()
        var iterator = transactions.makeIterator()
        var submitFailed = false

        let admission = routeAdmission
        return AsyncThrowingStream(unfolding: {
            guard let transaction = iterator.next() else { return nil }

            if submitFailed {
                return .notAttempted(txId: transaction.txId)
            } else {
                return try await admission.withLease {
                    let attempt = health.makeAttempt()
                    do {
                        try await health.withAttempt(attempt) {
                            try await self.transactionEncoder.submit(transaction: transaction.encodedTransaction)
                        }
                        // [Engine API v2 §4.5 / E-4] Surface the just-broadcast tx: poke the engine
                        // (`notify_tx_change`), which bumps the snapshot's `txSetVersion` (+ a tag-5
                        // ring event for ring consumers) — the poll loop's version compare re-fetches
                        // and emits on the next tick (≤ the poll cadence). One path for every host.
                        // Fire-and-forget; never delays the submit stream.
                        Task { await self.engine.notifyTxChange() }
                        return TransactionSubmitResult.success(txId: transaction.txId)
                    } catch ZcashError.serviceSubmitFailed(let error) {
                        // The server could not be reached. That includes its height not being readable, the first request of a submission.
                        submitFailed = true
                        health.adoptFailure(from: attempt)
                        return TransactionSubmitResult.grpcFailure(txId: transaction.txId, error: error)
                    } catch let TransactionEncoderError.submitError(code, message) {
                        // If the server already has this tx, the broadcast landed — treat as success.
                        if await health.withAttempt(health.makeAttempt(), operation: {
                            await self.transactionEncoder.isTransactionKnownToServer(txId: transaction.txId)
                        }) {
                            return TransactionSubmitResult.success(txId: transaction.txId)
                        }
                        submitFailed = true
                        health.adoptFailure(from: attempt)
                        return TransactionSubmitResult.submitFailure(txId: transaction.txId, code: code, description: message)
                    } catch TransactionEncoderError.notSubmittable(let refusal) {
                        // The SDK refused to submit the transaction because it cannot be valid in the next block. Nothing reached the
                        // network, so there is no server to ask whether it knows the transaction.
                        submitFailed = true
                        return TransactionSubmitResult.submitFailure(txId: transaction.txId, code: refusal.code, description: refusal.description)
                    } catch {
                        health.adoptFailure(from: attempt)
                        throw error
                    }
                }
            }
        })
    }
}

extension SlipstreamSynchronizer: TrustedTransactionRecording {}

extension SlipstreamSynchronizer: OHTTPHealthProviding {
    public nonisolated var ohttpHealthBinding: OHTTPHealthBinding? { healthOwner }

    public func makeOHTTPHealthSession(route: OHTTPHealthRoute, generation: UUID) async throws -> OHTTPHealthSession {
        try await makeOHTTPHealthSession(route: route, generation: generation) { await self.healthBinding() }
    }

    func makeOHTTPHealthSession(
        route: OHTTPHealthRoute,
        generation: UUID,
        lookup: @Sendable () async -> OHTTPHealthProbeBinding
    ) async throws -> OHTTPHealthSession {
        let token = try healthOwner.readyToken()
        let binding = await lookup()
        guard try healthOwner.readyToken() == token else { throw OHTTPHealthError.bindingUnavailable }
        try binding.validate(route)
        let session = try OHTTPHealthSession(route: route, generation: generation, bindingID: token, ownerID: healthOwner.ownerID)
        try healthOwner.admit(session)
        return session
    }

    public nonisolated func probeOHTTPHealth(session: OHTTPHealthSession) async -> OHTTPHealthProbeResult {
        await probeOHTTPHealth(session: session) { await self.healthBinding() }
    }

    nonisolated func probeOHTTPHealth(
        session: OHTTPHealthSession,
        lookup: @escaping @Sendable () async -> OHTTPHealthProbeBinding
    ) async -> OHTTPHealthProbeResult {
        guard healthOwner.accepts(session) else { return OHTTPHealthProbe.cancelled(session: session) }
        let result = await OHTTPHealthProbe.run(session: session) { budget in
            let binding = await lookup()
            guard self.healthOwner.accepts(session) else { throw CancellationError() }
            return try await binding.probe(session: session, budget: budget)
        }
        guard healthOwner.accepts(session) else {
            return OHTTPHealthProbe.cancelled(session: session, startedAt: result.startedAtNanoseconds)
        }
        return result
    }

    func healthBinding() async -> OHTTPHealthProbeBinding {
        let viaTor = await initializer.container.resolve(SDKFlags.self).torEnabled
        return OHTTPHealthProbeBinding(
            endpoint: currentEndpoint,
            network: initializer.network.networkType,
            viaTor: viaTor,
            tor: initializer.container.resolve(TorClient.self)
        )
    }
}

extension SlipstreamSynchronizer: TorTransitionProviding {}
