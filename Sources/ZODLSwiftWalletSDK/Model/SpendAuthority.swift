import Foundation
import os

/// A pool whose account-derived spending keys the application can use, locally or through an external signer.
public enum SpendingPool: Hashable, Sendable {
    /// Account-derived transparent outputs.
    case transparent
    /// Sapling notes.
    case sapling
    /// Orchard notes.
    case orchard
    /// Ironwood notes.
    case ironwood
}

/// An application's assertion of the account-derived spending capabilities available to it.
///
/// Declare only pools for which the application can obtain signatures, including from hardware wallets.
/// Viewing keys, derivation metadata, and an account's presence in the database grant no authority.
/// An absent account or an empty pool set grants nothing. This value contains no secrets and does not
/// authorize standalone transparent keys or redeem scripts.
public struct SpendAuthority: Equatable, Sendable {
    /// Authorized derived pools, keyed by the wallet's semantic account identifier.
    public let accounts: [AccountUUID: Set<SpendingPool>]

    /// Creates an authority from the application's actual signing capabilities.
    public init(accounts: [AccountUUID: Set<SpendingPool>]) {
        self.accounts = accounts
    }

    /// No signing capability. All wallet funds are watch-only under this authority.
    public static let none = SpendAuthority(accounts: [:])
}

/// The application's current spending capabilities, shared by all backends of one wallet.
///
/// Supply the same provider to the wallet's initializer and any separately constructed backend.
/// Each ordinary native call captures one snapshot; updates affect subsequent calls, including migration chunks.
/// Updating the provider invalidates existing voting and Ledger signing sessions.
/// Updating authority does not cancel a transaction that has already been signed or submitted.
/// Both synchronizers asynchronously refresh and publish balances after updates, even while stopped.
public final class SpendAuthorityProvider: Sendable {
    private struct State: Sendable {
        var authority: SpendAuthority
        var revision: UInt64 = 0
        var observers: [UUID: AsyncStream<UInt64>.Continuation] = [:]
    }

    private let state: OSAllocatedUnfairLock<State>
    let liveAuthority: RustSpendAuthority

    /// Creates a provider, defaulting to no authority.
    public init(_ authority: SpendAuthority = .none) {
        state = OSAllocatedUnfairLock(initialState: State(authority: authority))
        liveAuthority = RustSpendAuthority(authority)
    }

    /// Atomically replaces the entire authority, including revoking omitted accounts and pools.
    public func update(_ authority: SpendAuthority) {
        let notification = state.withLock {
            liveAuthority.update(authority)
            $0.authority = authority
            $0.revision += 1
            return (revision: $0.revision, observers: Array($0.observers.values))
        }
        notification.observers.forEach { $0.yield(notification.revision) }
    }

    /// Captures the complete authority for one operation without requesting any key material.
    public func snapshot() -> SpendAuthority {
        state.withLock { $0.authority }
    }

    var revision: UInt64 { state.withLock { $0.revision } }

    var observerCount: Int { state.withLock { $0.observers.count } }

    /// Registers synchronously so an update cannot be lost before the consumer's task starts.
    func updates() -> AsyncStream<UInt64> {
        AsyncStream(bufferingPolicy: .bufferingNewest(1)) { continuation in
            let id = UUID()
            state.withLock { $0.observers[id] = continuation }
            continuation.onTermination = { [weak self] _ in
                self?.state.withLock { $0.observers[id] = nil }
            }
        }
    }
}

/// Cancels the stream subscription when its synchronizer is released, without retaining that owner.
final class SpendAuthorityObservation: Sendable {
    private let task = OSAllocatedUnfairLock<Task<Void, Never>?>(initialState: nil)

    func observe(_ provider: SpendAuthorityProvider, refresh: @escaping @Sendable () async -> Void) {
        let updates = provider.updates()
        task.withLock { stored in
            precondition(stored == nil)
            stored = Task {
                for await _ in updates {
                    guard !Task.isCancelled else { return }
                    await refresh()
                }
            }
        }
    }

    deinit {
        task.withLock { $0?.cancel() }
    }
}
