import Combine
import Foundation
import XCTest
@testable import TestUtils
@testable import ZODLSwiftWalletSDK

final class SpendAuthorityWipeTests: ZcashTestCase {
    func testClassicUpdateDuringPostDeletionWipeCannotRecreateWallet() async throws {
        try await assertWipeExcludesRefreshes(kind: .classic, holdRunningRead: false)
    }

    func testSlipstreamUpdateDuringPostDeletionWipeCannotRecreateWallet() async throws {
        try await assertWipeExcludesRefreshes(kind: .slipstream, holdRunningRead: false)
    }

    func testClassicWipeDrainsRunningAndRejectsQueuedAuthorityReads() async throws {
        try await assertWipeExcludesRefreshes(kind: .classic, holdRunningRead: true)
    }

    func testSlipstreamWipeDrainsRunningAndRejectsQueuedAuthorityReads() async throws {
        try await assertWipeExcludesRefreshes(kind: .slipstream, holdRunningRead: true)
    }

    func testOverlappingWipesDoNotReopenAdmissionOrReviveOldReads() {
        let gate = BalanceReadGate()
        let generation = gate.generation
        XCTAssertTrue(gate.allows(generation))
        let first = gate.suspend()
        let second = gate.suspend()
        first.resume()
        first.resume()
        XCTAssertFalse(gate.isOpen)
        XCTAssertFalse(gate.allows(generation))
        second.resume()
        XCTAssertTrue(gate.isOpen)
        XCTAssertFalse(gate.allows(generation))
        XCTAssertTrue(gate.allows(gate.generation))
    }

    private func assertWipeExcludesRefreshes(kind: Kind, holdRunningRead: Bool) async throws {
        let fixture = try await makeFixture(kind: kind)
        let readGate = Gate()
        let deletionGate = Gate()
        defer {
            readGate.open()
            deletionGate.open()
        }
        let deleted = expectation(description: "wipe suspended after deleting wallet files")
        fixture.store.wipeHandler = {
            deleted.fulfill()
            await deletionGate.wait()
        }
        let baseline = await fixture.source.readCount
        if holdRunningRead {
            let entered = expectation(description: "authority reader suspended before its file open")
            await fixture.source.suspendNextRead(entered: entered, gate: readGate)
            fixture.provider.update(SpendAuthority(accounts: [TestsData.mockedAccountUUID: [.orchard]]))
            await fulfillment(of: [entered], timeout: 3)
        }

        let wipe = Task {
            try await GiftCardRedeemer.awaitCompletion(of: fixture.sync.wipe())
        }
        let blocked = await waitUntil { !fixture.gate.isOpen }
        XCTAssertTrue(blocked, "wipe must close admission before its first suspension")
        if holdRunningRead {
            XCTAssertTrue(
                FileManager.default.fileExists(atPath: fixture.path.path),
                "an admitted reader must drain before deletion"
            )
            fixture.provider.update(.none)
            await fixture.refresh()
            let readsWhileDraining = await fixture.source.readCount
            XCTAssertEqual(readsWhileDraining, baseline + 1)
            readGate.open()
        }
        await fulfillment(of: [deleted], timeout: 3)
        XCTAssertTrue(
            fixture.sync.latestState.internalSyncStatus.isPrepared,
            "the held deletion window must still precede the zero-state emission"
        )
        assertWalletFilesAbsent(fixture.path)
        let readsAtDeletion = await fixture.source.readCount
        fixture.provider.update(SpendAuthority(accounts: [TestsData.mockedAccountUUID: [.ironwood]]))
        // Join the observer's refresh entry point explicitly, rather than relying on task timing.
        await fixture.refresh()
        let readsAfterUpdate = await fixture.source.readCount
        XCTAssertEqual(readsAfterUpdate, readsAtDeletion)
        assertWalletFilesAbsent(fixture.path)

        deletionGate.open()
        try await wipe.value
        XCTAssertEqual(fixture.sync.latestState.internalSyncStatus, .unprepared)
        fixture.provider.update(.none)
        await fixture.refresh()
        let readsAfterCompletion = await fixture.source.readCount
        XCTAssertEqual(readsAfterCompletion, readsAtDeletion)
        assertWalletFilesAbsent(fixture.path)
        let resumed = await waitUntil { fixture.gate.isOpen }
        XCTAssertTrue(resumed)
    }

