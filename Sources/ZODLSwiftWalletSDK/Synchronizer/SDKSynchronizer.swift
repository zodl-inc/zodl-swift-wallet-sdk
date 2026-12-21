//
//  SDKSynchronizer.swift
//  ZODLSwiftWalletSDK
//
//  Created by Francisco Gindre on 11/6/19.
//  Copyright © 2019 Electric Coin Company. All rights reserved.
//

import Foundation
import Combine
import os

/// Synchronizer implementation for UIKit and iOS 16+
// swiftlint:disable type_body_length file_length
public class SDKSynchronizer: AwaitableStopSynchronizer {
    private nonisolated let healthOwner: OHTTPHealthBinding

    public var alias: ZcashSynchronizerAlias { initializer.alias }

    private lazy var streamsUpdateQueue = { DispatchQueue(label: "streamsUpdateQueue_\(initializer.alias.description)") }()
    private let stateSubject = CurrentValueSubject<SynchronizerState, Never>(.zero)
    public var stateStream: AnyPublisher<SynchronizerState, Never> { stateSubject.eraseToAnyPublisher() }
    public private(set) var latestState: SynchronizerState = .zero

    private let eventSubject = PassthroughSubject<SynchronizerEvent, Never>()
    public var eventStream: AnyPublisher<SynchronizerEvent, Never> { eventSubject.eraseToAnyPublisher() }

    private let exchangeRateUSDSubject = CurrentValueSubject<FiatCurrencyResult?, Never>(nil)
    public var exchangeRateUSDStream: AnyPublisher<FiatCurrencyResult?, Never> { exchangeRateUSDSubject.eraseToAnyPublisher() }

    let metrics: SDKMetrics
    public let logger: Logger
    var exchangeRateTor: TorClient?
    var httpTor: TorClient?
    let sdkFlags: SDKFlags

    // Don't read this variable directly. Use `status` instead. And don't update this variable directly use `updateStatus()` methods instead.
    private var underlyingStatus: GenericActor<InternalSyncStatus>
    var status: InternalSyncStatus {
        get async { await underlyingStatus.value }
    }

    let blockProcessor: CompactBlockProcessor
    lazy var blockProcessorEventProcessingQueue = { DispatchQueue(label: "blockProcessorEventProcessingQueue_\(initializer.alias.description)") }()

    public let initializer: Initializer
    public var connectionState: ConnectionState
    public let network: ZcashNetwork
    private var transactionEncoder: TransactionEncoder
    private let transactionRepository: TransactionRepository

    private let syncSessionIDGenerator: SyncSessionIDGenerator
    private let syncSession: SyncSession
    private let syncSessionTicker: SessionTicker
    var latestBlocksDataProvider: LatestBlocksDataProvider
    private let submitPlanStore: SubmitPlanStoring

    /// The one migration host this synchronizer owns (see `OrchardMigrationHost`'s type doc: each
    /// synchronizer holds exactly one). Resolved via `initializer.container`, following the same
    /// pattern as `sdkFlags`/`submitPlanStore` above; unlike those, the *registration* also happens
    /// here rather than in `Dependencies.setup`, because the host's only production initializer
    /// takes a fully-built `Initializer`, which does not exist yet when `Dependencies.setup` runs
    /// (it runs from `Initializer`'s own `static setup`, before the instance itself is constructed).
    /// Registering immediately before resolving still gives tests the same override seam as every
    /// other container-resolved dependency: `container.mock(type: OrchardMigrationHost.self, ...)`
    /// before building the `Initializer` under test.
    private let migrationHost: OrchardMigrationHost

    private var broadcasterStorage: SDKBroadcaster?
    public var broadcaster: Broadcaster { sdkBroadcaster }
    private var sdkBroadcaster: SDKBroadcaster {
        guard let broadcasterStorage else {
            preconditionFailure("Broadcaster accessed before initialization")
        }
        return broadcasterStorage
    }

    /// Creates an SDKSynchronizer instance
    /// - Parameter initializer: a wallet Initializer object
    public convenience init(initializer: Initializer) {
        self.init(
            status: .unprepared,
            initializer: initializer,
            transactionEncoder: WalletTransactionEncoder(initializer: initializer),
            transactionRepository: initializer.transactionRepository,
            blockProcessor: CompactBlockProcessor(
                initializer: initializer,
                walletBirthdayProvider: { initializer.walletBirthday }
            ),
            syncSessionTicker: .live
        )
    }

    init(
        status: InternalSyncStatus,
        initializer: Initializer,
        transactionEncoder: TransactionEncoder,
        transactionRepository: TransactionRepository,
        blockProcessor: CompactBlockProcessor,
        syncSessionTicker: SessionTicker
    ) {
        self.connectionState = .idle
        self.underlyingStatus = GenericActor(status)
        self.healthOwner = OHTTPHealthBinding(endpoint: initializer.endpoint)
        self.initializer = initializer
        self.transactionEncoder = transactionEncoder
        self.transactionRepository = transactionRepository
        self.blockProcessor = blockProcessor
        self.network = initializer.network
        self.metrics = initializer.container.resolve(SDKMetrics.self)
        self.logger = initializer.logger
        self.syncSessionIDGenerator = initializer.container.resolve(SyncSessionIDGenerator.self)
        self.syncSession = SyncSession(.nullID)
        self.syncSessionTicker = syncSessionTicker
        self.latestBlocksDataProvider = initializer.container.resolve(LatestBlocksDataProvider.self)
        self.sdkFlags = initializer.container.resolve(SDKFlags.self)
        self.submitPlanStore = initializer.container.resolve(SubmitPlanStoring.self)

        // `[weak initializer]` breaks the initializer -> container -> closure -> initializer cycle
        // (`initializer` owns `container`, and `container` would otherwise hold this closure -- and
        // therefore `initializer` -- for its own lifetime). The `nil` branch is unreachable: this
        // closure only ever runs synchronously from `resolve`, on the next line, while `initializer`
        // is still alive; by the time anything could resolve this singleton again, `resolve` has
        // already cached the instance and will not invoke the factory a second time.
        initializer.container.register(type: OrchardMigrationHost.self, isSingleton: true) { [weak initializer] _ in
            guard let initializer else {
                preconditionFailure("OrchardMigrationHost resolved after its Initializer was released")
            }
            return OrchardMigrationHost(initializer: initializer)
        }
        self.migrationHost = initializer.container.resolve(OrchardMigrationHost.self)

        self.broadcasterStorage = SDKBroadcaster(
            transactionEncoder: transactionEncoder,
            initializer: initializer,
            logger: logger,
            eventSubject: eventSubject,
            submitPlanStore: submitPlanStore,
            multiEndpointSubmitter: initializer.container.resolve(MultiEndpointSubmitter.self),
            transactionRepository: transactionRepository,
            chainTip: { [weak self] in self?.latestState.latestBlockHeight ?? 0 },
            statusCheck: { [weak self] in
                guard let self else {
                    throw ZcashError.synchronizerNotPrepared
                }
                try self.throwIfUnprepared()
            }
        )

        initializer.lightWalletService.connectionStateChange = { [weak self] oldState, newState in
            self?.connectivityStateChanged(oldState: oldState, newState: newState)
        }

        Task(priority: .high) { [weak self] in
            await self?.subscribeToProcessorEvents(blockProcessor)
        }
    }

    deinit {
        healthOwner.retire()
        Task { [blockProcessor] in
            await blockProcessor.stop()
        }
    }

    func updateStatus(_ newValue: InternalSyncStatus, updateExternalStatus: Bool = true) async {
        let oldValue = await underlyingStatus.update(newValue)
        logger.info("Synchronizer's status updated from \(oldValue) to \(newValue)")
        await notify(oldStatus: oldValue, newStatus: newValue, updateExternalStatus: updateExternalStatus)
    }

    func throwIfUnprepared() throws {
        if !latestState.internalSyncStatus.isPrepared {
            throw ZcashError.synchronizerNotPrepared
        }
    }

    func checkIfCanContinueInitialisation() -> ZcashError? {
        if let initialisationError = initializer.urlsParsingError {
            return initialisationError
        }

        return nil
    }

    public func prepare(
        with seed: [UInt8]?,
        walletBirthday: BlockHeight?,
        name: String,
        keySource: String?
    ) async throws -> Initializer.InitializationResult {
        guard await status == .unprepared else { return .success }
        try OHTTPEndpoints.checkGatewayNetwork(host: initializer.endpoint.host, network: initializer.network.networkType)

        if let error = checkIfCanContinueInitialisation() {
            throw error
        }

        // A custom network the Rust core refused is not registered: nothing can be prepared on it.
        if let customNetworkRefusal = initializer.customNetworkRefusal {
            throw customNetworkRefusal
        }

        let initResult = try await self.initializer.initialize(
            with: seed,
            walletBirthday: walletBirthday,
            name: name,
            keySource: keySource
        )

        switch initResult {
        case .seedRequired, .seedNotRelevant:
            return initResult
        case .success:
            break
        }

        await latestBlocksDataProvider.updateWalletBirthday(initializer.walletBirthday)
        await latestBlocksDataProvider.updateScannedData()

        await updateStatus(.disconnected, updateExternalStatus: false)

        await resolveWitnessesFix()

        return .success
    }

