//
//  WalletSummary.swift
//
//
//  Created by Jack Grigg on 06/09/2023.
//

import Foundation

public struct PoolBalance: Equatable {
    public let spendableValue: Zatoshi
    public let changePendingConfirmation: Zatoshi
    public let valuePendingSpendability: Zatoshi
    /// The value currently locked by an explicit output lock (e.g. the Orchard migration residual
    /// locked via the "Lock balance" choice) and therefore excluded from `spendableValue`. Locked
    /// value still belongs to the account — it is part of `total()` — it just cannot be selected
    /// for spending until it is unlocked.
    public let lockedValue: Zatoshi
    /// Value the application's declared authority cannot sign for. Included in `total()`.
    public let watchOnlyValue: Zatoshi
    /// Value at or below the marginal fee. Excluded from `total()`, matching librustzcash.
    public let uneconomicValue: Zatoshi

    static let zero = PoolBalance(
        spendableValue: .zero,
        changePendingConfirmation: .zero,
        valuePendingSpendability: .zero,
        lockedValue: .zero
    )

    init(
        spendableValue: Zatoshi,
        changePendingConfirmation: Zatoshi,
        valuePendingSpendability: Zatoshi,
        lockedValue: Zatoshi = .zero,
        watchOnlyValue: Zatoshi = .zero,
        uneconomicValue: Zatoshi = .zero
    ) {
        self.spendableValue = spendableValue
        self.changePendingConfirmation = changePendingConfirmation
        self.valuePendingSpendability = valuePendingSpendability
        self.lockedValue = lockedValue
        self.watchOnlyValue = watchOnlyValue
        self.uneconomicValue = uneconomicValue
    }

    public func total() -> Zatoshi {
        self.spendableValue + self.changePendingConfirmation + self.valuePendingSpendability
            + self.lockedValue + self.watchOnlyValue
    }

    /// Moves only spendable value into pending spendability without changing the total.
    func withSpendableMasked() -> PoolBalance {
        PoolBalance(
            spendableValue: .zero,
            changePendingConfirmation: changePendingConfirmation,
            valuePendingSpendability: valuePendingSpendability + spendableValue,
            lockedValue: lockedValue,
            watchOnlyValue: watchOnlyValue,
            uneconomicValue: uneconomicValue
        )
    }

    /// Conservatively preserves value when no balance classified under the current authority is available.
    func asWatchOnly() -> PoolBalance {
        PoolBalance(
            spendableValue: .zero,
            changePendingConfirmation: .zero,
            valuePendingSpendability: .zero,
            watchOnlyValue: total(),
            uneconomicValue: uneconomicValue
        )
    }
}

public struct AccountBalance: Equatable {
    public let saplingBalance: PoolBalance
    public let orchardBalance: PoolBalance
    /// The Ironwood (Orchard note-version V3 / NU6.3) balance. Ironwood is received at the account's
    /// Orchard receiver. Non-zero only on NU6.3-active networks served by an Ironwood-aware
    /// lightwalletd (live on the public Ironwood testnet).
    public let ironwoodBalance: PoolBalance
    public let unshielded: Zatoshi
    /// Non-script transparent funds, including watch-only value. Its total is represented by
    /// `unshielded + awaitingResolution`; do not add this breakdown to those fields again.
    public let unshieldedBalance: PoolBalance
    /// Standalone P2SH balances, excluded from `unshielded`, `awaitingResolution`, and shielded pools.
    public let scriptBalances: [TransparentAddress: PoolBalance]

    /// This field is reserved for special operations.
    /// Its current use relates to the time period when the chain tip has not yet been updated, and an attempt would otherwise be made to shield transparent funds.
    /// Such a scenario would result in failure, so the funds are moved to `awaitingResolution` until the chain tip is updated.
    /// The goal is to report the total amount along with the expected value.
    public let awaitingResolution: Zatoshi

    static let zero = AccountBalance(
        saplingBalance: .zero,
        orchardBalance: .zero,
        ironwoodBalance: .zero,
        unshielded: .zero,
        awaitingResolution: .zero
    )

