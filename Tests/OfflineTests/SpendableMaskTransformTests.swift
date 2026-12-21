//
//  SpendableMaskTransformTests.swift
//  ZODLSwiftWalletSDK
//

import XCTest
@_spi(QuantumSafe) @testable import ZODLSwiftWalletSDK

/// The stale-tip mask has one per-account definition, `AccountBalance.withSpendableMasked()`, which
/// `WalletSummary.withSpendableMasked()` applies to every account. The synchronizer also applies it
/// to balances it carries over, so both entry points must produce exactly the same amounts.
final class SpendableMaskTransformTests: XCTestCase {
    private func pool(spendable: Int64, change: Int64, pending: Int64, locked: Int64) -> PoolBalance {
        PoolBalance(
            spendableValue: Zatoshi(spendable),
            changePendingConfirmation: Zatoshi(change),
            valuePendingSpendability: Zatoshi(pending),
            lockedValue: Zatoshi(locked)
        )
    }

    private func balanceWithEveryPoolFunded() -> AccountBalance {
        AccountBalance(
            saplingBalance: pool(spendable: 100_000, change: 1_000, pending: 2_000, locked: 3_000),
            orchardBalance: pool(spendable: 200_000, change: 4_000, pending: 5_000, locked: 6_000),
            ironwoodBalance: pool(spendable: 300_000, change: 7_000, pending: 8_000, locked: 9_000),
            quantumSafeBalance: pool(spendable: 400_000, change: 10_000, pending: 11_000, locked: 12_000),
            unshielded: Zatoshi(70_000),
            awaitingResolution: Zatoshi(0)
        )
    }

    func testAccountBalanceMaskMovesEverySpendableValueToPending() {
        let masked = balanceWithEveryPoolFunded().withSpendableMasked()

        XCTAssertEqual(masked.saplingBalance, pool(spendable: 0, change: 1_000, pending: 102_000, locked: 3_000))
        XCTAssertEqual(masked.orchardBalance, pool(spendable: 0, change: 4_000, pending: 205_000, locked: 6_000))
        XCTAssertEqual(masked.ironwoodBalance, pool(spendable: 0, change: 7_000, pending: 308_000, locked: 9_000))
        XCTAssertEqual(masked.quantumSafeBalance, pool(spendable: 0, change: 10_000, pending: 411_000, locked: 12_000))
        XCTAssertEqual(masked.unshielded, Zatoshi(0), "transparent is not spendable while masked")
        XCTAssertEqual(masked.awaitingResolution, Zatoshi(70_000), "the transparent balance moves to awaiting resolution")
    }

    func testWalletSummaryMaskMapsEveryAccount() {
        let first = AccountUUID(id: [UInt8](repeating: 1, count: 16))
        let second = AccountUUID(id: [UInt8](repeating: 2, count: 16))
        let secondBalance = AccountBalance(
            saplingBalance: pool(spendable: 0, change: 0, pending: 0, locked: 0),
            orchardBalance: pool(spendable: 900_000, change: 0, pending: 50_000, locked: 0),
            unshielded: Zatoshi(0)
        )
        let summary = WalletSummary(
            accountBalances: [first: balanceWithEveryPoolFunded(), second: secondBalance],
            chainTipHeight: 3_000_000,
            fullyScannedHeight: 2_999_990,
            recoveryProgress: nil,
            scanProgress: nil,
            nextSaplingSubtreeIndex: 11,
            nextOrchardSubtreeIndex: 12,
            nextIronwoodSubtreeIndex: 13
        )

        let masked = summary.withSpendableMasked()

        XCTAssertEqual(masked.accountBalances[first], balanceWithEveryPoolFunded().withSpendableMasked())
        XCTAssertEqual(masked.accountBalances[second], secondBalance.withSpendableMasked())
        XCTAssertEqual(masked.accountBalances.count, 2)
        XCTAssertEqual(masked.chainTipHeight, 3_000_000)
        XCTAssertEqual(masked.fullyScannedHeight, 2_999_990)
        XCTAssertEqual(masked.nextSaplingSubtreeIndex, 11)
        XCTAssertEqual(masked.nextOrchardSubtreeIndex, 12)
        XCTAssertEqual(masked.nextIronwoodSubtreeIndex, 13)
    }
}