    private func assertWalletFilesAbsent(_ path: URL, file: StaticString = #filePath, line: UInt = #line) {
        for suffix in ["", "-wal", "-shm"] {
            XCTAssertFalse(FileManager.default.fileExists(atPath: "\(path.path)\(suffix)"), file: file, line: line)
        }
    }

    private enum Kind { case classic, slipstream }

    private struct Fixture {
        let sync: any Synchronizer
        let provider: SpendAuthorityProvider
        let source: ReopeningSummarySource
        let store: SubmitPlanStoringMock
        let path: URL
        let gate: BalanceReadGate
        let refresh: () async -> Void
    }

    private func makeFixture(kind: Kind) async throws -> Fixture {
        let provider = SpendAuthorityProvider()
        let backend = ReopeningSummaryBackend()
        let store = SubmitPlanStoringMock()
        let sync: any Synchronizer
        let path: URL
        let gate: BalanceReadGate
        let refresh: () async -> Void
        switch kind {
        case .classic:
            let fixture = try await ClassicProcessorCleanupFixture.make(
                storageDirectory: testTempDirectory,
                spendAuthority: provider,
                backend: backend,
                submitPlanStore: store
            )
            try fixture.prepareRoot()
            sync = fixture.synchronizer
            path = fixture.synchronizer.initializer.dataDbURL
            gate = fixture.synchronizer.balanceReadGate
            refresh = { await fixture.synchronizer.refreshAuthorityBalances() }
        case .slipstream:
            let engine = GatedFakeSlipstreamEngine()
            try await engine.open(network: ZcashNetworkBuilder.network(for: .testnet))
            let synchronizer = try makeSlipstreamSynchronizer(
                engine: engine,
                welding: backend,
                spendAuthority: provider,
                submitPlanStore: store
            )
            await synchronizer.setInternalSyncStatusForTesting(.stopped)
            sync = synchronizer
            path = try __dataDbURL()
            gate = synchronizer.balanceReadGate
            refresh = { await synchronizer.refreshAuthorityBalances() }
        }
        let source = ReopeningSummarySource(path: path)
        backend.getWalletSummaryClosure = { await source.read() }
        _ = await source.read()
        return Fixture(sync: sync, provider: provider, source: source, store: store, path: path, gate: gate, refresh: refresh)
    }
}

/// Models the creating open a summary backend may perform before it returns or throws.
private actor ReopeningSummarySource {
    let path: URL
    private var suspension: (XCTestExpectation, Gate)?
    private(set) var readCount = 0

    init(path: URL) { self.path = path }

    func suspendNextRead(entered: XCTestExpectation, gate: Gate) {
        suspension = (entered, gate)
    }

    func read() async -> WalletSummary? {
        readCount += 1
        if let (entered, gate) = suspension {
            suspension = nil
            entered.fulfill()
            await gate.wait()
        }
        XCTAssertTrue(FileManager.default.createFile(atPath: path.path, contents: Data()))
        return nil
    }
}

private final class ReopeningSummaryBackend: ZcashRustBackendWeldingMock, LocalBalanceProviding {
    func getWalletSummaryWithLocalBalances() async throws -> (summary: WalletSummary?, localBalances: [AccountUUID: AccountBalance]) {
        let summary = try await getWalletSummary()
        return (summary, summary?.accountBalances ?? [:])
    }

    func getLocalAccountBalances() async throws -> [AccountUUID: AccountBalance] {
        try await getWalletSummary()?.accountBalances ?? [:]
    }
}