    /// Starts the synchronizer
    /// - Throws: ZcashError when failures occur
    public func start(retry: Bool = false) async throws {
        switch await status {
        case .unprepared:
            throw ZcashError.synchronizerNotPrepared

        case .syncing:
            logger.warn("warning: Synchronizer started when already running. Next sync process will be started when the current one stops.")
            await exchangeRateTor?.wake()
            await httpTor?.wake()
            await sdkFlags.sdkStarted()
            /// This may look strange but `CompactBlockProcessor` has mechanisms which can handle this situation. So we are fine with calling
            /// it's start here.
            await blockProcessor.start(retry: retry)

        case .stopped, .synced, .disconnected, .error:
            if await migrationHost.isSyncBlocked() {
                throw ZcashError.migrationSyncBlocked
            }

            // The hybrid suite's sender contexts are prepared ahead of the sync's requests (nothing for classic keys).
            OHTTPNative.warmSenderPool()
            await sdkFlags.sdkStarted()
            let walletSummary = try? await initializer.rustBackend.getWalletSummary()
            let recoveryProgress = walletSummary?.recoveryProgress

            var syncProgress: Float = 0.0
            var areFundsSpendable = false

            if let scanProgress = walletSummary?.scanProgress {
                let composedNumerator = Float(scanProgress.numerator) + Float(recoveryProgress?.numerator ?? 0)
                let composedDenominator = Float(scanProgress.denominator) + Float(recoveryProgress?.denominator ?? 0)

                let progress: Float
                if composedDenominator == 0 {
                    progress = 1.0
                } else {
                    progress = composedNumerator / composedDenominator
                }

                // this shouldn't happen but if it does, we need to get notified by clients and work on a fix
                if progress > 1.0 {
                    throw ZcashError.rustScanProgressOutOfRange("\(progress)")
                }

                areFundsSpendable = scanProgress.isComplete

                syncProgress = progress
            }
            await updateStatus(.syncing(syncProgress, areFundsSpendable))
            await exchangeRateTor?.wake()
            await httpTor?.wake()
            await blockProcessor.start(retry: retry)
        }
    }

    /// Stops the synchronizer and joins its processor-owned sync, mempool, rewind, poll and action work.
    /// Caller cancellation does not interrupt the owned drain.
    public func stopAndWait() async {
        await stopTask().value
    }

    /// Requests a stop and returns immediately while the stop body runs in its own task.
    public func stop() {
        _ = stopTask()
    }

    /// Both entry points own exactly one stop task. Caller cancellation cannot skip its teardown.
    private func stopTask() -> Task<Void, Never> {
        Task(priority: .high) {
            await self.stopImpl()
        }
    }

    private func stopImpl() async {
        await sdkFlags.sdkStopped()

        await blockProcessor.stopAndWait()
        await exchangeRateTor?.sleep()
        await httpTor?.sleep()
    }

    /// Card-only final resource release. The redeemer has serialized and drained
    /// every card operation before calling this helper.
    func closeGiftCardResources() async throws {
        // Tor's service cache drops native connection owners synchronously. The
        // direct gRPC service's detached NIO shutdown is not an awaited drain.
        await initializer.lightWalletService.closeConnections()
        try await exchangeRateTor?.close()
        exchangeRateTor = nil
        try await httpTor?.close()
        httpTor = nil
        try await initializer.container.resolve(TorClient.self).close()
    }

    // MARK: Witnesses Fix

    private func resolveWitnessesFix() async {
        let gate = WitnessesFixGate(
            currentVersion: Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String,
            userDefaults: UserDefaults.standard,
            alias: initializer.alias
        )

        let decision = gate.decide()
        logger.info("Witnesses fix: \(decision)")

        if decision.shouldRunFix {
            await initializer.rustBackend.fixWitnesses()
        }

        // Recorded only once the repair has been attempted, so that a launch interrupted part-way
        // through retries instead of recording a repair that never completed.
        gate.recordCurrentVersion()
    }

    // MARK: Connectivity State

    func connectivityStateChanged(oldState: ConnectionState, newState: ConnectionState) {
        connectionState = newState
        streamsUpdateQueue.async { [weak self] in
            self?.eventSubject.send(.connectionStateChanged(newState))
        }
    }

    // MARK: Handle CompactBlockProcessor.Flow

    private func subscribeToProcessorEvents(_ processor: CompactBlockProcessor) async {
        let eventClosure: CompactBlockProcessor.EventClosure = { [weak self] event in
            switch event {
            case let .failed(error):
                await self?.failed(error: error)

            case let .finished(height):
                await self?.finished(lastScannedHeight: height)

            case let .foundTransactions(transactions, range):
                self?.foundTransactions(transactions: transactions, in: range)

            case let .handledReorg(reorgHeight, rewindHeight):
                // log reorg information
                self?.logger.info("handling reorg at: \(reorgHeight) with rewind height: \(rewindHeight)")

            case let .progressUpdated(syncProgress, areFundsSpendable):
                await self?.progressUpdated(syncProgress, areFundsSpendable)

            case .syncProgress:
                break

            case let .storedUTXOs(utxos):
                self?.storedUTXOs(utxos: utxos)

            case .startedEnhancing, .startedFetching, .startedSyncing:
                break

            case .stopped:
                await self?.updateStatus(.stopped)

            case .minedTransaction(let transaction):
                self?.notifyMinedTransaction(transaction)
            }
        }

        await processor.updateEventClosure(identifier: "SDKSynchronizer", closure: eventClosure)
    }

    private func failed(error: Error) async {
        await updateStatus(.error(error))
    }

    private func finished(lastScannedHeight: BlockHeight) async {
        await latestBlocksDataProvider.updateScannedData()

        await updateStatus(.synced)
    }

    private func foundTransactions(transactions: [ZcashTransaction.Overview], in range: CompactBlockRange) {
        guard !transactions.isEmpty else { return }

        streamsUpdateQueue.async { [weak self] in
            self?.eventSubject.send(.foundTransactions(transactions, range))
        }
    }

    private func progressUpdated(_ syncProgress: Float, _ areFundsSpendable: Bool) async {
        let newStatus = InternalSyncStatus(syncProgress, areFundsSpendable)
        await updateStatus(newStatus)
    }

    private func storedUTXOs(utxos: (inserted: [UnspentTransactionOutputEntity], skipped: [UnspentTransactionOutputEntity])) {
        streamsUpdateQueue.async { [weak self] in
            self?.eventSubject.send(.storedUTXOs(utxos.inserted, utxos.skipped))
        }
    }

    // MARK: Synchronizer methods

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
        // Stop sync if running
        let status = await self.status
        var stopped = false
        if status != .stopped && status != .disconnected {
            await blockProcessor.stop()
            await exchangeRateTor?.sleep()
            await httpTor?.sleep()
            stopped = true
        }

        // called when a new account is imported
        let latestBlockHeight = try? await initializer.lightWalletService.latestBlockHeight(
            mode: await sdkFlags.ifTor(.uniqueTor)
        )
        // A tip that doesn't fit `UInt32` is treated like a tip that couldn't be fetched.
        let chainTip = latestBlockHeight.flatMap { UInt32(exactly: $0) }

        let checkpointSource = initializer.container.resolve(CheckpointSource.self)

        guard let chainTip else {
            throw ZcashError.synchronizerNotPrepared
        }

        let checkpoint = checkpointSource.birthday(for: birthday ?? BlockHeight(chainTip))

        let accountUUID = try await initializer.rustBackend.importAccount(
            ufvk: ufvk,
            seedFingerprint: seedFingerprint,
            zip32AccountIndex: zip32AccountIndex,
            treeState: checkpoint.treeState(),
            recoverUntil: chainTip,
            purpose: purpose,
            name: name,
            keySource: keySource
        )

        // Restart sync
        if stopped {
            try await start(retry: false)
        }

