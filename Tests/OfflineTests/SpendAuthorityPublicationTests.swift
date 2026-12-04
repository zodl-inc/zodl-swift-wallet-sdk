import Combine
import Foundation
import os
import XCTest
@testable import TestUtils
@testable import ZODLSwiftWalletSDK

final class SpendAuthorityPublicationTests: ZcashTestCase {
    private let account = TestsData.mockedAccountUUID
    private var cancellables: Set<AnyCancellable> = []

    override func tearDown() {
        cancellables.removeAll()
        super.tearDown()
    }

    func testClassicStoppedGrantAndRevokePublishWithoutStatusChange() async throws {
        let provider = SpendAuthorityProvider()
        let source = AuthoritySummarySource(provider: provider, account: account)
        let fixture = try await classic(provider: provider, source: source)
        await fixture.synchronizer.updateStatus(.stopped)
        try await assertGrantAndRevoke(sync: fixture.synchronizer, provider: provider)
    }

    func testSlipstreamStoppedGrantAndRevokePublishWithoutStatusChange() async throws {
        let provider = SpendAuthorityProvider()
        let source = AuthoritySummarySource(provider: provider, account: account)
        let sync = try await slipstream(provider: provider, source: source)
        try await assertGrantAndRevoke(sync: sync, provider: provider)
    }

    func testClassicUnavailableSummaryFailsClosedAfterRevocation() async throws {
        let provider = SpendAuthorityProvider()
        let source = AuthoritySummarySource(provider: provider, account: account)
        let fixture = try await classic(provider: provider, source: source)
        try await assertGrantAndRevoke(sync: fixture.synchronizer, provider: provider, unavailableAfterGrant: source)
    }

    func testSlipstreamUnavailableSummaryFailsClosedAfterRevocation() async throws {
        let provider = SpendAuthorityProvider()
        let source = AuthoritySummarySource(provider: provider, account: account)
        let sync = try await slipstream(provider: provider, source: source)
        try await assertGrantAndRevoke(sync: sync, provider: provider, unavailableAfterGrant: source)
    }

    func testClassicRejectsSuspendedSummaryAfterRevocationAndSerializesRefreshes() async throws {
        let provider = SpendAuthorityProvider()
        let source = AuthoritySummarySource(provider: provider, account: account)
        let fixture = try await classic(provider: provider, source: source)
        await fixture.synchronizer.updateStatus(.stopped)
        try await assertSuspendedRead(sync: fixture.synchronizer, provider: provider, source: source) {
            await fixture.synchronizer.updateStatus(.syncing(0.5, false))
            await fixture.synchronizer.updateStatus(.stopped)
        }
    }

    func testSlipstreamRejectsSuspendedSummaryAfterRevocationAndConcurrentRead() async throws {
        let provider = SpendAuthorityProvider()
        let source = AuthoritySummarySource(provider: provider, account: account)
        let sync = try await slipstream(provider: provider, source: source)
        try await assertSuspendedRead(sync: sync, provider: provider, source: source)
    }

    func testSlipstreamSuspendedAuthorityRefreshSurvivesStartAndStop() async throws {
        let provider = SpendAuthorityProvider()
        let source = AuthoritySummarySource(provider: provider, account: account)
        let sync = try await slipstream(provider: provider, source: source)
        let entered = expectation(description: "observer captured grant")
        let gate = Gate()
        defer { gate.open() }
        await source.suspendNextRead(entered: entered, gate: gate)
        let refreshed = expectation(description: "replacement stopped session publishes revocation")
        let record = AuthorityStateRecord()
        sync.stateStream.dropFirst().sink { record.append($0) }.store(in: &cancellables)
        sync.stateStream.filter {
            $0.internalSyncStatus == .stopped && $0.accountsBalances[self.account]?.watchOnlyValue == Zatoshi(100_000)
        }.prefix(1).sink { _ in refreshed.fulfill() }.store(in: &cancellables)
        provider.update(SpendAuthority(accounts: [account: [.orchard]]))
        await fulfillment(of: [entered], timeout: 3)
        try await sync.start(retry: false)
        await sync.stopAndWait()
        provider.update(.none)
        gate.open()
        await fulfillment(of: [refreshed], timeout: 3)
        XCTAssertEqual(sync.latestState.internalSyncStatus, .stopped)
        XCTAssertFalse(record.states.contains { $0.accountsBalances[self.account]?.shieldedSpendableValue == Zatoshi(50_000) })
    }

