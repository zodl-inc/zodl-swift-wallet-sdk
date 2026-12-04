import libzcashlc

extension ZcashRustBackend {
    /// Holds one complete snapshot and its backing allocation alive for the entire FFI operation.
    func withSpendAuthority<Result>(
        _ body: (UnsafePointer<FfiAccountSpendAuthority>?, UInt) throws -> Result
    ) rethrows -> Result {
        try spendAuthority.snapshot().withFFI(body)
    }
}

extension SpendAuthority {
    func withFFI<Result>(
        _ body: (UnsafePointer<FfiAccountSpendAuthority>?, UInt) throws -> Result
    ) rethrows -> Result {
        let entries = accounts.map { account, pools in
            var entry = FfiAccountSpendAuthority()
            withUnsafeMutableBytes(of: &entry.account_uuid) { bytes in
                bytes.copyBytes(from: account.id)
            }
            entry.transparent = pools.contains(.transparent)
            entry.sapling = pools.contains(.sapling)
            entry.orchard = pools.contains(.orchard)
            entry.ironwood = pools.contains(.ironwood)
            return entry
        }
        return try entries.withUnsafeBufferPointer { buffer in
            try body(buffer.baseAddress, UInt(buffer.count))
        }
    }
}

/// Owns a Rust-side live authority without exposing raw pointers in the public model.
final class RustSpendAuthority: @unchecked Sendable {
    let handle: OpaquePointer

    init(_ authority: SpendAuthority) {
        handle = zcashlc_spend_authority_new()
        update(authority)
    }

    func update(_ authority: SpendAuthority) {
        let updated = authority.withFFI { entries, count in
            zcashlc_spend_authority_update(handle, entries, count)
        }
        precondition(updated, "Could not update spend authority")
    }

    deinit {
        zcashlc_spend_authority_free(handle)
    }
}
