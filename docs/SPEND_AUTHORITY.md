# Application-declared signing capability

The wallet database stores viewing keys and derivation metadata, not spending capability.
An application declares the derived pools it can sign for in a `SpendAuthority`, keyed by
`AccountUUID`. A hardware wallet's ability to provide signatures counts; importing its UFVK
alone does not. Do not unlock a seed or request a spending key for a balance query.

Create one `SpendAuthorityProvider` per wallet and pass it as the `spendAuthority:` argument
alongside the wallet's normal `Initializer` configuration:

```swift
let authority = SpendAuthorityProvider()
```

Once the application knows an account's UUID and its available signer capabilities:

```swift
authority.update(SpendAuthority(accounts: [
    softwareAccount: [.transparent, .sapling, .orchard, .ironwood],
    hardwareAccount: [.orchard, .ironwood]
]))
```

Each update replaces the whole map. Omitted accounts and pools have no authority. The default
is empty; creating an account or importing a UFVK does not grant it. Update when a signer is
added, removed, or becomes unavailable. Only declare capabilities the application can actually
exercise; the declaration is not a cryptographic proof of key possession.

Synchronization, automatic balances, transaction proposals, and migration share the provider.
Each ordinary native call captures one immutable snapshot. A chunked migration captures a
snapshot for each chunk. Revocation applies to subsequent calls, not to signatures or submissions
that have already happened. Cancellation and
unlocking migration residuals remain possible after revocation.

Creating transactions or unsigned PCZTs from a saved proposal checks the current declaration for
the spending account and its actual input pools. Revoking a required input pool rejects either
operation, even when transaction creation receives an explicit spending key. Changing unrelated
accounts or pools does not invalidate an ordinary proposal; output-only pools need no declaration.
This is an additional, stricter SDK policy, not a librustzcash requirement or a revocable ACL.
Librustzcash's actual-spending-key and unsigned-PCZT APIs can use a previously selected proposal
independently of the provider.

Account-scoped migration operations require Orchard authority. Account-free availability and
block-rate queries do not require signing capability.

For voting, construct `VotingRustBackend(spendAuthority: authority)` with the same provider.
Voting requires the account's declared Ironwood signing capability, including external signing.
Any authority update invalidates existing voting sessions, including their cached stages:
close and reopen a session before continuing. An active driver checks at dispatch boundaries;
already-submitted chain transactions cannot be recalled. Network, snapshot, root, and note-version
validation remains the voting library's responsibility.

Ledger signing uses the initializer's provider and checks the transaction's input pools before
issuing any signing commands. Any provider update invalidates existing Ledger signing sessions;
close and recreate them.

The SDK does not expose standalone transparent imports. Derived-pool authority never authorizes
standalone P2PKH keys or P2SH scripts.

## Balances

Both synchronizers refresh and publish balances after provider updates, including while stopped
and without a sync-status change. Updates during a summary read cause that read to be retried
before publication. If a fresh summary is unavailable, retained balances are conservatively shown
as watch-only until they can be reclassified.
Wipe closes refresh admission and drains in-flight reads before deleting files. Native summary
walks, including detached Slipstream refreshes, use read-only connections that cannot recreate
a deleted wallet.

`PoolBalance.watchOnlyValue` is included in `total()`. `uneconomicValue` is separate and excluded
from the economically relevant total, matching librustzcash. Locked funds remain in the total
but not in spendable value.

`AccountBalance.shieldedTotal()` remains shielded-only. `unshielded` and `awaitingResolution`
represent the non-script transparent total; `unshieldedBalance` is a breakdown of that same value,
not an additional balance. `scriptBalances` contains standalone P2SH funds separately.
`AccountBalance.total()` includes shielded funds, the transparent total, and each script exactly
once. Stale-tip masking moves spendable value into pending value without removing watch-only,
locked, or script funds.

During Slipstream recovery, its collapsed net has no reliable pool or authority breakdown.
It is displayed as watch-only until a normal wallet summary becomes available; it must not
advertise signing capability on the strength of that aggregate.
