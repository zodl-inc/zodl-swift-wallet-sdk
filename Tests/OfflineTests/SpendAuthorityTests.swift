import XCTest
@testable import ZODLSwiftWalletSDK

final class SpendAuthorityTests: XCTestCase {
    func testDefaultAuthorityGrantsNothing() {
        XCTAssertTrue(SpendAuthorityProvider().snapshot().accounts.isEmpty)
    }

    func testUpdateReplacesAuthorityWithoutChangingCapturedSnapshot() {
        let account = AccountUUID(id: Array(repeating: 1, count: 16))
        let provider = SpendAuthorityProvider(SpendAuthority(accounts: [account: [.orchard]]))
        let snapshot = provider.snapshot()

        provider.update(SpendAuthority(accounts: [account: [.ironwood, .transparent]]))

        XCTAssertEqual(snapshot.accounts[account], [.orchard])
        XCTAssertEqual(provider.snapshot().accounts[account], [.ironwood, .transparent])
        provider.update(.none)
        XCTAssertNil(provider.snapshot().accounts[account])
    }

    func testBalancesPreserveWatchOnlyAndExcludeUneconomicValueFromTotals() {
        let pool = PoolBalance(
            spendableValue: Zatoshi(1),
            changePendingConfirmation: Zatoshi(2),
            valuePendingSpendability: Zatoshi(3),
            lockedValue: Zatoshi(4),
            watchOnlyValue: Zatoshi(5),
            uneconomicValue: Zatoshi(6)
        )
        XCTAssertEqual(pool.total(), Zatoshi(15))
        let masked = pool.withSpendableMasked()
        XCTAssertEqual(masked.total(), pool.total())
        XCTAssertEqual(masked.spendableValue, .zero)
        XCTAssertEqual(masked.valuePendingSpendability, Zatoshi(4))
        XCTAssertEqual(masked.watchOnlyValue, pool.watchOnlyValue)
        XCTAssertEqual(masked.uneconomicValue, pool.uneconomicValue)
        XCTAssertEqual(masked.withSpendableMasked(), masked)
        let watchOnly = pool.asWatchOnly()
        XCTAssertEqual(watchOnly.total(), pool.total())
        XCTAssertEqual(watchOnly.watchOnlyValue, pool.total())
        XCTAssertEqual(watchOnly.spendableValue, .zero)
        XCTAssertEqual(watchOnly.uneconomicValue, pool.uneconomicValue)
    }

    func testStandaloneScriptsAreIncludedExactlyOnceAndSurviveStaleTipMasking() {
        let account = AccountUUID(id: Array(repeating: 2, count: 16))
        let address = TransparentAddress(validatedEncoding: "t3KPPqPUG1HtHB6L3ryaricxPMNkLfJjuxz")
        let scripts = PoolBalance(
            spendableValue: Zatoshi(2),
            changePendingConfirmation: .zero,
            valuePendingSpendability: .zero,
            watchOnlyValue: Zatoshi(3)
        )
        let transparent = PoolBalance(
            spendableValue: Zatoshi(7),
            changePendingConfirmation: .zero,
            valuePendingSpendability: .zero,
            watchOnlyValue: Zatoshi(11)
        )
        let balance = AccountBalance(
            saplingBalance: .zero,
            orchardBalance: scripts,
            unshielded: transparent.total(),
            unshieldedBalance: transparent,
            scriptBalances: [address: scripts]
        )
        let summary = WalletSummary(
            accountBalances: [account: balance],
            chainTipHeight: 10,
            fullyScannedHeight: 10,
            recoveryProgress: nil,
            scanProgress: nil,
            nextSaplingSubtreeIndex: 0,
            nextOrchardSubtreeIndex: 0,
            nextIronwoodSubtreeIndex: 0
        )
        let masked = summary.withSpendableMasked()
        XCTAssertEqual(balance.total(), Zatoshi(28))
        XCTAssertEqual(balance.shieldedTotal(), Zatoshi(5))
        XCTAssertEqual(balance.watchOnlyValue, Zatoshi(17))
        XCTAssertEqual(masked.accountBalances[account]?.total(), balance.total())
        XCTAssertEqual(masked.accountBalances[account]?.unshielded, Zatoshi(11))
        XCTAssertEqual(masked.accountBalances[account]?.awaitingResolution, Zatoshi(7))
        XCTAssertEqual(masked.accountBalances[account]?.scriptBalances[address]?.watchOnlyValue, Zatoshi(3))
        XCTAssertEqual(masked.accountBalances[account]?.scriptBalances[address]?.spendableValue, .zero)
        XCTAssertEqual(masked.withSpendableMasked(), masked)
    }
}