        return accountUUID
    }

    public func proposeTransfer(accountUUID: AccountUUID, recipient: Recipient, amount: Zatoshi, memo: Memo?) async throws -> Proposal {
        try await proposeTransfer(accountUUID: accountUUID, recipient: recipient, amount: amount, memo: memo, sizeBound: .consensus)
    }

    public func proposeTransfer(
        accountUUID: AccountUUID,
        recipient: Recipient,
        amount: Zatoshi,
        memo: Memo?,
        sizeBound: TransactionSizeBound
    ) async throws -> Proposal {
        try throwIfUnprepared()

        try recipient.ensureMemoIsAllowed(memo)

        let proposal = try await transactionEncoder.proposeTransfer(
            accountUUID: accountUUID,
            recipient: recipient.stringEncoded,
            amount: amount,
            memoBytes: memo?.asMemoBytes(),
            sizeBound: sizeBound
        )

        return proposal
    }

    public func proposeSendMax(accountUUID: AccountUUID, recipient: Recipient, memo: Memo?, mode: MaxSpendMode) async throws -> Proposal {
        try await proposeSendMax(accountUUID: accountUUID, recipient: recipient, memo: memo, mode: mode, sizeBound: .consensus)
    }

    public func proposeSendMax(
        accountUUID: AccountUUID,
        recipient: Recipient,
        memo: Memo?,
        mode: MaxSpendMode,
        sizeBound: TransactionSizeBound
    ) async throws -> Proposal {
        try throwIfUnprepared()

        try recipient.ensureMemoIsAllowed(memo)

        let proposal = try await transactionEncoder.proposeSendMax(
            accountUUID: accountUUID,
            recipient: recipient.stringEncoded,
            memoBytes: memo?.asMemoBytes(),
            mode: mode,
            sizeBound: sizeBound
        )

        return proposal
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
        try throwIfUnprepared()

        return try await transactionEncoder.proposeOrchardToIronwoodMigration(accountUUID: accountUUID)
    }

    public func proposeShielding(
        accountUUID: AccountUUID,
        shieldingThreshold: Zatoshi,
        memo: Memo,
        transparentReceiver: TransparentAddress? = nil
    ) async throws -> Proposal? {
        try throwIfUnprepared()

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
        try throwIfUnprepared()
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
        let transactions = try await sdkBroadcaster.createProposedTransactions(
            proposal: proposal,
            spendingKey: spendingKey,
            ovkPolicy: ovkPolicy,
            sizeBound: sizeBound,
            recordingPlans: false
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
        let transactions = try await sdkBroadcaster.createProposedTransactions(
            proposal: proposal,
            spendingKey: spendingKey,
            ovkPolicy: ovkPolicy,
            sizeBound: sizeBound,
            seed: seed,
            recordingPlans: false
        )

        return submitTransactions(transactions)
    }

    func submitTransactions(_ transactions: [CreatedTransaction]) -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        let health = OHTTPHealthFailureOwner()
        var iterator = transactions.makeIterator()
        var submitFailed = false

        return AsyncThrowingStream(unfolding: {
            guard let transaction = iterator.next() else { return nil }

            if submitFailed {
                return .notAttempted(txId: transaction.txId)
            } else {
                let attempt = health.makeAttempt()
                do {
                    try await health.withAttempt(attempt) {
                        try await self.transactionEncoder.submit(transaction: transaction.encodedTransaction)
                    }
                    return TransactionSubmitResult.success(txId: transaction.txId)
                } catch ZcashError.serviceSubmitFailed(let error) {
                    // The server could not be reached. That includes its height not being readable, the first request of a submission.
                    submitFailed = true
                    health.adoptFailure(from: attempt)
                    return TransactionSubmitResult.grpcFailure(txId: transaction.txId, error: error)
                } catch TransactionEncoderError.submitError(let code, let message) {
                    // Trust the network over the submit-side error: if the server confirms
                    // it has this tx, the broadcast already landed (e.g. Zebra's
                    // MempoolError::InMempool / AlreadyQueued, zcashd's "already in chain",
                    // or any future variant). Treat as success and skip the failure screen.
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
        })
    }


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
        await submitPlanStore.markMigrationPCZT(pczt, of: proposal, rustBackend: initializer.rustBackend, lifecycle: lifecycle, logger: logger)
        return pczt
    }

    public func redactPCZTForSigner(pczt: Pczt) async throws -> Pczt {
        try await initializer.rustBackend.redactPCZTForSigner(
            pczt: pczt
        )
    }

    public func PCZTRequiresSaplingProofs(pczt: Pczt) async -> Bool {
        await initializer.rustBackend.PCZTRequiresSaplingProofs(
            pczt: pczt
        )
    }

    public func addProofsToPCZT(pczt: Pczt) async throws -> Pczt {
        // TODO [#1724]: zcash_client_backend: Make Sapling parameters optional for extract_and_store_transaction
        // TODO [#1724]: https://github.com/zcash/librustzcash/issues/1724
//        if await initializer.rustBackend.PCZTRequiresSaplingProofs(pczt: pczt) {
        let container = initializer.container
        try await SaplingParameterDownloader.downloadParamsIfnotPresent(
            spendURL: initializer.spendParamsURL,
            spendSourceURL: initializer.saplingParamsSourceURL.spendParamFileURL,
            outputURL: initializer.outputParamsURL,
            outputSourceURL: initializer.saplingParamsSourceURL.outputParamFileURL,
            logger: logger,
            torClientProvider: {
                let isTorEnabled = await self.sdkFlags.torEnabled
                return isTorEnabled ? container.resolve(TorClient.self) : nil
            }
        )
//        }

        return try await initializer.rustBackend.addProofsToPCZT(
            pczt: pczt
        )
    }

    public func createTransactionFromPCZT(pcztWithProofs: Pczt, pcztWithSigs: Pczt) async throws -> AsyncThrowingStream<TransactionSubmitResult, Error> {
        let transactions = try await sdkBroadcaster.createTransactionFromPCZT(
            pcztWithProofs: pcztWithProofs,
            pcztWithSigs: pcztWithSigs,
            recordingPlans: false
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
        try await LedgerSigner(rustBackend: initializer.rustBackend, logger: logger).sign(
            pczt: pczt,
            accountUUID: accountUUID,
            binding: binding,
            siblingAccounts: siblingAccounts,
            transport: transport,
            progress: progress
        )
    }

    public func fetchTxidsWithMemoContaining(searchTerm: String) async throws -> [Data] {
        try await transactionRepository.fetchTxidsWithMemoContaining(searchTerm: searchTerm)
    }

    public func allReceivedTransactions() async throws -> [ZcashTransaction.Overview] {
        try await enhanceRawTransactionsWithState(
            rawTransactions: try await transactionRepository.findReceived(offset: 0, limit: Int.max)
        )
    }

    public func allTransactions() async throws -> [ZcashTransaction.Overview] {
        try await enhanceRawTransactionsWithState(
            rawTransactions: try await transactionRepository.find(offset: 0, limit: Int.max, kind: .all)
        )
    }

    public func allSentTransactions() async throws -> [ZcashTransaction.Overview] {
        try await enhanceRawTransactionsWithState(
            rawTransactions: try await transactionRepository.findSent(offset: 0, limit: Int.max)
        )
    }

    public func allTransactions(from transaction: ZcashTransaction.Overview, limit: Int) async throws -> [ZcashTransaction.Overview] {
        try await enhanceRawTransactionsWithState(
            rawTransactions: try await transactionRepository.find(from: transaction, limit: limit, kind: .all)
        )
    }

    private func enhanceRawTransactionsWithState(rawTransactions: [ZcashTransaction.Overview]) async throws -> [ZcashTransaction.Overview] {
        var latestKnownBlockHeight = await latestBlocksDataProvider.latestBlockHeight
        if latestKnownBlockHeight == 0 {
            latestKnownBlockHeight = try await initializer.rustBackend.maxScannedHeight() ?? .zero
        }

        return rawTransactions.map { rawTransaction in
            var copyOfRawTransaction = rawTransaction

            copyOfRawTransaction.state = rawTransaction.getState(for: latestKnownBlockHeight)

            return copyOfRawTransaction
        }
    }

    public func paginatedTransactions(of kind: TransactionKind = .all) -> PaginatedTransactionRepository {
        PagedTransactionRepositoryBuilder.build(initializer: initializer, kind: .all)
    }

    public func getMemos(for rawID: Data) async throws -> [Memo] {
        return try await transactionRepository.findMemos(for: rawID)
    }

    public func getMemos(for transaction: ZcashTransaction.Overview) async throws -> [Memo] {
        return try await transactionRepository.findMemos(for: transaction.rawID)
    }

    public func getRecipients(for transaction: ZcashTransaction.Overview) async -> [TransactionRecipient] {
        return (try? await transactionRepository.getRecipients(for: transaction.rawID)) ?? []
    }

    public func getTransactionOutputs(for transaction: ZcashTransaction.Overview) async -> [ZcashTransaction.Output] {
        return (try? await transactionRepository.getTransactionOutputs(for: transaction.rawID)) ?? []
    }

    public func getTransactionOutputs(for transactions: [ZcashTransaction.Overview]) async -> [Data: [ZcashTransaction.Output]] {
        return (try? await transactionRepository.getTransactionOutputs(for: transactions.map(\.rawID))) ?? [:]
    }

    public func latestHeight() async throws -> BlockHeight {
        try await blockProcessor.latestHeight(mode: await sdkFlags.ifTor(.torInGroup("SDKSynchronizer.latestHeight")))
    }

    public func refreshUTXOs(address: TransparentAddress, from height: BlockHeight) async throws -> RefreshedUTXOs {
        try throwIfUnprepared()
        return try await blockProcessor.refreshUTXOs(tAddress: address, startHeight: height)
    }

    public func getAccountsBalances() async throws -> [AccountUUID: AccountBalance] {
        try await initializer.rustBackend.getWalletSummary()?.accountBalances ?? [:]
    }

    public func getLocalAccountBalances() async throws -> [AccountUUID: AccountBalance]? {
        guard latestState.internalSyncStatus.isPrepared else { return nil }
        guard let provider = initializer.rustBackend as? LocalBalanceProviding else { return nil }
        return try await provider.getLocalAccountBalances()
    }

    public func transactionSubmissionStatus(for rawID: Data) async -> TransactionSubmissionStatus? {
        await submitPlanStore.plan(for: rawID)?.submissionStatus
    }

    public var rejectedTransactionIdsStream: AnyPublisher<Set<Data>, Never> {
        submitPlanStore.rejectedTransactionIds
    }

    /// Fetches the latest ZEC-USD exchange rate.
    public func refreshExchangeRateUSD() {
        Task {
            // ignore when Tor is not enabled
            guard await sdkFlags.exchangeRateEnabled else {
                return
            }

            // ignore refresh request when one is already in flight
            if let latestState = await exchangeRateTor?.cachedFiatCurrencyResult?.state, latestState == .fetching {
                return
            }

            // broadcast cached value but update the state
            if let cachedFiatCurrencyResult = await exchangeRateTor?.cachedFiatCurrencyResult {
                var fetchingState = cachedFiatCurrencyResult
                fetchingState.state = .fetching
                await exchangeRateTor?.updateCachedFiatCurrencyResult(fetchingState)

                exchangeRateUSDSubject.send(fetchingState)
            }

            do {
                if exchangeRateTor == nil {
                    logger.info("Bootstrapping Tor client for fetching exchange rates")
                    let torClient = initializer.container.resolve(TorClient.self)
                    exchangeRateTor = try await torClient.isolatedClient()
                }
                // broadcast new value in case of success
                exchangeRateUSDSubject.send(try await exchangeRateTor?.getExchangeRateUSD())
            } catch {
                // broadcast cached value but update the state
                var errorState = await exchangeRateTor?.cachedFiatCurrencyResult
                errorState?.state = .error
                await exchangeRateTor?.updateCachedFiatCurrencyResult(errorState)

                exchangeRateUSDSubject.send(errorState)
            }
        }
    }

    public func getUnifiedAddress(accountUUID: AccountUUID) async throws -> UnifiedAddress {
        try await blockProcessor.getUnifiedAddress(accountUUID: accountUUID)
    }

    public func getSaplingAddress(accountUUID: AccountUUID) async throws -> SaplingAddress {
        try await blockProcessor.getSaplingAddress(accountUUID: accountUUID)
    }

    public func getTransparentAddress(accountUUID: AccountUUID) async throws -> TransparentAddress {
        try await blockProcessor.getTransparentAddress(accountUUID: accountUUID)
    }

    public func getCustomUnifiedAddress(accountUUID: AccountUUID, receivers: Set<ReceiverType>) async throws -> UnifiedAddress {
        try await blockProcessor.getCustomUnifiedAddress(accountUUID: accountUUID, receivers: receivers)
    }

    // MARK: Rescan

    public func rescanFrom(height: BlockHeight) async throws {
        // Ensure sapling activation is the lowest possible
        let saplingActivationHeight = network.saplingActivationHeight

        guard height >= saplingActivationHeight else {
            throw ZcashError.rescanFromHeightBellowSaplingActivation
        }

        let checkpointSource = initializer.container.resolve(CheckpointSource.self)

        let checkpoint = checkpointSource.birthday(for: height)

        try await initializer.rustBackend.truncateToChainState(chainState: checkpoint.treeState())
    }

    // MARK: Rewind

    public func rewind(_ policy: RewindPolicy) -> AnyPublisher<Void, Error> {
        let subject = PassthroughSubject<Void, Error>()
        Task(priority: .high) {
            if !latestState.internalSyncStatus.isPrepared {
                subject.send(completion: .failure(ZcashError.synchronizerNotPrepared))
                return
            }

            let height: BlockHeight?

            switch policy {
            case .quick:
                height = nil

            case .birthday:
                let birthday = await self.blockProcessor.config.walletBirthday
                height = birthday

            case .height(let rewindHeight):
                height = rewindHeight

            case .transaction(let transaction):
                guard let txHeight = transaction.anchor(network: self.network) else {
                    throw ZcashError.synchronizerRewindUnknownArchorHeight
                }
                height = txHeight
            }

            let context = AfterSyncHooksManager.RewindContext(
                height: height,
                completion: { result in
                    switch result {
                    case .success:
                        subject.send(completion: .finished)

                    case let .failure(error):
                        subject.send(completion: .failure(error))
                    }
                }
            )

            do {
                try await blockProcessor.rewind(context: context)
            } catch {
                subject.send(completion: .failure(error))
            }
        }
        return subject.eraseToAnyPublisher()
    }

    // MARK: Wipe

    public func wipe() -> AnyPublisher<Void, Error> {
        let subject = PassthroughSubject<Void, Error>()
        Task(priority: .high) {
            if let error = checkIfCanContinueInitialisation() {
                subject.send(completion: .failure(error))
                return
            }

            let healthTransition = OSAllocatedUnfairLock<UUID?>(initialState: nil)
            let context = AfterSyncHooksManager.WipeContext(
                prewipe: { [weak self] in
                    guard let self else { return }
                    let transition = self.healthOwner.beginTransition(walletReset: true)
                    healthTransition.withLock { $0 = transition }
                    self.transactionEncoder.closeDBConnection()
                    self.transactionRepository.closeDBConnection()
                },
                completion: { [weak self] possibleError in
                    if possibleError == nil {
                        await self?.submitPlanStore.wipe()
                    }
                    await self?.updateStatus(.unprepared)
                    if let self, let transition = healthTransition.withLock({ $0 }) {
                        self.healthOwner.settle(transition: transition, endpoint: self.initializer.endpoint)
                    }
                    if let error = possibleError {
                        subject.send(completion: .failure(error))
                    } else {
                        subject.send(completion: .finished)
                    }
                }
            )

            do {
                try await blockProcessor.wipe(context: context)
            } catch {
                if let transition = healthTransition.withLock({ $0 }) {
                    healthOwner.settle(transition: transition, endpoint: initializer.endpoint)
                }
                subject.send(completion: .failure(error))
            }
        }

        return subject.eraseToAnyPublisher()
    }

    public func isSeedRelevantToAnyDerivedAccount(seed: [UInt8]) async throws -> Bool {
        try await initializer.rustBackend.isSeedRelevantToAnyDerivedAccount(seed: seed)
    }

    /// The service for any endpoint: OHTTP gateways get the RFC 9458 transport, everything else the
    /// grpc-swift / Tor service — the same choice `Dependencies.setupForNewInstance` makes for the main
    /// service. `evaluateBestOf`/`evaluateServerSwitch` and `switchTo` used to build a plain
    /// `LightWalletGRPCServiceOverTor` here, which speaks plain gRPC to a gateway that refuses it
    /// (426), so a healthy gateway failed validation and could never be a switch target.
    static func makeService(
        endpoint: LightWalletEndpoint,
        tor: TorClient,
        singleCallTimeout: Int64? = nil,
        sdkFlags: SDKFlags? = nil,
        networkType: NetworkType
    ) -> LightWalletGRPCServiceOverTor {
        if OHTTPEndpoints.isGateway(endpoint.host) {
            let service: LightWalletOHTTPService
            if let sdkFlags {
                if let singleCallTimeout {
                    service = LightWalletOHTTPService(endpoint: endpoint, singleCallTimeout: singleCallTimeout, streamingCallTimeout: 100_000, tor: tor, sdkFlags: sdkFlags)
                } else {
                    service = LightWalletOHTTPService(endpoint: endpoint, singleCallTimeout: 30_000, streamingCallTimeout: 100_000, tor: tor, sdkFlags: sdkFlags)
                }
            } else {
                if let singleCallTimeout {
                    service = LightWalletOHTTPService(endpoint: endpoint, tor: tor, singleCallTimeout: singleCallTimeout)
                } else {
                    service = LightWalletOHTTPService(endpoint: endpoint, tor: tor)
                }
            }
            service.walletNetwork = networkType
            return service
        }
        let service = singleCallTimeout.map {
            LightWalletGRPCServiceOverTor(endpoint: endpoint, tor: tor, singleCallTimeout: $0)
        } ?? LightWalletGRPCServiceOverTor(endpoint: endpoint, tor: tor)
        service.sdkFlags = sdkFlags
        return service
    }

    /// Takes the list of endpoints and runs it through a series of checks to evaluate its performance.
    /// - Parameters:
    ///    - endpoints: Array of endpoints to evaluate.
    ///    - latencyThresholdMillis: The mean latency of `getInfo` and `getTheLatestHeight` calls must be below this threshold. The default is 300 ms.
    ///    - fetchThresholdSeconds: The time to download `nBlocksToFetch` blocks from the stream must be below this threshold. The default is 60 seconds.
    ///    - nBlocksToFetch: The number of blocks expected to be downloaded from the stream, with the time compared to `fetchThresholdSeconds`. The default is 100.
    ///    - kServers: The expected number of endpoints in the output. The default is 3.
    ///    - network: Mainnet or testnet. The default is mainnet.
    public func evaluateBestOf(
        endpoints: [LightWalletEndpoint],
        fetchThresholdSeconds: Double = 60.0,
        nBlocksToFetch: UInt64 = 100,
        kServers: Int = 3,
        network: NetworkType = .mainnet
    ) async -> [LightWalletEndpoint] {
        await evaluateEndpoints(
            endpoints: endpoints,
            fetchThresholdSeconds: fetchThresholdSeconds,
            nBlocksToFetch: nBlocksToFetch,
            kServers: kServers,
            network: network
        ).map { $0.endpoint }
    }

    /// The block-fetch phase of a switch evaluation is bounded to this many fastest-latency
    /// candidates (plus the current server, which is always retained) — mirroring
    /// `evaluateBestOf`'s default `kServers` instead of fetching from the entire list.
    private static let serverSwitchTopK = 3

    public func evaluateServerSwitch(
        current: LightWalletEndpoint,
        candidates: [LightWalletEndpoint],
        fetchThresholdSeconds: Double,
        nBlocksToFetch: UInt64,
        network: NetworkType
    ) async -> LightWalletEndpoint? {
        // The driver always measures the current server (appending it when the caller's list
        // omits it) and re-probes it once before treating a missing score as unhealthy, so a
        // single transient failure cannot force an ungated switch.
        await ServerSwitchDecision.evaluate(
            current: current,
            candidates: candidates,
            thresholds: .blockFetch,
            logger: logger
        ) { endpoints in
            await self.evaluateEndpoints(
                endpoints: endpoints,
                fetchThresholdSeconds: fetchThresholdSeconds,
                nBlocksToFetch: nBlocksToFetch,
                kServers: Self.serverSwitchTopK,
                network: network,
                mustInclude: current
            )
        }
    }

    // swiftlint:disable:next cyclomatic_complexity
    private func evaluateEndpoints(
        endpoints: [LightWalletEndpoint],
        fetchThresholdSeconds: Double,
        nBlocksToFetch: UInt64,
        kServers: Int,
        network: NetworkType,
        mustInclude: LightWalletEndpoint? = nil
    ) async -> [ServerSwitchDecision.MeasuredEndpoint] {
        struct Service {
            let originalEndpoint: LightWalletEndpoint
            let service: LightWalletGRPCService
            let url: String
        }

        struct CheckResult {
            let id: String
            let info: LightWalletdInfo?
            let getInfoTime: TimeInterval
            let latestBlockHeight: BlockHeight?
            let latestBlockHeightTime: TimeInterval
            let mean: TimeInterval
            let service: Service
            var blockTime: TimeInterval
        }

        let torClient = initializer.container.resolve(TorClient.self)
        let sdkFlags = initializer.container.resolve(SDKFlags.self)

        // Initialize services for the endpoints
        let services = endpoints.map {
            Service(
                originalEndpoint: $0,
                service: Self.makeService(endpoint: $0, tor: torClient, sdkFlags: sdkFlags, networkType: network),
                // The scheme-qualified form so endpoints differing only in the TLS flag —
                // distinct servers under `isSameServer` — cannot collide on one key.
                url: $0.urlString
            )
        }

        // Parallel part
        var checkResults: [String: CheckResult] = [:]
        let sdkFlagsRef = sdkFlags

        await withTaskGroup(of: CheckResult.self) { group in
            for service in services {
                group.addTask {
                    let startTime = DispatchTime.now()

                    // called when performance of servers is evaluated
                    let mode = await sdkFlagsRef.ifTor(ServiceMode.torInGroup("SDKSynchronizer.evaluateBestOf(\(service.originalEndpoint))"))

                    let info = try? await service.service.getInfo(mode: mode)
                    let markTime = DispatchTime.now()
                    // called when performance of servers is evaluated
                    let latestBlockHeight = try? await service.service.latestBlockHeight(mode: mode)
                    let endTime = DispatchTime.now()

                    let getInfoTime = markTime.secondsSince(startTime)
                    let latestBlockHeightTime = endTime.secondsSince(markTime)
                    let mean = (getInfoTime + latestBlockHeightTime) / 2

                    return CheckResult(
                        id: service.url,
                        info: info,
                        getInfoTime: getInfoTime,
                        latestBlockHeight: latestBlockHeight,
                        latestBlockHeightTime: latestBlockHeightTime,
                        mean: mean,
                        service: service,
                        blockTime: 0
                    )
                }
            }

            var tmpResults: [String: CheckResult] = [:]

            // A custom-parameter network may reach servers that identify with a different base chain
            // (e.g. chainName "main" for a modified-mainnet backend) and report a nonstandard consensus
            // branch id, so the chain-name and branch-id checks are skipped for it — mirroring
            // ValidateServerAction. Without the skip every candidate would be ruled out and this API
            // would always return an empty list for custom networks.
            let isCustomNetwork = initializer.network.customActivationHeights != nil
            let spacing = TargetBlockSpacing(network: initializer.network)

            for await result in group {
                // rule out results where calls failed
                guard let info = result.info, result.latestBlockHeight != nil else {
                    continue
                }

                // Rule out servers that report a tip the SDK can't use. This comes before anything converts or adds to the
                // height, and it applies to custom networks too, which skip the branch id check below.
                guard let tipHeight = BlockHeight(serverHeight: info.blockHeight) else {
                    continue
                }

                if !isCustomNetwork {
                    // rule out if mismatch of networks
                    guard (info.chainName == "main" && network == .mainnet)
                        || (info.chainName == "test" && network == .testnet)
                        || (info.chainName == "regtest" && network == .regtest) else {
                        continue
                    }

                    // rule out mismatch of consensus branch IDs
                    guard let localBranchID = await blockProcessor.consensusBranchIdFor(Int32(tipHeight)) else {
                        continue
                    }

                    guard let remoteBranchID = ConsensusBranchID.fromString(info.consensusBranchID) else {
                        continue
                    }

                    guard remoteBranchID == localBranchID else {
                        continue
                    }
                }

                // Rule out servers that are syncing, stuck, or probably on the wrong fork. This can only be a
                // very loose check, because `info.estimatedHeight` may be quite inaccurate; see `ServerSyncCheck`.
                guard ServerSyncCheck.isSynced(blockHeight: info.blockHeight, estimatedHeight: info.estimatedHeight, spacing: spacing) else {
                    continue
                }

                tmpResults[result.id] = result
            }

            // sort the server responses by mean
            let sortedCheckResults = tmpResults.sorted {
                $0.value.mean < $1.value.mean
            }

            // retain k servers
            let sortedKOnly = sortedCheckResults.prefix(kServers)

            sortedKOnly.forEach {
                checkResults[$0.key] = $0.value
            }

            // The switch decision needs the current server's own measurement, so it is
            // retained past the top-k cut whenever it passed the health checks — losing a
            // top-k spot by a few milliseconds must never read as "unhealthy".
            if let mustInclude {
                let retained = tmpResults.first {
                    $0.value.service.originalEndpoint.isSameServer(as: mustInclude)
                }
                if let retained, checkResults[retained.key] == nil {
                    checkResults[retained.key] = retained.value
                }
            }
        }

        // Sequential part
        var blockResults: [String: CheckResult] = [:]

        for serviceDict in checkResults {
            // A cancelled benchmark must stop opening connections; the partial results are
            // safe because the caller treats an incomplete ranking as "stay".
            if Task.isCancelled {
                break
            }

            guard let info = serviceDict.value.info else {
                continue
            }

            let service = serviceDict.value.service

            // The early guard on the tip already ruled out a height the SDK can't use; the two bindings are defence in depth.
            guard
                info.blockHeight >= nBlocksToFetch,
                let startHeight = BlockHeight(serverHeight: info.blockHeight - nBlocksToFetch),
                let endHeight = BlockHeight(serverHeight: info.blockHeight)
            else {
                continue
            }

            do {
                // Fetched the same way as in `BlockDownloader`.
                let stream = try service.service.blockStream(
                    startHeight: startHeight,
                    endHeight: endHeight,
                    mode: .direct
                )

                let startTime = DispatchTime.now()
                var endTime = startTime
                var blocksReceived: UInt64 = 0
                for try await _ in stream {
                    blocksReceived += 1
                    endTime = DispatchTime.now()
                    if endTime.secondsSince(startTime) >= fetchThresholdSeconds {
                        break
                    }
                }

                let blockTime = endTime.secondsSince(startTime)
                let isCurrentServer = mustInclude.map {
                    serviceDict.value.service.originalEndpoint.isSameServer(as: $0)
                } ?? false

                // Rule out servers that cannot deliver `nBlocksToFetch` blocks under
                // `fetchThresholdSeconds` — including streams that end early or empty, whose
                // near-zero elapsed time would otherwise win the ranking outright. The
                // current server keeps a censored score past the threshold so the switch
                // decision stays gated instead of reading a near-miss as "unhealthy".
                if let score = ServerSwitchDecision.blockFetchScore(
                    elapsed: blockTime,
                    blocksReceived: blocksReceived,
                    requiredBlocks: nBlocksToFetch,
                    threshold: fetchThresholdSeconds,
                    retainOverThreshold: isCurrentServer
                ) {
                    var value = serviceDict.value
                    value.blockTime = score

                    blockResults[serviceDict.key] = value
                }
            } catch {
                continue
            }
        }

        // The benchmark owns these connections; close them deterministically instead of
        // leaving teardown to deinit after the result arrays release. `stop()` is a no-op
        // for services that never opened a channel.
        for service in services {
            await service.service.closeConnections()
        }

        // return what's left
        let sortedServers = blockResults.sorted {
            $0.value.blockTime < $1.value.blockTime
        }

        let finalResult = sortedServers.map {
            ServerSwitchDecision.MeasuredEndpoint(
                endpoint: $0.value.service.originalEndpoint,
                score: $0.value.blockTime
            )
        }

        return finalResult
    }

    public func estimateBirthdayHeight(for date: Date) -> BlockHeight {
        initializer.container.resolve(CheckpointSource.self).estimateBirthdayHeight(for: date)
    }

    public func estimateTimestamp(for height: BlockHeight) -> TimeInterval? {
        initializer.container.resolve(CheckpointSource.self).estimateTimestamp(for: height)
    }

    public func tor(enabled: Bool) async throws {
        let isExchangeRateEnabled = await sdkFlags.exchangeRateEnabled

        // turn Tor on
        if enabled {
            try await enableAndStartupTorClient()
        }

        // turn Tor off
        if !enabled && !isExchangeRateEnabled {
            try await disableAndCleanupTorClients()
        }

        await sdkFlags.torFlagUpdate(enabled)
    }

    public func exchangeRateOverTor(enabled: Bool) async throws {
        let isTorEnabled = await sdkFlags.torEnabled

        // turn Tor on
        if enabled {
            try await enableAndStartupTorClient()
        }

        // turn Tor off
        if !enabled && !isTorEnabled {
            try await disableAndCleanupTorClients()
        }

        await sdkFlags.exchangeRateFlagUpdate(enabled)
    }

    private func enableAndStartupTorClient() async throws {
        let torClient = initializer.container.resolve(TorClient.self)
        try await torClient.prepare()
    }

    private func disableAndCleanupTorClients() async throws {
        await sdkFlags.torClientInitializationSuccessfullyDoneFlagUpdate(nil)

        // case when previous was enabled and newly is required to be stopped
        let torClient = initializer.container.resolve(TorClient.self)
        // close of the initial TorClient, it's used for creation of isolated clients
        try await torClient.close()
        // deinit of isolated TorClient used for fetching exchange rates
        exchangeRateTor = nil
        // deinit of isolated TorClient used for http requests
        httpTor = nil
        // close all connections
        let lwdService = initializer.container.resolve(LightWalletService.self)
        await lwdService.closeConnections()
    }

    public func isTorSuccessfullyInitialized() async -> Bool? {
        await sdkFlags.torClientInitializationSuccessfullyDone
    }

    // swiftlint:disable function_parameter_count
    /// Opens a voting round session on `route`.
    ///
    /// A direct session to the predefined servers with OHTTP on for the wallet's network keeps only the servers
    /// the gateway carries: a passthrough host is admitted by the gateway's host list. That list is refreshed
    /// first, fetched only through OHTTP on the route the wallet's HTTP requests take (over Tor in Tor mode);
    /// when the refresh fails, the list held is used. Nothing is reached directly for it.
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
            let network = initializer.network.networkType
            if OHTTPThirdPartyHosts.refreshesBeforeSessionOpen(route: route, isCustomServer: isCustomServer, network: network),
               let gateway = OHTTPEndpoints.gatewayHost(for: network),
               let proxy = try? OHTTPEndpoints.proxyRoute(for: gateway, network: network) {
                // Tor mode puts the refresh on Tor, as it does every relay leg of the HTTP requests.
                let torMode = await sdkFlags.torEnabled
                let transport = externalOHTTPTransport(route: proxy, viaTor: torMode)
                await OHTTPThirdPartyHosts.refresh(
                    network: network,
                    exchange: OHTTPThirdPartyHosts.exchange(through: transport, timeoutMS: OHTTPThirdPartyHosts.sessionRefreshTimeoutMS)
                )
            }
            return try backend.makeSession(
                inputs: inputs,
                binding: binding,
                torRuntime: nil,
                isCustomServer: isCustomServer,
                epoch: epoch
            )
        case .tor:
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
    public func httpRequestOverTor(for request: URLRequest, retryLimit: UInt8 = 3) async throws -> (data: Data, response: HTTPURLResponse) {
        try await httpRequestOverTor(for: request, maxBytes: OHTTPTransport.maxRelayResponseBytes, retryLimit: retryLimit)
    }

    public func httpRequestOverTor(for request: URLRequest, maxBytes: Int, retryLimit: UInt8 = 3) async throws -> (data: Data, response: HTTPURLResponse) {
        try await httpTorClient().isolatedClient().httpRequest(for: request, maxBytes: maxBytes, retryLimit: retryLimit)
    }

    /// The Tor client the HTTP requests over Tor isolate theirs from, bootstrapped on first use. Throws
    /// unless Tor or the exchange-rate Tor client is enabled.
    private func httpTorClient() async throws -> TorClient {
        let torEnabled = await sdkFlags.torEnabled
        let exchangeRateEnabled = await sdkFlags.exchangeRateEnabled

        guard torEnabled || exchangeRateEnabled else {
            throw ZcashError.torNotEnabled
        }

        if httpTor == nil {
            logger.info("Bootstrapping Tor client for making http requests")
            let service = initializer.container.resolve(LightWalletService.self)
            let concreteService = (service as? RebindingLightWalletService)?.currentService ?? service
            if let torService = concreteService as? LightWalletGRPCServiceOverTor {
                httpTor = try await torService.tor.isolatedClient()
            }
        }

        guard let httpTor else {
            throw ZcashError.torClientUnavailable
        }
        return httpTor
    }

    public func httpGetOverTor(
        for request: URLRequest,
        retryLimit: UInt8,
        timeoutMilliseconds: UInt64
    ) async throws -> (data: Data, response: HTTPURLResponse) {
        let deadline = try TorHTTPRequestExecutor.deadline(
            timeoutMilliseconds: timeoutMilliseconds,
            now: DispatchTime.now().uptimeNanoseconds
        )
        let context = TorHTTPRequestContext(deadlineUptime: deadline)
        return try await context.run { context in
            try await self.httpGetOverTor(for: request, retryLimit: retryLimit, context: context)
        }
    }

    private func httpGetOverTor(
        for request: URLRequest,
        retryLimit: UInt8,
        context: TorHTTPRequestContext
    ) async throws -> (data: Data, response: HTTPURLResponse) {
        try context.checkCancellation()
        let torEnabled = await sdkFlags.torEnabled
        let exchangeRateEnabled = await sdkFlags.exchangeRateEnabled

        guard torEnabled || exchangeRateEnabled else {
            throw ZcashError.torNotEnabled
        }

        let torClient = initializer.container.resolve(TorClient.self)
        return try await torClient.httpGet(for: request, retryLimit: retryLimit, context: context)
    }

    /// Makes an HTTP request through the OHTTP relay→gateway, hiding the client IP from the
    /// destination service. The request URL must use a hostname the gateway serves: a host registered in
    /// `OHTTPEndpoints` (e.g. `cmc.zodl.com`, `near.zodl.com`), or a passthrough host. Use
    /// `OHTTPEndpoints.proxyURL(for:)` to convert a real API URL to its OHTTP proxy counterpart before
    /// calling this method.
    ///
    /// A passthrough host is admitted by the gateway's host list before anything is sent for it. The list is
    /// fetched only through OHTTP, on this request's own route (over Tor when the request rides Tor), and a
    /// host it does not carry is refused with `ZcashError.ohttpUnsupportedHost`: nothing is reached directly.
    ///
    /// Tor/OHTTP matrix:
    ///   - Tor OFF: call this method → OHTTP → gateway → destination (IP hidden from destination)
    ///   - Tor ON:  call this method with `viaTor: true` → Tor → relay → gateway → destination
    ///              (the relay POST rides a Tor circuit; the gateway injects secrets for mapped hosts)
    ///
    /// Gateway-injected secrets: external APIs that need a secret (CMC, NEAR) must NOT receive the
    /// app's secret when Tor is ON. With `viaTor: true`, the gateway injects the secret on behalf
    /// of the client after decrypting the OHTTP-encapsulated request.
    public func httpRequestOverOHTTP(for request: URLRequest, viaTor: Bool) async throws -> (data: Data, response: HTTPURLResponse) {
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
        let torMode = await sdkFlags.torEnabled
        let transport = externalOHTTPTransport(route: route, viaTor: viaTor || torMode)

        // The inner request: the caller's fields without the connection's own, the alias credentials the
        // gateway injects stripped, the body read out of its stream when it has one.
        let bhttpRequest = try OHTTPExternalHTTP.innerRequest(for: request)
        // The list is refreshed over this transport, so on the request's own route.
        try await OHTTPThirdPartyHosts.admit(
            url: url,
            host: host,
            network: network,
            exchange: OHTTPThirdPartyHosts.exchange(through: transport, timeoutMS: OHTTPThirdPartyHosts.admissionRefreshTimeoutMS)
        )
        let bhttpResponse = try await transport.roundTrip(request: bhttpRequest, timeoutMS: 30_000)
        OHTTPThirdPartyHosts.noteAnswer(status: bhttpResponse.status, body: bhttpResponse.body, host: host, network: network)

        guard let httpResponse = HTTPURLResponse(
            url: url,
            statusCode: bhttpResponse.status,
            httpVersion: "HTTP/1.1",
            headerFields: Dictionary(bhttpResponse.headers.map { $0 }, uniquingKeysWith: { _, last in last })
        ) else {
            throw ZcashError.ohttpResponseError
        }
        return (bhttpResponse.body, httpResponse)
    }

    /// The transport of an HTTP request to a host the gateway serves, on `route`. With `viaTor` the relay POST
    /// and the key-configuration GET ride Tor circuits; otherwise they go to the relay on clearnet.
    private func externalOHTTPTransport(route: (gatewayHost: String, relayURL: String), viaTor: Bool) -> OHTTPTransport {
        // Pluggable sender: when viaTor is true, the relay POST (and key-config GET) ride Tor circuits.
        let httpSender: OHTTPTransport.HTTPSender
        if viaTor {
            httpSender = { [weak self] request, maxBytes in
                guard let self else { throw ZcashError.ohttpTransportError }
                // C-08: a sealed request is never resent (the gateway answers a repeated nonce with 409); it is
                // tried again, on a new circuit, only when it failed before any of it was sent.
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
        // Tor mode puts every relay leg on Tor, whatever the caller asked for.
        let torMode = await sdkFlags.torEnabled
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

    public func debugDatabase(sql: String) -> String {
        transactionRepository.debugDatabase(sql: sql)
    }

    public func getTreeState(height: UInt64) async throws -> Data {
        let treeState = try await initializer.lightWalletService.getTreeState(
            BlockID(height: height),
            mode: await sdkFlags.ifTor(.uniqueTor)
        )
        return try treeState.serializedData()
    }

    public func getSingleUseTransparentAddress(accountUUID: AccountUUID) async throws -> SingleUseTransparentAddress {
        try await initializer.rustBackend.getSingleUseTransparentAddress(accountUUID: accountUUID)
    }

    public func checkSingleUseTransparentAddresses(accountUUID: AccountUUID) async throws -> TransparentAddressCheckResult {
        let dbData = initializer.dataDbURL.osStr()

        return try await initializer.lightWalletService.checkSingleUseTransparentAddresses(
            dbData: dbData,
            networkType: network.networkType,
            accountUUID: accountUUID,
            mode: await sdkFlags.ifTor(.uniqueTor)
        )
    }

    public func updateTransparentAddressTransactions(address: String) async throws -> TransparentAddressCheckResult {
        let dbData = initializer.dataDbURL.osStr()

        return try await initializer.lightWalletService.updateTransparentAddressTransactions(
            address: address,
            start: 0,
            end: -1,
            dbData: dbData,
            networkType: network.networkType,
            mode: await sdkFlags.ifTor(.uniqueTor)
        )
    }

    public func fetchUTXOsBy(address: String, accountUUID: AccountUUID) async throws -> TransparentAddressCheckResult {
        let dbData = initializer.dataDbURL.osStr()

        return try await initializer.lightWalletService.fetchUTXOsByAddress(
            address: address,
            dbData: dbData,
            networkType: network.networkType,
            accountUUID: accountUUID,
            mode: await sdkFlags.ifTor(.uniqueTor)
        )
    }

    public func enhanceTransactionBy(txId: TxId) async throws -> Void {
        let txIdData = txId.id.data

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

    public func deleteAccount(_ accountUUID: AccountUUID) async throws {
        try await initializer.rustBackend.deleteAccount(accountUUID)
    }

    public func renameAccount(_ accountUUID: AccountUUID, name: String) async throws {
        try await initializer.rustBackend.setAccountName(accountUUID, name: name)
    }

    // MARK: Immediate incoming transactions
    //
    // Both go straight to the wallet database: they are meant to be called about a transaction
    // another wallet on this device just broadcast (a gift card claim), typically while this
    // synchronizer is stopped so that the two wallets do not compete for the database executor.
    // They need neither a sync session nor the `.synced` state.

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

    // MARK: Migration (Orchard -> Ironwood)
    //
    // Thin forwards to `migrationHost.migration(for:)`'s per-account `OrchardMigration` actor (or,
    // for the three wallet-scope gate members, to the host itself). The two members that can
    // broadcast (`submitNoteSplit`, `performMigrationBroadcast`) are guarded here by
    // `throwIfSyncingForMigrationBroadcast()` — an advisory point-in-time check, not a hard
    // mutual-exclusion lock: sync and migration broadcasts must never share a session, and hosts
    // still sequence sessions themselves. `proveMigrationTransactions` is deliberately NOT guarded:
    // proving is what a SYNC session is for. Neither is `takeMigrationPreparation`, which only
    // RETRIEVES — a proved preparation's submission is the app's own ordinary path, not a delivery
    // session of the engine's. `recordMigrationPreparationBroadcast` is likewise
    // unguarded: it RECORDS an outcome the app already produced — refusing the record because a
    // sync is open would only delay the engine's knowledge of a broadcast that already happened.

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

    public func nextMigrationWake(accountUUID: AccountUUID) async -> MigrationNextWork? {
        await migrationHost.migration(for: accountUUID).nextMigrationWake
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
        try await throwIfSyncingForMigrationBroadcast()
        return try await migrationHost.migration(for: accountUUID).submitNoteSplit(proposal: proposal, usk: usk, options: options)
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
        try await throwIfSyncingForMigrationBroadcast()
        return try await migrationHost.migration(for: accountUUID).performBroadcast(instruction, options: options)
    }

    public func isMigrationSyncBlocked() async -> Bool {
        await migrationHost.isSyncBlocked()
    }

    public var migrationSyncBlockedStream: AnyPublisher<Bool, Never> {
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

    // MARK: Migration Keystone batch-signing (external signer ceremony)
    //
    // DB-free, account-free: unlike the migration group above, these forward straight to
    // `initializer.rustBackend` (no `migrationHost.migration(for:)` per-account actor), the same
    // way the ordinary PCZT operations do (`createPCZTFromProposal`, `redactPCZTForSigner`, ...).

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

    public func resetKeystoneSignBatchDecoder() async {
        await initializer.rustBackend.migrationKeystoneResetSignBatchDecoder()
    }

    public func decodeKeystoneSignBatchPart(_ part: String, expectedRequestId: Data) async throws -> KeystoneBatchDecodeResult {
        try await initializer.rustBackend.migrationKeystoneDecodeSignBatchPart(part, expectedRequestId: expectedRequestId)
    }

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
    /// broadcasts must never share a session. Reads `status` -- the same source `start(retry:)`
    /// switches on -- so the guard triggers on the syncing case only; stopped/synced/disconnected/
    /// error/unprepared all proceed.
    private func throwIfSyncingForMigrationBroadcast() async throws {
        if case .syncing = await status {
            throw ZcashError.migrationBroadcastDuringSync
        }
    }

    // MARK: Server switch

    public func switchTo(endpoint: LightWalletEndpoint) async throws {
        try OHTTPEndpoints.checkGatewayNetwork(host: endpoint.host, network: initializer.network.networkType)

        // Stop synchronization
        let status = await self.status
        if status != .stopped && status != .disconnected {
            await blockProcessor.stopAndWait()
        }

        let torClient = initializer.container.resolve(TorClient.self)
        let sdkFlags = initializer.container.resolve(SDKFlags.self)

        // Validation of the server is first because any custom endpoint can be passed here
        // Extra instance of the service is created with lower timeout for a single call
        // S6: capture network value to avoid retain cycle
        let networkType = initializer.network.networkType
        initializer.container.register(type: LightWalletService.self, isSingleton: true) { _ in
            Self.makeService(endpoint: endpoint, tor: torClient, singleCallTimeout: 5000, sdkFlags: sdkFlags, networkType: networkType)
        }

        let validateSever = ValidateServerAction(
            container: initializer.container,
            configProvider: CompactBlockProcessor.ConfigProvider(config: await blockProcessor.config)
        )

        do {
            _ = try await validateSever.run(with: ActionContextImpl(state: .idle)) { _ in }
        } catch {
            // Validation is provisional; keep future dependency resolutions on the active service.
            let previousService = initializer.lightWalletService
            initializer.container.register(type: LightWalletService.self, isSingleton: true) { _ in previousService }
            throw ZcashError.synchronizerServerSwitch
        }

        // The `ValidateServerAction` confirmed the server is ok and we can continue
        // final instance of the service will be instantiated and propagated to the all parties

        // SWITCH TO NEW ENDPOINT
        let healthTransition = healthOwner.beginTransition()
        defer { healthOwner.settle(transition: healthTransition, endpoint: initializer.endpoint) }

        initializer.container.register(type: LightWalletEndpoint.self, isSingleton: true) { _ in endpoint }

        // LightWalletService dependency update
        // S6: use captured networkType (already declared above)
        initializer.container.register(type: LightWalletService.self, isSingleton: true) { _ in
            Self.makeService(endpoint: endpoint, tor: torClient, sdkFlags: sdkFlags, networkType: networkType)
        }

        // DEPENDENCIES

        // BlockDownloaderService dependency update
        initializer.container.register(type: BlockDownloaderService.self, isSingleton: true) { di in
            let service = di.resolve(LightWalletService.self)
            let storage = di.resolve(CompactBlockRepository.self)

            return BlockDownloaderServiceImpl(service: service, storage: storage)
        }

        // LatestBlocksDataProvider dependency update
        initializer.container.register(type: LatestBlocksDataProvider.self, isSingleton: true) { di in
            let service = di.resolve(LightWalletService.self)
            let rustBackend = di.resolve(ZcashRustBackendWelding.self)
            let sdkFlags = di.resolve(SDKFlags.self)

            return LatestBlocksDataProviderImpl(service: service, rustBackend: rustBackend, sdkFlags: sdkFlags)
        }

        // TransactionEncoder dependency update
        let config = await blockProcessor.config
        let fsBlockDbRoot = initializer.fsBlockDbRoot

        initializer.container.register(type: TransactionEncoder.self, isSingleton: true) { di in
            let service = di.resolve(LightWalletService.self)
            let logger = di.resolve(Logger.self)
            let transactionRepository = di.resolve(TransactionRepository.self)
            let rustBackend = di.resolve(ZcashRustBackendWelding.self)
            let sdkFlags = di.resolve(SDKFlags.self)

            return WalletTransactionEncoder(
                rustBackend: rustBackend,
                dataDb: config.dataDb,
                fsBlockDbRoot: fsBlockDbRoot,
                service: service,
                repository: transactionRepository,
                outputParams: config.outputParamsURL,
                spendParams: config.spendParamsURL,
                networkType: config.network.networkType,
                logger: logger,
                sdkFlags: sdkFlags
            )
        }

        // CompactBlockProcessor dependency update
        Dependencies.setupCompactBlockProcessor(
            in: initializer.container,
            config: await blockProcessor.config
        )

        // INITIALIZER
        initializer.lightWalletService = initializer.container.resolve(LightWalletService.self)
        initializer.blockDownloaderService = initializer.container.resolve(BlockDownloaderService.self)
        initializer.endpoint = endpoint
        healthOwner.recordPublishedEndpoint(endpoint)

        // SELF
        self.latestBlocksDataProvider = initializer.container.resolve(LatestBlocksDataProvider.self)
        self.transactionEncoder = initializer.container.resolve(TransactionEncoder.self)

        // COMPACT BLOCK PROCESSOR
        await blockProcessor.updateService(initializer.container)

        // Start synchronization
        if status != .unprepared {
            try await start(retry: true)
        }
    }

    /// [MOB-1850] The bounded rebuild: switch to `endpoint` first when it names a different server
    /// (reusing `switchTo`'s own reopen + restart), then start unconditionally. `switchTo` never
    /// gates on `endpoint` — it always tears down and rebuilds the dependency graph regardless of
    /// whether the server actually changed — so this only calls it for an actual change, to avoid
    /// that needless rebuild; `start(retry:)` alone then covers the case `switchTo` does not: the
    /// synchronizer was not running before the call. `start(retry:)` is idempotent against an
    /// already-syncing processor (see its `.syncing` case), so calling it after a `switchTo` that
    /// already restarted one is harmless.
    public func restartSync(at endpoint: LightWalletEndpoint) async throws {
        if !endpoint.isSameServer(as: initializer.endpoint) {
            try await switchTo(endpoint: endpoint)
        }
        try await start(retry: true)
    }

    // MARK: notify state

    private func snapshotState(status: InternalSyncStatus) async -> SynchronizerState {
        let provider = initializer.rustBackend as? LocalBalanceProviding
        let summaries = try? await provider?.getWalletSummaryWithLocalBalances()
        let fallbackSummary: WalletSummary?
        if summaries == nil {
            fallbackSummary = try? await initializer.rustBackend.getWalletSummary()
        } else {
            fallbackSummary = nil
        }
        let visibleBalances = summaries?.summary?.accountBalances
            ?? fallbackSummary?.accountBalances
            ?? latestState.accountsBalances
        let localBalances = summaries?.localBalances ?? latestState.localAccountsBalances
        return await SynchronizerState(
            syncSessionID: syncSession.value,
            accountsBalances: visibleBalances,
            localAccountsBalances: localBalances,
            internalSyncStatus: status,
            latestBlockHeight: latestBlocksDataProvider.latestBlockHeight,
            fullyScannedHeight: latestBlocksDataProvider.fullyScannedHeight
        )
    }

    private func notify(oldStatus: InternalSyncStatus, newStatus: InternalSyncStatus, updateExternalStatus: Bool = true) async {
        guard oldStatus != newStatus else { return }

        let newState: SynchronizerState

        // When the wipe happens status is switched to `unprepared`. And we expect that everything is deleted. All the databases including data DB.
        // When new snapshot is created balance is checked. And when balance is checked and data DB doesn't exist then rust initialise new database.
        // So it's necessary to not create new snapshot after status is switched to `unprepared` otherwise data DB exists after wipe
        if newStatus == .unprepared {
            var nextState = SynchronizerState.zero

            let nextSessionID = await self.syncSession.update(.nullID)

            nextState.syncSessionID = nextSessionID
            newState = nextState
        } else {
            if SessionTicker.live.isNewSyncSession(oldStatus, newStatus) {
                await self.syncSession.newSession(with: self.syncSessionIDGenerator)
            }
            newState = await snapshotState(status: newStatus)
        }

        latestState = newState

        if updateExternalStatus {
            updateStateStream(with: latestState)
        }
    }

    private func updateStateStream(with newState: SynchronizerState) {
        streamsUpdateQueue.async { [weak self] in
            self?.stateSubject.send(newState)
        }
    }

    private func notifyMinedTransaction(_ transaction: ZcashTransaction.Overview) {
        streamsUpdateQueue.async { [weak self] in
            self?.eventSubject.send(.minedTransaction(transaction))
        }
    }
}

extension SDKSynchronizer {
    public var transactions: [ZcashTransaction.Overview] {
        get async {
            (try? await self.allTransactions()) ?? []
        }
    }

    public var sentTransactions: [ZcashTransaction.Overview] {
        get async {
            (try? await allSentTransactions()) ?? []
        }
    }

    public var receivedTransactions: [ZcashTransaction.Overview] {
        get async {
            (try? await allReceivedTransactions()) ?? []
        }
    }
}

extension InternalSyncStatus {
    func isDifferent(from otherStatus: InternalSyncStatus) -> Bool {
        switch (self, otherStatus) {
        case (.unprepared, .unprepared): return false
        case (.syncing, .syncing): return false
        case (.synced, .synced): return false
        case (.stopped, .stopped): return false
        case (.disconnected, .disconnected): return false
        case (.error, .error): return false
        default: return true
        }
    }
}

struct SessionTicker {
    /// Helper function to determine whether we are in front of a SyncSession change for a given syncStatus
    /// transition we consider that every sync attempt is a new sync session and should have it's unique UUID reported.
    var isNewSyncSession: (InternalSyncStatus, InternalSyncStatus) -> Bool
}

extension SessionTicker {
    static let live = SessionTicker { oldStatus, newStatus in
        // if the state hasn't changed to a different syncStatus member
        guard oldStatus.isDifferent(from: newStatus) else { return false }

        switch (oldStatus, newStatus) {
        case (.unprepared, .syncing):
            return true
        case (.error, .syncing),
            (.disconnected, .syncing),
            (.stopped, .syncing),
            (.synced, .syncing):
            return true
        default:
            return false
        }
    }
}

extension SDKSynchronizer: TrustedTransactionRecording {}

extension SDKSynchronizer: OHTTPHealthProviding {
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
        let viaTor = await sdkFlags.torEnabled
        return OHTTPHealthProbeBinding(
            endpoint: initializer.endpoint,
            network: initializer.network.networkType,
            viaTor: viaTor,
            tor: initializer.container.resolve(TorClient.self)
        )
    }
}