    func testSeparateProvidersDoNotRefreshAnotherWallet() async throws {
        let first = SpendAuthorityProvider()
        let second = SpendAuthorityProvider()
        let firstSource = AuthoritySummarySource(provider: first, account: account)
        let secondSource = AuthoritySummarySource(provider: second, account: account)
        let classicFixture = try await classic(provider: first, source: firstSource)
        await classicFixture.synchronizer.updateStatus(.stopped)
        let slipstream = try await slipstream(provider: second, source: secondSource)
        let secondReads = await secondSource.readCount
        let untouched = expectation(description: "second wallet receives no first-provider publication")
        untouched.isInverted = true
        slipstream.stateStream.dropFirst().sink { _ in untouched.fulfill() }.store(in: &cancellables)
        let published = expectation(description: "first wallet refreshed")
        classicFixture.synchronizer.stateStream.filter { $0.accountsBalances[self.account]?.shieldedSpendableValue == Zatoshi(50_000) }
            .prefix(1).sink { _ in published.fulfill() }.store(in: &cancellables)
        first.update(SpendAuthority(accounts: [account: [.orchard]]))
        await fulfillment(of: [published], timeout: 3)
        await fulfillment(of: [untouched], timeout: 0.2)
        XCTAssertEqual(second.snapshot(), .none)
        XCTAssertEqual(slipstream.latestState.internalSyncStatus, .stopped)
        XCTAssertTrue(slipstream.latestState.accountsBalances.isEmpty)
        let finalSecondReads = await secondSource.readCount
        XCTAssertEqual(finalSecondReads, secondReads)
    }

    func testClassicObservationDoesNotRetainSynchronizer() async throws {
        let provider = SpendAuthorityProvider()
        var fixture: ClassicProcessorCleanupFixture? = try await ClassicProcessorCleanupFixture.make(
            storageDirectory: testTempDirectory,
            spendAuthority: provider
        )
        weak var sync = fixture?.synchronizer
        XCTAssertEqual(provider.observerCount, 1)
        fixture = nil
        let released = await waitUntil { sync == nil && provider.observerCount == 0 }
        XCTAssertTrue(released)
        provider.update(.none)
    }

    func testSlipstreamObservationDoesNotRetainSynchronizer() async throws {
        let provider = SpendAuthorityProvider()
        var sync: SlipstreamSynchronizer? = try makeSlipstreamSynchronizer(
            engine: GatedFakeSlipstreamEngine(),
            spendAuthority: provider
        )
        weak var weakSync = sync
        XCTAssertEqual(provider.observerCount, 1)
        sync = nil
        let released = await waitUntil { weakSync == nil && provider.observerCount == 0 }
        XCTAssertTrue(released)
        provider.update(.none)
    }

    private func classic(provider: SpendAuthorityProvider, source: AuthoritySummarySource) async throws -> ClassicProcessorCleanupFixture {
        let fixture = try await ClassicProcessorCleanupFixture.make(storageDirectory: testTempDirectory, spendAuthority: provider)
        fixture.backend.getWalletSummaryClosure = { await source.read() }
        let stopped = expectation(description: "classic stopped state delivered")
        fixture.synchronizer.stateStream.filter { $0.internalSyncStatus == .stopped }
            .prefix(1).sink { _ in stopped.fulfill() }.store(in: &cancellables)
        await fixture.synchronizer.updateStatus(.stopped)
        await fulfillment(of: [stopped], timeout: 3)
        return fixture
    }

    private func slipstream(provider: SpendAuthorityProvider, source: AuthoritySummarySource) async throws -> SlipstreamSynchronizer {
        let engine = GatedFakeSlipstreamEngine()
        await engine.setWalletSummaryHandler { await source.read() }
        await engine.setNextSnapshot(SlipstreamSnapshot.testSyncing(progressPermille: 100, tipFresh: 1))
        try await engine.open(network: ZcashNetworkBuilder.network(for: .testnet))
        let sync = try makeSlipstreamSynchronizer(engine: engine, spendAuthority: provider)
        await sync.setInternalSyncStatusForTesting(.stopped)
        return sync
    }