    init(
        saplingBalance: PoolBalance,
        orchardBalance: PoolBalance,
        ironwoodBalance: PoolBalance = .zero,
        unshielded: Zatoshi,
        awaitingResolution: Zatoshi = .zero,
        unshieldedBalance: PoolBalance? = nil,
        scriptBalances: [TransparentAddress: PoolBalance] = [:]
    ) {
        self.saplingBalance = saplingBalance
        self.orchardBalance = orchardBalance
        self.ironwoodBalance = ironwoodBalance
        self.unshielded = unshielded
        self.awaitingResolution = awaitingResolution
        self.unshieldedBalance = unshieldedBalance ?? PoolBalance(
            spendableValue: unshielded,
            changePendingConfirmation: .zero,
            valuePendingSpendability: awaitingResolution
        )
        self.scriptBalances = scriptBalances
    }

    /// The spendable value summed across every shielded pool (Sapling, Orchard,
    /// Ironwood). Prefer this over summing pools at call sites — a new shielded
    /// pool then flows through automatically.
    public var shieldedSpendableValue: Zatoshi {
        saplingBalance.spendableValue + orchardBalance.spendableValue + ironwoodBalance.spendableValue
    }

    /// The economically relevant total, including locked and watch-only value, across shielded
    /// pools only. Transparent and standalone script balances are excluded.
    public func shieldedTotal() -> Zatoshi {
        saplingBalance.total() + orchardBalance.total() + ironwoodBalance.total()
    }

    /// The economically relevant total across shielded, transparent, and standalone script funds.
    /// Includes locked and watch-only value; excludes uneconomic value.
    public func total() -> Zatoshi {
        scriptBalances.values.reduce(shieldedTotal() + unshielded + awaitingResolution) { $0 + $1.total() }
    }

    /// Value not authorized by the application across all pools and standalone scripts.
    public var watchOnlyValue: Zatoshi {
        scriptBalances.values.reduce(
            saplingBalance.watchOnlyValue + orchardBalance.watchOnlyValue
                + ironwoodBalance.watchOnlyValue + unshieldedBalance.watchOnlyValue
        ) { $0 + $1.watchOnlyValue }
    }

    func asWatchOnly() -> AccountBalance {
        AccountBalance(
            saplingBalance: saplingBalance.asWatchOnly(),
            orchardBalance: orchardBalance.asWatchOnly(),
            ironwoodBalance: ironwoodBalance.asWatchOnly(),
            unshielded: unshielded,
            awaitingResolution: awaitingResolution,
            unshieldedBalance: unshieldedBalance.asWatchOnly(),
            scriptBalances: scriptBalances.mapValues { $0.asWatchOnly() }
        )
    }

    /// The change pending confirmation, summed across every shielded pool.
    public var shieldedChangePendingConfirmation: Zatoshi {
        saplingBalance.changePendingConfirmation + orchardBalance.changePendingConfirmation
            + ironwoodBalance.changePendingConfirmation
    }

    /// The value pending spendability, summed across every shielded pool.
    public var shieldedValuePendingSpendability: Zatoshi {
        saplingBalance.valuePendingSpendability + orchardBalance.valuePendingSpendability
            + ironwoodBalance.valuePendingSpendability
    }
}

struct ScanProgress: Equatable {
    let numerator: UInt64
    let denominator: UInt64

    var isComplete: Bool {
        numerator == denominator
    }

    func progress() throws -> Float {
        guard denominator != 0 else {
            return 1.0
        }

        let value = Float(numerator) / Float(denominator)

        // this shouldn't happen but if it does, we need to get notified by clients and work on a fix
        if value > 1.0 {
            throw ZcashError.rustScanProgressOutOfRange("\(value)")
        }

        return value
    }
}

struct WalletSummary: Equatable {
    let accountBalances: [AccountUUID: AccountBalance]
    let chainTipHeight: BlockHeight
    let fullyScannedHeight: BlockHeight
    let recoveryProgress: ScanProgress?
    let scanProgress: ScanProgress?
    let nextSaplingSubtreeIndex: UInt32
    let nextOrchardSubtreeIndex: UInt32
    let nextIronwoodSubtreeIndex: UInt32
}
