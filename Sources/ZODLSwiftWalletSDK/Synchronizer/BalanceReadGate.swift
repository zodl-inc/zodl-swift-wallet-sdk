import Foundation
import os

/// Closes admission before a wipe drains its balance-read lane and deletes wallet files.
///
/// Suspensions overlap: completing one wipe must not reopen a lane another wipe still owns.
final class BalanceReadGate: Sendable {
    private struct State: Sendable {
        var suspensions: Set<UUID> = []
        var generation: UInt64 = 0
    }

    private let state = OSAllocatedUnfairLock(initialState: State())

    var isOpen: Bool { state.withLock { $0.suspensions.isEmpty } }
    var generation: UInt64 { state.withLock { $0.generation } }

    func allows(_ generation: UInt64) -> Bool {
        state.withLock { $0.suspensions.isEmpty && $0.generation == generation }
    }

    func suspend() -> Suspension {
        let id = UUID()
        state.withLock {
            $0.suspensions.insert(id)
            $0.generation += 1
        }
        return Suspension(gate: self, id: id)
    }

    final class Suspension: Sendable {
        private let gate: BalanceReadGate
        private let id: OSAllocatedUnfairLock<UUID?>

        init(gate: BalanceReadGate, id: UUID) {
            self.gate = gate
            self.id = OSAllocatedUnfairLock(initialState: id)
        }

        func resume() {
            let released = id.withLock { id in
                defer { id = nil }
                return id
            }
            if let released {
                gate.state.withLock { _ = $0.suspensions.remove(released) }
            }
        }

        deinit {
            resume()
        }
    }
}