    private func assertGrantAndRevoke(
        sync: any Synchronizer,
        provider: SpendAuthorityProvider,
        unavailableAfterGrant: AuthoritySummarySource? = nil
    ) async throws {
        let granted = expectation(description: "stopped wallet publishes grant")
        let revoked = expectation(description: "stopped wallet publishes revocation")
        let record = AuthorityStateRecord()
        sync.stateStream.sink { record.append($0) }.store(in: &cancellables)
        sync.stateStream.filter { $0.accountsBalances[self.account]?.shieldedSpendableValue == Zatoshi(50_000) }
            .prefix(1).sink { _ in granted.fulfill() }.store(in: &cancellables)
        provider.update(SpendAuthority(accounts: [account: [.orchard]]))
        await fulfillment(of: [granted], timeout: 3)
        XCTAssertEqual(sync.latestState.accountsBalances[account]?.shieldedSpendableValue, Zatoshi(50_000))
        await unavailableAfterGrant?.makeUnavailable()
        sync.stateStream.filter { $0.accountsBalances[self.account]?.watchOnlyValue == Zatoshi(100_000) }
            .prefix(1).sink { _ in revoked.fulfill() }.store(in: &cancellables)
        provider.update(.none)
        await fulfillment(of: [revoked], timeout: 3)
        let balance = try XCTUnwrap(sync.latestState.accountsBalances[account])
        XCTAssertEqual(balance.shieldedSpendableValue, .zero)
        XCTAssertEqual(balance.total(), Zatoshi(100_000))
        XCTAssertEqual(balance.watchOnlyValue, Zatoshi(100_000))
        XCTAssertTrue(record.states.filter { !$0.accountsBalances.isEmpty }.allSatisfy { $0.internalSyncStatus == .stopped })
    }

    private func assertSuspendedRead(
        sync: any Synchronizer,
        provider: SpendAuthorityProvider,
        source: AuthoritySummarySource,
        concurrentPublication: (@Sendable () async -> Void)? = nil
    ) async throws {
        let entered = expectation(description: "grant summary captured before suspension")
        let gate = Gate()
        defer { gate.open() }
        await source.suspendNextRead(entered: entered, gate: gate)
        let revoked = expectation(description: "only current authority published")
        let record = AuthorityStateRecord()
        sync.stateStream.dropFirst().sink { record.append($0) }.store(in: &cancellables)
        sync.stateStream.dropFirst().filter { $0.accountsBalances[self.account]?.watchOnlyValue == Zatoshi(100_000) }
            .prefix(1).sink { _ in revoked.fulfill() }.store(in: &cancellables)
        provider.update(SpendAuthority(accounts: [account: [.orchard]]))
        await fulfillment(of: [entered], timeout: 3)
        // A direct read overlaps the observer's suspended refresh; neither may publish that old grant.
        let concurrentRead = Task { try await sync.getAccountsBalances() }
        let publication = Task { await concurrentPublication?() }
        provider.update(.none)
        gate.open()
        await fulfillment(of: [revoked], timeout: 3)
        _ = try await concurrentRead.value
        await publication.value
        XCTAssertFalse(record.states.contains { $0.accountsBalances[self.account]?.shieldedSpendableValue == Zatoshi(50_000) })
        XCTAssertEqual(sync.latestState.internalSyncStatus, .stopped)
        XCTAssertEqual(sync.latestState.accountsBalances[account]?.watchOnlyValue, Zatoshi(100_000))
    }
}

private final class AuthorityStateRecord: Sendable {
    private let storage = OSAllocatedUnfairLock(initialState: [SynchronizerState]())
    var states: [SynchronizerState] { storage.withLock { $0 } }
    func append(_ state: SynchronizerState) { storage.withLock { $0.append(state) } }
}

private actor AuthoritySummarySource {
    let provider: SpendAuthorityProvider
    let account: AccountUUID
    private var suspension: (XCTestExpectation, Gate)?
    private var unavailable = false
    private(set) var readCount = 0

    init(provider: SpendAuthorityProvider, account: AccountUUID) {
        self.provider = provider
        self.account = account
    }

    func suspendNextRead(entered: XCTestExpectation, gate: Gate) {
        suspension = (entered, gate)
    }

    func makeUnavailable() {
        unavailable = true
    }

    func read() async -> WalletSummary? {
        readCount += 1
        guard !unavailable else { return nil }
        let pools = provider.snapshot().accounts[account] ?? []
        func pool(_ value: Int64, _ kind: SpendingPool) -> PoolBalance {
            PoolBalance(
                spendableValue: Zatoshi(pools.contains(kind) ? value : 0),
                changePendingConfirmation: .zero,
                valuePendingSpendability: .zero,
                watchOnlyValue: Zatoshi(pools.contains(kind) ? 0 : value)
            )
        }
        let summary = WalletSummary(
            accountBalances: [account: AccountBalance(
                saplingBalance: pool(20_000, .sapling),
                orchardBalance: pool(50_000, .orchard),
                ironwoodBalance: pool(30_000, .ironwood),
                unshielded: .zero
            )],
            chainTipHeight: 3_000_010,
            fullyScannedHeight: 3_000_010,
            recoveryProgress: nil,
            scanProgress: nil,
            nextSaplingSubtreeIndex: 0,
            nextOrchardSubtreeIndex: 0,
            nextIronwoodSubtreeIndex: 0
        )
        if let (entered, gate) = suspension {
            suspension = nil
            entered.fulfill()
            await gate.wait()
        }
        return summary
    }
}
