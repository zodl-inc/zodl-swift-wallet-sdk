# Migrating from previous versions to _Unreleased_

## `proposeImmediateMigration` takes a source pool

`proposeImmediateMigration(accountUUID:sourcePool:)` is now the `Synchronizer` requirement.
`proposeImmediateMigration(accountUUID:)` stays as a protocol extension method that forwards
`.orchard`, so callers compile unchanged.

A conformer or test double that implements only the one-argument form still compiles, but that
method no longer satisfies a requirement. A call through `Synchronizer` (an `any Synchronizer`
value, or a generic constrained to `Synchronizer`) reaches the default
`proposeImmediateMigration(accountUUID:sourcePool:)` instead, and that default throws. The error is
not a `ZcashError`; its `localizedDescription` is
"Synchronizer.proposeImmediateMigration(accountUUID:sourcePool:) has no default implementation.
Override this member in your Synchronizer conformer to provide migration support." Implement the
two-argument form instead.

Before:

```swift
func proposeImmediateMigration(accountUUID: AccountUUID) async throws -> ImmediateMigrationProposal {
    // ...
}
```

After:

```swift
func proposeImmediateMigration(
    accountUUID: AccountUUID,
    sourcePool: MigrationSourcePool
) async throws -> ImmediateMigrationProposal {
    // ...
}
```

## Conformers of `Synchronizer`, `ClosureSynchronizer` and `CombineSynchronizer`

The three protocols gain the draft Quantum Safe API's `quantumSafeAvailability(accountUUID:)`,
`quantumSafeConditions(accountUUID:)`, `quantumSafeAddress(accountUUID:)`,
`quantumSafeMovableFunds(accountUUID:)`, `quantumSafeMoveFee(accountUUID:sources:)`,
`provisionQuantumSafeReceivers(accountUUID:seed:)`, `proposeQuantumSafeMove(accountUUID:sources:)` and
`submitQuantumSafeMove(_:spendingKey:)` (again with a completion or a publisher on the closure and
Combine protocols). Their default implementations, which throw or report not supported, are in that
group too, so a conformer declared in a file that imports the SDK plainly no longer conforms.

Before:

```swift
import ZODLSwiftWalletSDK

final class PreviewSynchronizer: Synchronizer {
    // ...
}
```

After:

```swift
@_spi(QuantumSafe) import ZODLSwiftWalletSDK

final class PreviewSynchronizer: Synchronizer {
    // ...
}
```

Nothing else changes: the conformer keeps the defaults unless it implements the members.
Callers of the SDK that do not conform to these protocols need no change, unless they `switch`
exhaustively over `ZcashError` or `ZcashErrorCode`: both gain thirty-two cases, listed in the next section,
and stop compiling until those cases are handled.

## `ZcashError` gained cases — custom network heights, ZIP 317 fees, single-use addresses and the draft Quantum Safe API

`ZcashError` and `ZcashErrorCode` have thirty-two new cases. An exhaustive `switch` over either type stops
compiling until they are handled.

Public API throws four of them:

- `customNetworkActivationOrder` (`ZINIT0007`): `prepare` of `SDKSynchronizer` and
  `SlipstreamSynchronizer`, and each throwing method of `OrchardMigration` built for that network, throw
  it when the Rust core refuses a custom network whose activation heights go backwards, an upgrade's
  height below an earlier upgrade's. Its message names no heights. See
  [Custom network heights activate in order](#custom-network-heights-activate-in-order).
- `rustZip317Fee` (`ZRUST0164`): `Zip317.marginalFee(networkType:targetHeight:)` and
  `Zip317.minimumFee(networkType:targetHeight:)` throw it when `targetHeight` is negative or above
  `UInt32.max`, or when the Rust layer does not know the network, for example `.regtest` before its
  parameters are registered.
- `rustGetSingleUseTransparentAddressGapLimitReached` (`ZRUST0180`):
  `Synchronizer.getSingleUseTransparentAddress(accountUUID:)` throws it when the account has reached
  its gap limit of single-use (swap) addresses, where it threw `rustGetSingleUseTransparentAddress`.
  A `catch` keyed on `rustGetSingleUseTransparentAddress` no longer sees this failure. It carries no
  payload. Tell the user to wait for earlier deposits to confirm, then try again: a paid address
  frees its place once its payment has 100 confirmations.

- `rustCreateToAddressQuantumSafeSeedRequired` (`ZRUST0202`): `createProposedTransactions(proposal:spendingKey:)`
  and the other seedless overloads throw it when the proposal spends Quantum Safe funds. It carries no payload.
  Create the transactions with the `seed:` overload instead. See
  [Sends may spend Quantum Safe funds, and creating them takes the seed](#sends-may-spend-quantum-safe-funds-and-creating-them-takes-the-seed).

The sync logs five of them when it fetches the history of the wallet's post-quantum receivers, and throws none:
`rustNotifyAddressChecked` (`ZRUST0204`), `rustStorePostQuantumHistory` (`ZRUST0205`),
`rustPostQuantumHistoryTransactionInvalid` (`ZRUST0206`),
`compactBlockProcessorPostQuantumHistoryReplyTooLarge` (`ZCBPEO0026`) and
`compactBlockProcessorPostQuantumHistoryTransactionTooLarge` (`ZCBPEO0027`).

Only `@_spi(QuantumSafe)` members throw the other twenty-three:

- `rustQuantumSafeConditions` (`ZRUST0181`): `quantumSafeMovableFunds(accountUUID:)` and
  `quantumSafeConditions(accountUUID:)` throw it when the wallet cannot read the account's Quantum
  Safe conditions, for example for an account it does not know.
- `quantumSafeNotSupported` (`ZQSAFE0001`): the protocol defaults of `quantumSafeMoveFee(accountUUID:sources:)`,
  `proposeQuantumSafeMove(accountUUID:sources:)`, `submitQuantumSafeMove(_:spendingKey:)`,
  `quantumSafeConditions(accountUUID:)`, `provisionQuantumSafeReceivers(accountUUID:seed:)` and
  `quantumSafeAddress(accountUUID:)` throw it, although the SDK's synchronizers price and build the move,
  read the conditions, store the receivers and return the address.
  `quantumSafeMovableFunds(accountUUID:)` throws it only where no move can happen: for an account not
  derived from the wallet's seed, which does not change, and before NU8 is active, including before
  the wallet knows the chain tip, which passes.
  Otherwise it returns the account's movable funds. `quantumSafeAvailability(accountUUID:)` throws
  neither case: it reports `.notSupported`.
- `provisionQuantumSafeReceivers(accountUUID:seed:)` throws the next five, none of which carries the
  seed or any part of it:
  - `rustProvisionQuantumSafeReceiversAccountNotFound` (`ZRUST0182`) for an account the wallet does not
    know.
  - `rustProvisionQuantumSafeReceiversNotSeedAccount` (`ZRUST0183`) for an account not derived from a
    seed (Ledger, Keystone, view-only), which has no post-quantum receivers to set up.
  - `rustProvisionQuantumSafeReceiversSeedMismatch` (`ZRUST0184`) when the seed is not the one the
    account was derived from. Nothing is derived or stored: ask for the account's own seed and try again.
  - `rustProvisionQuantumSafeReceiversDerivationRefused` (`ZRUST0185`) when the account still has no receiver
    with a registered key after librustzcash's setup.
  - `rustProvisionQuantumSafeReceivers` (`ZRUST0186`), with a redacted message, when the wallet cannot be
    read or librustzcash fails to set up the receivers. A call that fails while librustzcash sets them up
    stores none of them.
- `quantumSafeAddress(accountUUID:)` returns the account's post-quantum address, the same one on every call
  once it is issued, whether or not it has been paid. The sync finds payments to this address only from a light
  wallet server that supports post-quantum transparent addresses. Through one reached directly over Tor it finds
  them through their history; only its UTXO refresh asks nothing there. Payments it has not found do not appear
  in balances or history. The address is issued on
  mainnet too, and `quantumSafeAvailability(accountUUID:)` reports `.available` there once NU8 is active:
  gate its display on that. It throws the next five, none of which carries the address or the account:
  - `rustQuantumSafeAddressAccountNotFound` (`ZRUST0187`) for an account the wallet does not know.
  - `rustQuantumSafeAddressScanRequired` (`ZRUST0188`) when the wallet does not know the chain tip yet, as
    before its first sync. Sync, then try again.
  - `rustQuantumSafeAddressReceiversNotProvisioned` (`ZRUST0189`) when the account's post-quantum receivers
    are not set up. Call `provisionQuantumSafeReceivers(accountUUID:seed:)` with the account's seed, then try
    again.
  - `rustQuantumSafeAddressWindowFull` (`ZRUST0190`) when every post-quantum receiver of the account's issue
    window is already used, so the wallet has none left to issue. This can happen only before the account's
    address is issued; once one is issued, every call returns that same address.
  - `rustQuantumSafeAddress` (`ZRUST0191`), with a redacted message, when the wallet cannot be read or
    written.

- `proposeQuantumSafeMove(accountUUID:sources:)` throws the next ten, and `quantumSafeMoveFee(accountUUID:sources:)`
  all but `rustQuantumSafeMovePaymentBelowDustThreshold` (the fee is quoted even when the move would pay only the
  fee or a dust payment), none of which carries an amount, a source or the account:
  - `rustQuantumSafeMoveNoReceiver` (`ZRUST0194`): call `provisionQuantumSafeReceivers(accountUUID:seed:)`
    with the account's seed, then try again.
  - `rustQuantumSafeMoveNoIronwoodReceiver` (`ZRUST0195`): the move leaves change and the account has no
    Ironwood receiver to return it to.
  - `rustQuantumSafeMovePaymentBelowDustThreshold` (`ZRUST0196`): what arrives after the fee is below the
    smallest amount a post-quantum output can carry. Choose more.
  - `rustQuantumSafeMoveInsufficientSource` (`ZRUST0197`): a shielded source cannot give the amount asked
    for, or holds notes that are not spendable yet.
  - `rustQuantumSafeMoveExactLegacyUnsupported` (`ZRUST0198`): transparent funds can only move in full.
  - `rustQuantumSafeMoveShieldingIncomplete` (`ZRUST0199`): the move would leave transparent funds behind
    that are worth moving.
  - `rustQuantumSafeMoveIncompatibleTxVersion` (`ZRUST0200`): NU8 is not active at the next block.
  - `rustQuantumSafeMove` (`ZRUST0201`), with a redacted message, for any other failure.
  - `quantumSafeMoveDuplicateSource` (`ZQSAFE0003`): the sources name one shielded pool twice. Give each
    pool one source.
  - `quantumSafeMoveInvalidAmount` (`ZQSAFE0004`): an exact amount is below zero.
- `submitQuantumSafeMove(_:spendingKey:)` throws `quantumSafeMoveProposalNotSubmittable` (`ZQSAFE0002`)
  for a `QuantumSafeMoveProposal` made with its public initializer. Propose the move again and submit
  what `proposeQuantumSafeMove(accountUUID:sources:)` returns.

The payload of `rustZip317Fee` describes the failure and never contains a key or a seed.
Cases the rust layer reports itself keep their own codes: an insufficient balance is still
`rustProposalInsufficientFunds`, and a wallet still catching up is still `rustProposalScanRequired`.

```swift
case .customNetworkActivationOrder:
    // The custom network's activation heights go backwards: fix them to match the node's.
    break
case .rustZip317Fee:
    // The fee could not be computed for this network and height: report it.
    break
case .rustGetSingleUseTransparentAddressGapLimitReached:
    // Every single-use address is in use: ask the user to wait for earlier deposits to confirm.
    break
case .rustQuantumSafeConditions:
    // The wallet could not be read for this account: report it.
    break
case .quantumSafeNotSupported:
    // Quantum Safe is not available in this SDK yet: keep the feature hidden.
    break
case .rustProvisionQuantumSafeReceiversSeedMismatch:
    // Not this account's seed: ask for the right one and try again.
    break
case .rustProvisionQuantumSafeReceiversAccountNotFound,
     .rustProvisionQuantumSafeReceiversNotSeedAccount,
     .rustProvisionQuantumSafeReceiversDerivationRefused:
    // This account cannot have post-quantum receivers here: keep the feature hidden for it.
    break
case .rustProvisionQuantumSafeReceivers:
    // The wallet could not be read or written: report it.
    break
case .rustQuantumSafeAddressReceiversNotProvisioned:
    // Set up the account's post-quantum receivers from its seed, then ask again.
    break
case .rustQuantumSafeAddressScanRequired:
    // Not now: sync, then ask again.
    break
case .rustQuantumSafeAddressWindowFull:
    // The account has no post-quantum receiver left to issue: show no address.
    break
case .rustQuantumSafeAddressAccountNotFound, .rustQuantumSafeAddress:
    // The account is unknown or the wallet could not be read or written: report it.
    break
```

## `QuantumSafeMoveProposal` equality covers the proposal

`QuantumSafeMoveProposal`'s `==` compares four fields: the three amounts and the proposal the SDK built,
which only `proposeQuantumSafeMove(accountUUID:sources:)` sets. A proposal made with the public initializer
has none, so it is not equal to the proposal the SDK returned, even with the same amounts, and
`submitQuantumSafeMove(_:spendingKey:)` throws `ZcashError.quantumSafeMoveProposalNotSubmittable` for it.

Before:

```swift
let move = QuantumSafeMoveProposal(amountsBySource: amounts, networkFee: fee, amountReceived: received)
try await synchronizer.submitQuantumSafeMove(move, spendingKey: key) // threw quantumSafeNotSupported
```

After:

```swift
let move = try await synchronizer.proposeQuantumSafeMove(accountUUID: accountUUID, sources: sources)
let results = try await synchronizer.submitQuantumSafeMove(move, spendingKey: key)
```

## `QuantumSafeConditions` has no network condition, and Quantum Safe is offered on mainnet

`QuantumSafeConditions` (SPI group `QuantumSafe`) has two conditions, `isSeedAccount` and `isUpgradeActive`.
`isNetworkSupported` is gone, and so is the third argument of the public initializer:
`init(isSeedAccount:isUpgradeActive:)`. `allHold` is `isSeedAccount && isUpgradeActive`. A call that passes
`isNetworkSupported:`, or a read of the property, does not compile.

Quantum Safe is offered on mainnet once NU8 activates there, at height 3,685,000:
`quantumSafeAvailability(accountUUID:)` returns `.available` for a seed-derived account from a chain tip of
3,684,999, and `quantumSafeMovableFunds(accountUUID:)` no longer throws `ZcashError.quantumSafeNotSupported`
for the network. An app that must keep Quantum Safe hidden on mainnet gates it on the network itself.

Before:

```swift
let conditions = QuantumSafeConditions(isSeedAccount: true, isUpgradeActive: true, isNetworkSupported: true)
let offered = conditions.isSeedAccount && conditions.isUpgradeActive && conditions.isNetworkSupported
```

After:

```swift
let conditions = QuantumSafeConditions(isSeedAccount: true, isUpgradeActive: true)
let offered = conditions.allHold
```

## Sends may spend Quantum Safe funds, and creating them takes the seed

`proposeTransfer(accountUUID:recipient:amount:memo:)`, `proposefulfillingPaymentURI(_:accountUUID:)` and their
`sizeBound:` variants now fall back to the account's Quantum Safe funds when its shielded funds do not cover the
payment. `proposeSendMax` still never spends them. A proposal that spends Quantum Safe funds can only be turned
into transactions with the wallet's seed, which signs those inputs. The seedless overloads of
`createProposedTransactions` throw the new `ZcashError.rustCreateToAddressQuantumSafeSeedRequired` (`ZRUST0202`)
for such a proposal before anything is stored; a proposal that spends none is created as before.

Two things change:

- `Synchronizer` gains one requirement,
  `createProposedTransactions(proposal:spendingKey:ovkPolicy:sizeBound:seed:)`, with `seed: WalletSeed`, and the
  two conveniences `createProposedTransactions(proposal:spendingKey:seed:)` (`.sender`, `.consensus`) and
  `createProposedTransactions(proposal:spendingKey:ovkPolicy:seed:)` (`.consensus`).
  `ClosureSynchronizer` gains `createProposedTransactions(proposal:spendingKey:sizeBound:seed:completion:)`,
  `CombineSynchronizer` gains `createProposedTransactions(proposal:spendingKey:sizeBound:seed:)`, each with a
  convenience without `sizeBound:`. The requirements have no default, so a conformer or test double of
  `Synchronizer`, `ClosureSynchronizer` or `CombineSynchronizer` stops compiling until it provides them.
  `Broadcaster` gains the same overload as `createProposedTransactions(proposal:spendingKey:ovkPolicy:sizeBound:seed:)`
  with a default that throws, so its conformers keep compiling.
- An app that sends to a recipient, or fulfils a payment URI, passes the seed when it creates the transactions.

Before:

```swift
let proposal = try await synchronizer.proposeTransfer(accountUUID: accountUUID, recipient: recipient, amount: amount, memo: nil)
let results = try await synchronizer.createProposedTransactions(proposal: proposal, spendingKey: key)
```

After:

```swift
let proposal = try await synchronizer.proposeTransfer(accountUUID: accountUUID, recipient: recipient, amount: amount, memo: nil)
let results = try await synchronizer.createProposedTransactions(proposal: proposal, spendingKey: key, seed: seed)
```

## `RustErrorKind` gained cases — `gapLimitReached` and the post-quantum receiver and address refusals

`RustErrorKind`, the type of `RedactedRustError.kind`, has fifteen new cases:

- `gapLimitReached` (24): the account has reached its gap limit of single-use transparent addresses.
  `getSingleUseTransparentAddress(accountUUID:)` throws
  `ZcashError.rustGetSingleUseTransparentAddressGapLimitReached` (`ZRUST0180`) for it.
- `quantumSafeAccountNotSeedDerived` (25), `quantumSafeSeedMismatch` (26) and
  `quantumSafeDerivationRefused` (27): `provisionQuantumSafeReceivers(accountUUID:seed:)` refused the
  account or the seed, or the account still had no receiver with a registered key after librustzcash's
  setup. It throws `rustProvisionQuantumSafeReceiversNotSeedAccount`
  (`ZRUST0183`), `rustProvisionQuantumSafeReceiversSeedMismatch` (`ZRUST0184`) and
  `rustProvisionQuantumSafeReceiversDerivationRefused` (`ZRUST0185`) for them.
- `quantumSafeReceiversNotProvisioned` (28) and `quantumSafeAddressWindowFull` (29):
  `quantumSafeAddress(accountUUID:)` found no stored post-quantum receiver of the account left to issue, or
  every one of its issue window already used. It throws `rustQuantumSafeAddressReceiversNotProvisioned`
  (`ZRUST0189`) and `rustQuantumSafeAddressWindowFull` (`ZRUST0190`) for them.
- `pqTransferNoReceiver` (30), `pqTransferNoIronwoodReceiver` (31), `pqPaymentBelowDustThreshold` (32),
  `pqTransferInsufficientSource` (33), `pqTransferExactLegacyUnsupported` (34), `shieldingIncomplete` (35)
  and `incompatibleTxVersion` (36): `proposeQuantumSafeMove(accountUUID:sources:)` refused the move, and
  `quantumSafeMoveFee(accountUUID:sources:)` too except for `pqPaymentBelowDustThreshold`. They throw `rustQuantumSafeMoveNoReceiver`
  (`ZRUST0194`) to `rustQuantumSafeMoveIncompatibleTxVersion` (`ZRUST0200`) for them, in that order.
- `quantumSafeSeedRequired` (37): the transaction spends Quantum Safe funds and the call passed no seed. The
  seedless `createProposedTransactions` overloads throw `rustCreateToAddressQuantumSafeSeedRequired`
  (`ZRUST0202`) for it.
- `pqHistoryTransactionInvalid` (38): a transaction of a light wallet server's reply to a post-quantum history
  request cannot be parsed, or is longer than the largest block. The sync logs
  `rustPostQuantumHistoryTransactionInvalid` (`ZRUST0206`) for it and throws nothing.

The SDK does not hand any of them out in a `RedactedRustError` today. An exhaustive `switch` over
`RustErrorKind` stops compiling until the new cases are handled. Treat `gapLimitReached` as "wait for
earlier deposits to confirm, then try again", `quantumSafeReceiversNotProvisioned` as "set up the account's
post-quantum receivers first",
`quantumSafeAddressWindowFull` as "no post-quantum address to show", `quantumSafeSeedMismatch` as "ask for
the account's own seed and try again", `quantumSafeAccountNotSeedDerived` and `quantumSafeDerivationRefused` as
"this account cannot have post-quantum receivers here", not as a bad request, and `pqHistoryTransactionInvalid`
as a fault of the server's reply, not of the app's request.

```swift
// Before: exhaustive over the cases the last release had.
switch error.kind {
case .proposalInvalid:
    showAsBadRequest(error.message)
// ... the rest of RustErrorKind's cases
}

// After: the new cases are "wait, then try again", "set up first", "no address to show", "ask for the
// account's own seed" and "no post-quantum receivers here".
switch error.kind {
case .proposalInvalid:
    showAsBadRequest(error.message)
case .gapLimitReached:
    waitForEarlierDepositsThenRetry()
case .quantumSafeReceiversNotProvisioned:
    setUpQuantumSafeReceiversThenRetry()
case .quantumSafeAddressWindowFull:
    showNoQuantumSafeAddress()
case .quantumSafeSeedMismatch:
    askForTheAccountsOwnSeedThenRetry()
case .quantumSafeAccountNotSeedDerived, .quantumSafeDerivationRefused:
    hideQuantumSafeForThisAccount()
// ... the rest of RustErrorKind's cases
}
```

## `ZcashError.rustProposalShieldedActionLimitExceeded` — a transaction over a ZIP 218 action limit

A transaction that exceeds a shielded action limit of ZIP 218 cannot be included in any block. It used to
reach the wallet as the call site's own case (`rustProposeTransfer`, `rustCreateToAddress`,
`rustCreatePCZTFromProposal` and the like) with an unclassified, redacted message. It is now
`ZcashError.rustProposalShieldedActionLimitExceeded` (`ZRUST0207`, no payload), and the redacted report of those failures
now carries kind `shieldedActionLimitExceeded` (39).

It is thrown when a transfer, a send-max or a Quantum Safe move is proposed, so `proposeTransfer`,
`proposeSendMax` and `proposeQuantumSafeMove` (and the fee quote of the move) refuse a transaction over the limits
instead of returning a proposal. The limits apply where NU7 is active at the height the transaction targets; before
NU7 a proposal is not refused for them. It is thrown again when a proposal is turned into transactions or into a
PCZT. The shielding proposals keep throwing their own case for it.

Before:

```swift
do {
    _ = try await synchronizer.proposeTransfer(accountUUID: account, recipient: recipient, amount: amount, memo: nil)
} catch ZcashError.rustProposeTransfer {
    // Could be anything, including a transaction over the limits.
}
```

After:

```swift
do {
    _ = try await synchronizer.proposeTransfer(accountUUID: account, recipient: recipient, amount: amount, memo: nil)
} catch ZcashError.rustProposalShieldedActionLimitExceeded {
    // Pay in several smaller transactions, or consolidate small notes first.
}
```

An exhaustive `switch` over `ZcashError`, `ZcashErrorCode` or `RustErrorKind` stops compiling until the new case
is handled.

## Proposals are held to the relay limit of ZIP 273

Every proposal is refused when its transaction would exceed 320,000 bytes, the default relay limit of ZIP 273
and the largest transaction nodes relay; only the size of a block, 2,000,000 bytes, held it before. A
transaction that spends more than about 100 Orchard notes is over the limit. `proposeTransfer`,
`proposefulfillingPaymentURI`, `proposeSendMax`, `proposeQuantumSafeMove(accountUUID:sources:)`,
`quantumSafeMoveFee(accountUUID:sources:)` and `proposeImmediateMigration(accountUUID:)` throw
`ZcashError.rustProposalTransactionTooLarge` (`ZRUST0174`) for it. The first five threw that case for a
transaction too large for a block; `proposeImmediateMigration(accountUUID:)` threw `rustProposeSendMaxTransfer`
(`ZRUST0129`) for a sweep too large for a block, and now throws `rustProposalTransactionTooLarge` for any sweep
over the relay limit. `proposeOrchardToIronwoodMigration(accountUUID:)` throws
`rustProposeOrchardToIronwoodMigration`. `proposeShielding` is effectively unaffected: it spends transparent
inputs only up to a tenth of a block, which stays under the relay limit, so only a shielding of many unusually
large P2SH inputs can exceed it, and then it throws `rustShieldFunds` as before.

No call changes. A wallet that handles `rustProposalTransactionTooLarge` already handles the new refusals of
the first five calls. A wallet that offers `proposeMigrationTransfers(accountUUID:)` when
`proposeImmediateMigration(accountUUID:)` throws `rustProposeSendMaxTransfer` for a sweep that is too large
must catch `rustProposalTransactionTooLarge` instead.

Before:

```swift
// A Send Max over 150 Orchard notes was proposed, and nodes would not relay its transaction.
let proposal = try await synchronizer.proposeSendMax(
    accountUUID: account,
    recipient: recipient,
    memo: nil,
    mode: .maxSpendable
)
```

After:

```swift
do {
    _ = try await synchronizer.proposeSendMax(
        accountUUID: account,
        recipient: recipient,
        memo: nil,
        mode: .maxSpendable
    )
} catch ZcashError.rustProposalTransactionTooLarge {
    // Send less, which spends fewer notes.
}
```

## `UnifiedAddress.ReceiverTypecodes.postQuantumTransparent`

`UnifiedAddress.ReceiverTypecodes` has a new case for the receiver typecode `0x04`. Before, that
typecode was reported as `.unknown(4)`; now it is `.postQuantumTransparent`.

Before:

```swift
switch receiver {
case .p2pkh, .p2sh, .sapling, .orchard:
    handleKnownReceiver(receiver)
case .unknown(let typecode):
    handleUnknownReceiver(typecode)
}
```

After:

```swift
switch receiver {
case .p2pkh, .p2sh, .sapling, .orchard:
    handleKnownReceiver(receiver)
case .postQuantumTransparent:
    handlePostQuantumTransparentReceiver()
case .unknown(let typecode):
    handleUnknownReceiver(typecode)
}
```

Add the `.postQuantumTransparent` case to every exhaustive `switch`. A `switch` with a `default`
case compiles unchanged, but must handle `.postQuantumTransparent` explicitly if it treated `.unknown(4)`
in a special way.

## Unified addresses and viewing keys with a post-quantum item are checked under ZIP 273

An item of typecode `0x04` in a unified address, UIVK, UFVK or payment URI was accepted as an
unknown item. It is now decoded under the rules of ZIP 273, so a string that breaks them is refused
where it was accepted before: a unified address or UIVK that holds the item beside a P2PKH, P2SH or
Sapling item, a UIVK at ZIP 316 Revision 0, a Revision 0 unified address that holds the item without an
Orchard item, a Revision 2 unified address that holds it under the `zu`
prefix, a malformed `0x04` item, and any UFVK that holds it. Code that stored such a string, in an
address book or as an imported key, finds that it no longer validates.

Before:

```swift
// A stored address that holds a 0x04 item beside a P2PKH receiver.
let address = try UnifiedAddress(encoding: storedAddress, network: .mainnet)
```

After:

```swift
do {
    let address = try UnifiedAddress(encoding: storedAddress, network: .mainnet)
    // Use the address as before.
} catch ZcashError.unifiedAddressInvalidInput {
    // The address breaks the rules of ZIP 273: ask the recipient for a new one.
}
```

The same applies to `Recipient(_:network:)` (`ZcashError.recipientInvalidInput`),
`UnifiedIncomingViewingKey(encoding:network:)` (`ZcashError.unifiedIncomingViewingKeyInvalidInput`),
`UnifiedFullViewingKey(encoding:network:)` (`ZcashError.unifiedFullViewingKeyInvalidInput`),
`DerivationTool.deriveUnifiedAddressFrom(ufvk:)` (`ZcashError.rustDeriveAddressFromUfvk`),
`importAccount(ufvk:seedFingerprint:zip32AccountIndex:purpose:name:keySource:birthday:)`
(`ZcashError.rustImportAccountUfvk`), and `proposefulfillingPaymentURI(_:accountUUID:)` and
`proposefulfillingPaymentURI(_:accountUUID:sizeBound:)` (`ZcashError.rustProposeTransferFromURI`
with kind `.invalidPaymentRequest`). The `isValid…` checks of `DerivationTool` return `false`, and
`DerivationTool.getAddressMetadata(_:)` returns `nil`.
`getTransactionOutputs(for:)` and `getRecipients(for:)` return no entries for a stored transaction
that paid such an address, so history code must not assume that a sent transaction has outputs.
A wallet database written by an earlier release that holds an account imported with a UFVK that
holds a `0x04` item, or with a UFVK whose P2SH viewing key item (ZIP 48) holds the same public key
twice, fails its first open: `prepare(with:walletBirthday:name:keySource:)` throws
`ZcashError.rustInitDataDb`, so handle that error rather than treat the wallet as prepared.

## A payment to a post-quantum-only unified address fails with new kinds

A unified address whose only receiver is post-quantum transparent (typecode `0x04`) counts as
transparent-only. Through `proposeTransfer(accountUUID:recipient:amount:memo:)` and the other
methods named below, a payment of zero zatoshis to it fails with kind `.invalidAmount`, before any
note is selected, and before NU8 a payment of any other amount, with no memo, fails with kind
`.noSupportedReceivers`, as one to any address with no receiver the wallet can pay. Both used to
fail with kind `.noteSelectionFailed`. Once NU8 is active, a payment of any other amount is proposed as
a version 7 transaction, and an amount below the smallest a post-quantum output may carry fails
with kind `.invalidAmount`.

`proposeSendMax(accountUUID:recipient:memo:mode:)` and its `sizeBound:` variant still throw
`ZcashError.rustProposalUnsupportedAddress` for such an address before NU8, as before. Once NU8 is
active they propose a version 7 transaction, and a balance below the smallest a post-quantum output
may carry fails with kind `.invalidAmount` in `ZcashError.rustProposeSendMaxTransfer`.

Before:

```swift
do {
    let proposal = try await synchronizer.proposeTransfer(
        accountUUID: account,
        recipient: recipient,
        amount: amount,
        memo: nil
    )
} catch ZcashError.rustProposeTransfer(let report) where report.kind == .noteSelectionFailed {
    showRecipientNotSupported()
}
```

After:

```swift
do {
    let proposal = try await synchronizer.proposeTransfer(
        accountUUID: account,
        recipient: recipient,
        amount: amount,
        memo: nil
    )
} catch ZcashError.rustProposeTransfer(let report) where report.kind == .noSupportedReceivers {
    showRecipientNotSupported()
} catch ZcashError.rustProposeTransfer(let report) where report.kind == .invalidAmount {
    // A zero amount, and from NU8 an amount below the smallest a post-quantum output may carry.
    showAmountNotAllowedForRecipient()
} catch ZcashError.rustProposalTransparentMemo {
    showMemoNotAllowedForRecipient()
}
```

`proposeTransfer(accountUUID:recipient:amount:memo:sizeBound:)` (`ZcashError.rustProposeTransfer`),
`proposefulfillingPaymentURI(_:accountUUID:)` and
`proposefulfillingPaymentURI(_:accountUUID:sizeBound:)`
(`ZcashError.rustProposeTransferFromURI`) change the same way.

## A memo to a recipient paid only through a transparent output fails with `rustProposalTransparentMemo`

A memo can ride only in a shielded output. Where the recipient is paid only through a transparent
output, the call now throws `ZcashError.rustProposalTransparentMemo`:

| Call | Transparent or TEX address | Post-quantum-only unified address |
|---|---|---|
| `proposeTransfer(...)` and `proposeSendMax(...)`, every `sizeBound:` variant, on `SDKSynchronizer` and `SlipstreamSynchronizer` | `ZcashError.synchronizerSendMemoToTransparentAddress`, as before | `ZcashError.rustProposalTransparentMemo` |
| `proposefulfillingPaymentURI(...)` | `ZcashError.rustProposalTransparentMemo` | `ZcashError.rustProposalTransparentMemo` |

For a payment URI to a transparent or TEX address the call threw
`ZcashError.rustProposeTransferFromURI` with kind `.invalidPaymentRequest`. For a transfer to a
post-quantum-only address it threw `ZcashError.rustProposeTransfer` or
`ZcashError.rustProposeSendMaxTransfer`.

Before:

```swift
do {
    let proposal = try await synchronizer.proposefulfillingPaymentURI(uri, accountUUID: account)
} catch ZcashError.rustProposeTransferFromURI(let report) where report.kind == .invalidPaymentRequest {
    showMemoNotAllowedForRecipient()
}
```

After:

```swift
do {
    let proposal = try await synchronizer.proposefulfillingPaymentURI(uri, accountUUID: account)
} catch ZcashError.rustProposalTransparentMemo {
    showMemoNotAllowedForRecipient()
}
```

Keep matching `ZcashError.synchronizerSendMemoToTransparentAddress` for a transfer to a transparent
or TEX address, and add `ZcashError.rustProposalTransparentMemo` for a post-quantum-only one.

## From NU8, regtest and custom networks refuse a transaction that moves value into the Sapling pool

SDK 8.2.1 already enforces ZIP 219 on mainnet and testnet: from NU8 activation, creating a
transaction whose Sapling outputs are worth more than its Sapling spends fails with
`ZcashError.rustCreateToAddress` of kind `.builderFailed`, although the proposal succeeds. This
release applies the same rule to a network from `ZcashNetworkBuilder.regtest(activationHeights:)` or
`ZcashNetworkBuilder.custom(base:activationHeights:)` when `NetworkActivationHeights.nu8` is set.
Mainnet and testnet need no change.

Before, on such a network, a payment to a Sapling address funded from Orchard or transparent funds
was built and submitted at or above the `nu8` height:

```swift
let results = try await synchronizer.createProposedTransactions(
    proposal: proposal,
    spendingKey: spendingKey
)
```

After, the same call throws, as it does on mainnet and testnet since 8.2.1:

```swift
do {
    let results = try await synchronizer.createProposedTransactions(
        proposal: proposal,
        spendingKey: spendingKey
    )
    // Read the results as before.
} catch ZcashError.rustCreateToAddress(let report) where report.kind == .builderFailed {
    // From NU8 a Sapling address cannot be paid from Orchard or transparent funds: ask the
    // recipient for a unified address.
}
```

`createPCZTFromProposal(accountUUID:proposal:)` and
`createPCZTFromProposal(accountUUID:proposal:sizeBound:)` throw
`ZcashError.rustCreatePCZTFromProposal` in the same case. A test that pays a Sapling address on a
regtest or custom network with `nu8` set needs a unified address, or a Sapling-funded payment, as on
mainnet.

## Ledger signing with sibling accounts

`Synchronizer`'s Ledger signing requirement gained a `siblingAccounts` parameter. Callers need no
change. A type conforming to `Synchronizer` (a mock, a wrapper) implements the new signature:

```swift
// Before
func signPCZTWithLedger(
    pczt: Pczt, accountUUID: AccountUUID, binding: LedgerAccountBinding,
    transport: LedgerAPDUTransport, progress: (@Sendable (LedgerSigningProgress) -> Void)?
) async throws -> Pczt

// After
func signPCZTWithLedger(
    pczt: Pczt, accountUUID: AccountUUID, binding: LedgerAccountBinding,
    siblingAccounts: [LedgerSiblingAccount],
    transport: LedgerAPDUTransport, progress: (@Sendable (LedgerSigningProgress) -> Void)?
) async throws -> Pczt
```

To have the device show payments between accounts of one Ledger as accounts, pass the wallet's other
accounts paired with the same device:

```swift
let siblings = ledgerAccounts
    .filter { $0.binding.deviceIdentity == binding.deviceIdentity }
    .map { LedgerSiblingAccount(accountUUID: $0.uuid, binding: $0.binding) }
let signed = try await synchronizer.signPCZTWithLedger(
    pczt: pczt, accountUUID: account, binding: binding,
    siblingAccounts: siblings, transport: transport, progress: nil
)
```

## Ledger pairing and signing need Zcash app 3.12.0

`LedgerDevice.pairAccount(zip32AccountIndex:)` and `Synchronizer.signPCZTWithLedger` throw
`ZcashError.ledgerAppTooOld` for a Zcash app before 3.12.0, which they used to accept from 3.6.0.
Nothing is exported or sent. Show the user how to update the app, and let them retry:

```swift
do {
    let pairing = try await ledger.pairAccount(zip32AccountIndex: index)
    // ...
} catch ZcashError.ledgerAppTooOld {
    // "Update the Zcash app on your Ledger in Ledger Live", then retry.
}
```

To warn before pairing, read `LedgerDevice.appVersion()` and check `supportsPczt`. A stored
`LedgerAppVersion` keeps the answer of the SDK that encoded it; read the version from the device
again.

## Ledger signing refusals

`Synchronizer.signPCZTWithLedger` reports two refusals that were `ledgerTransactionNotSignable` or
unknown before. Handle them where you switch over `ZcashError`:

```swift
switch error {
case .ledgerUserAddressRefused:
    // The address recorded for a payment does not contain the receiver it pays: rebuild the
    // transaction. Retrying the same PCZT fails the same way.
case .ledgerOutputNotReviewable:
    // The transaction pays more other accounts of the device than the Zcash app accepts in one
    // transaction (4). Nothing was sent, and retrying the same transaction fails the same way, so it
    // is not restartable. Updating the app does not help: split it into transactions that each pay
    // at most 4 other accounts of the device.
default:
    ...
}
```

## Custom network heights activate in order

Network upgrades activate in order on a network from `ZcashNetworkBuilder.regtest(activationHeights:)`
or `ZcashNetworkBuilder.custom(base:activationHeights:)`. A `nil` height in
`NetworkActivationHeights` meant that the upgrade never activates. Now it means the upgrade has no
height of its own: it activates together with the next upgrade that has a height, and never when no
later upgrade has one. Sapling follows the same rule: with `sapling` `nil` it activates with the next
upgrade that has a height, and the network starts at that height, where it started at 1. Heights
that go backwards, an upgrade's height below an earlier upgrade's, are not registered, and a network
registered earlier in the process stays in effect: `prepare` of `SDKSynchronizer` and
`SlipstreamSynchronizer` and the throwing methods of `OrchardMigration` throw
`ZcashError.customNetworkActivationOrder`.

Before:

```swift
// NU7 never activated, while NU8 activated at 1,000.
let heights = NetworkActivationHeights(
    overwinter: 1, sapling: 1, blossom: 1, heartwood: 1, canopy: 1,
    nu5: 1, nu6: 1, nu6_1: 1, nu6_2: 1, nu6_3: 1, nu8: 1_000
)
```

After:

```swift
// NU7 activates with NU8 at 1,000. Give NU7 a height to activate it earlier: no network activates
// NU8 without NU7.
let heights = NetworkActivationHeights(
    overwinter: 1, sapling: 1, blossom: 1, heartwood: 1, canopy: 1,
    nu5: 1, nu6: 1, nu6_1: 1, nu6_2: 1, nu6_3: 1, nu7: 1_000, nu8: 1_000
)
```

Mirror the `nuparams` of the node you connect to, which activates its upgrades in the same order.

## ARM64-only platform support

The FFI XCFramework previously included x86_64 macOS and iOS simulator binaries. It now
contains only `ios-arm64`, `ios-arm64-simulator`, and `macos-arm64`. Intel Macs and x86_64
simulator destinations cannot build or run the SDK. Move development and CI to Apple Silicon
and select an ARM64 simulator destination. The minimum OS versions remain macOS 14 and iOS 16.
Reinitialize existing local FFI installations to remove the old universal slices.
For generic macOS or iOS Simulator destinations, add `ARCHS=arm64` to `xcodebuild`
build and archive commands. An Apple Silicon host alone may still request x86_64 for a
generic destination. Keep `-skipMacroValidation` and an explicit `-derivedDataPath`
outside the Xcode app's DerivedData directory on these commands.

## TLS: the process-wide rustls provider offers the post-quantum key exchange

The SDK now installs the Slipstream engine's rustls crypto provider (aws-lc-rs, X25519MLKEM768 offered first)
as the process-wide default when the Rust layer initializes, and again before it creates a Tor client or opens a
voting session, so that whichever starts first, the default is the same. Before, the Tor client installed ring.
Nothing to change for most apps:

- An app that installs a rustls provider of its own (from another Rust library in the same process) before the
  SDK initializes keeps it; the engine's OHTTP and lightwalletd connections still offer X25519MLKEM768, since the
  engine passes its provider to them explicitly. The TLS clients that use the default (Arti's TLS to Tor relays,
  `zcash_client_backend`'s Tor HTTP client) follow that provider.
- Arti's ClientHello to Tor relays now carries an X25519MLKEM768 key share, so it differs from the one the SDK sent
  before.
- With two rustls providers linked, rustls no longer picks a default by itself: Rust code in the same process that
  builds a TLS client from the default before the SDK initializes panics. Initialize the SDK first.
- Each XCFramework slice grows (about 1.5 MB or more): aws-lc is linked next to ring, which the Tor support of
  `zcash_client_backend` still needs.
- A build of the XCFramework outside the SDK's scripts must keep `IPHONEOS_DEPLOYMENT_TARGET` set for the iOS
  slices (16.0). Without it aws-lc is compiled for another minimum and the link fails with an undefined
  `___chkstk_darwin`.

## OHTTP version 2 envelope in the sync engine

The version 2 settings of `OHTTPConfiguration` now reach the Slipstream engine too, which reads the version 2
envelope through the SDK's own verifier of the network (one verification budget and one anti-rollback state per
network for both).

- Call `OHTTPEndpoints.configure(_:)` before the first sync. The engine gets the settings once `configure(_:)`
  accepted the whole configuration (and again before each sync start or voting session). A sync session that is
  running when the settings change keeps the ones it started with; the next session uses the new ones.
- The engine keeps the verifier it got for the process. Once `configure(_:)` accepted a network's version 2
  keys, it refuses any configuration with other post-quantum settings for that network (other keys, floor, minimum
  generation or state directory) or without them, `nil` included (OHTTP off), with
  `ZcashError.ohttpConfigurationInvalid` naming `signing_pubkey_v2_ed25519`, and the configuration in force stays.
  Turn version 2 off, or change its keys, by shipping a release with the new settings (the change applies after a
  restart); a planned key rotation uses the successor pair (`signingPublicKeyV2Ed25519Next` /
  `signingPublicKeyPQNext`), carried ahead of time. An app that reconfigures from a remote configuration while
  running gets the whole new configuration refused when a post-quantum value of such a network differs (relay or
  gateway changes included): keep the configuration in force and apply the new one at the next launch. The relay
  weights key (`relayWeightsPublicKeyPQ`) may change. Tests that turn
  version 2 on cannot turn it off again in the same process.
- `clearSenderPool()` also empties the engine's pool; a sync that is running refills it as it seals, so clear it
  after the sync stopped when the app goes to the background.
- `ZcashError` and `ZcashErrorCode` have two new cases. An exhaustive `switch` over either stops compiling until
  they are handled:
  - `rustSlipstreamOhttpEnvelopeStateFailed(_:)` (`ZRUST0192`): the sync failed because the network's version 2
    anti-rollback state cannot be read, or its storage fails. Its `OHTTPEnvelopeV2StateStatus` says what the check found.
  - `rustOhttpEnvelopeV2StateReset(_:)` (`ZRUST0193`): `OHTTPEndpoints.resetEnvelopeV2State(for:)` removed
    nothing (or, after removing the state, the engine refused the verifier again: the message says which).

The status is read from the shared state when the sync fails, so the attribution is by the state, not by the
engine's error: any failed pass while the state fails is reported as the state's failure. A write failure only the
engine met is reported as `rustSlipstreamSyncFailed`.

A state that cannot be read (damaged) or that holds the other network's state (a misplaced file, which the reset
does not touch) blocks every key fetch of the network, the SDK's and
the engine's, until the app repairs it. A state whose storage fails (protected data before the first unlock, a full
disk) repairs itself once the storage works again.

```swift
case .rustSlipstreamOhttpEnvelopeStateFailed(let status):
    if status.isRepairedByReset {
        // The stored state cannot be read (damaged, or written by a newer release before a downgrade). Removing it
        // is the app's decision, never automatic: until the next envelope is accepted, only the release's floors and
        // keys protect against an older envelope. Offer it (a user action, or a support flow), and only then call
        // `try OHTTPEndpoints.resetEnvelopeV2State(for: network)` and restart the sync (the running session keeps
        // its failure).
    } else if status == .otherNetwork {
        // The network's state file (`ohttp-anti-rollback-<network>.bin` in `envelopeV2StateDirectory`) holds the other
        // network's state: a file copied or moved there. The reset does not touch it; find out how it got there.
    } else {
        // The storage fails (for example before the first unlock): retry later.
    }
case .rustOhttpEnvelopeV2StateReset:
    // Nothing was removed: the state reads again, holds the other network's state, or its storage fails.
    break
```

## OHTTP configuration at runtime

The OHTTP gateway hosts, relay URLs, key DNS names and signing keys are no longer source-build
inputs, and the binaries carry no configuration. A build, a precompiled SDK and
`init-local-ffi.sh --cached` need no `ZODL_OHTTP_*` variables. Stop exporting them for SDK builds.

Install the configuration once at launch, before any other SDK use:

```swift
try OHTTPEndpoints.configure(OHTTPConfiguration(mainnet: mainnetNetwork, testnet: testnetNetwork))
```

`mainnetNetwork` and `testnetNetwork` are `OHTTPNetworkConfiguration` values with a gateway host, a
relay URL, a key DNS name and an Ed25519 signing public key (64 hex digits). A network has all four
values or none, and the two networks share no value (ASCII letter case is ignored). An invalid
configuration throws `ZcashError.ohttpConfigurationInvalid`, whose message names the field and the
rule, never the value. A `switch` over `ZcashError` that is exhaustive must handle the new case.

Passing `nil`, or never calling `configure`, leaves OHTTP off:

- While OHTTP is off for a network, that network's gateway host is treated as a plain lightwalletd
  server.
- Requests to the proxied third-party hosts (the CoinMarketCap, NEAR, Flexa and SwapKit aliases) fail.
- Predefined-server voting is reached directly when the wallet's network has no configuration
  (Tor still applies). With a configuration for that network it rides OHTTP and fails closed.

Other API changes:

- `OHTTPEndpoints.gatewayHost(for:)` returns `String?`, `nil` when no gateway is configured for the
  network. Unwrap it or treat `nil` as "OHTTP off".
- `OHTTPEndpoints.usesOperatorRelay` is removed without replacement: the app chooses its relay, so the
  SDK no longer answers whether the relay is independent of the gateway operator. `gatewayHost(for:) != nil`
  only tells whether OHTTP is on for a network.
- Calling `configure` again replaces the previous configuration completely. Keys verified under one
  configuration are never reused under another.

Compiled OHTTP values used to be observable in the binaries; they no longer are, but the values the
app passes to `configure` are in the app and subject to its own protection.

## OHTTP: no second post after an outer 400 or 422, and relay lists

An OHTTP request answered with an outer `400` or `422` was sealed afresh and posted once more. It now
fails with that status, and the next request fetches the key configuration afresh. Code that relied
on the transport's own second post must retry at the call site, and only for a request that is
harmless to run twice: never for a transaction submission, since the outer status does not prove
that the first post did not reach the gateway.

`OHTTPNetworkConfiguration.relayURL` may now list several relays, separated by `,`:

```swift
OHTTPNetworkConfiguration(
    gatewayHost: "ohttp-gateway.example",
    relayURL: "https://relay-a.example/relay,https://relay-b.example/relay",
    keysDNSName: "ohttp-keys.example",
    signingPublicKey: signingKeyHex
)
```

A single relay URL means what it did. `OHTTPEndpoints.relayURL(for:)` returns the first relay of a
list; requests are spread over all of them.

## OHTTP passthrough hosts come from the gateway's third-party host list

The hosts an OHTTP gateway carries for passthrough are now read from the gateway's own list, not
from a list compiled into the SDK. Three points change how an app uses them:

- `OHTTPEndpoints.proxyAllowedHosts` is gone. Ask `OHTTPEndpoints.isProxyAllowlisted(host:network:)`
  instead, which says whether a host is passed through OHTTP on a network.
- `isProxyAllowlisted(host:)` is false while OHTTP is off for both networks. Otherwise it is true
  when the gateway of either configured network carries the host. `isProxyAllowlisted(host:network:)`
  answers for that network's gateway only, and is false while OHTTP is off for it.
- Pass a predefined server's request to `httpRequestOverOHTTP` even when `proxyURL(for:)` returns
  nil for it. Treat `ZcashError.ohttpUnsupportedHost` as "this server is not available through
  OHTTP, try another", never as a reason to connect directly.

## OHTTP HTTP requirements

Before, custom `Synchronizer` implementations could omit these members. After upgrading,
conformers and test doubles must supply these two requirements; there is no default
implementation. The SDK's concrete synchronizers already implement them:

```swift
func httpRequestOverOHTTP(for request: URLRequest, viaTor: Bool) async throws -> (data: Data, response: HTTPURLResponse)
func httpStreamOverOHTTP(for request: URLRequest, viaTor: Bool) async throws -> OHTTPStreamedResponse
```

For OHTTP calls, map external URLs with `OHTTPEndpoints.proxyURL(for:)` and pass a supported
alias or allowlisted destination. Unknown destinations fail instead of falling back to direct
HTTP. Both OHTTP methods put the relay leg on Tor whenever Tor is enabled, even if `viaTor`
is false. The streaming method returns the response head before the body finishes; consume
its throwing body to detect an incomplete answer.

`httpGetOverTor(for:retryLimit:timeoutMilliseconds:)` was already required before this change;
its bounded GET contract is detailed below.

The legacy `httpRequestOverTor(for:retryLimit:)` remains Tor-only and does not select OHTTP
for external services. Call the appropriate OHTTP member when that service requires gateway
routing, independently of the wallet's lightwalletd server mode.

## Voting custom-server selection

`makeVotingRoundSession` now requires `isCustomServer: Bool` between `route` and `epoch`.
Calls that omit it no longer compile. Carry the user's actual server selection into the call:

```swift
// Before: no custom-server selection.
let session = try await synchronizer.makeVotingRoundSession(
    backend: backend,
    inputs: inputs,
    binding: binding,
    route: route,
    epoch: epoch
)

// After: choose explicitly from the user's server selection.
let session = try await synchronizer.makeVotingRoundSession(
    backend: backend,
    inputs: inputs,
    binding: binding,
    route: route,
    isCustomServer: userSelectedCustomServers,
    epoch: epoch
)
```

With `.direct`, predefined servers (`false`) use OHTTP and unsupported chain/PIR endpoints
fail with `VotingErrorKind.invalidInput`, without a direct fallback. Custom servers (`true`)
use direct HTTP(S) according to the endpoint URL, subject to existing network and endpoint
validation. With `.tor`, either selection reaches servers directly through Tor and
never falls back to a direct connection. Every service, including PIR, shares the session's
route. Custom conformers overriding this method must add the same `isCustomServer: Bool`
parameter; the protocol's default implementation already forwards it.

## Sapling parameter mirror and routing

`SaplingParamsSourceURL.default` downloads from
`https://raw.githubusercontent.com/zodl-inc/zcash-sapling-params/main/`.
Existing callers using the default need no edits. Private, Public and Manual wallet modes
all use direct HTTPS with Tor off and Tor with Tor on. Sapling parameter downloads do not
use OHTTP or require a gateway alias. Parameter caching and SHA-256 verification are retained.

## Slipstream Tor choices and engine calls

`tor(enabled:)` remains the standalone async convenience. Hosts with a transaction guard may
cast to `TorTransitionProviding`, create the ticket before waiting for that guard, then call
`apply()` while holding it. If guard acquisition fails, call `cancelBeforeApplying()`. Creating
a ticket immediately fences new network work and cancels opposite startup; it does not apply
the replacement route. Expiry or cancellation may retire the old native sync pass independently
of replacement activation, while leaving admitted broadcasts and their HTTP resources intact.
The failed observer does not wait for retirement and its result never changes. `wait()` observes
without activation, and cancelling an observer does not cancel the shared owner. Use the request identity to avoid acquiring the host guard twice
for joined UI choices. A completed ticket keeps its result. When an idle Tor-enabled wallet later
starts syncing, the current state stream reports a fresh run identity and requires native readiness
as well as HTTP readiness. Observe that current state for startup failure and retry UI.

`SlipstreamEngine.open`, `setAlternates`, `notifyTxChange`, `close`, `reopen`, `snapshot` and
`drainEvents` now explicitly suspend until exclusive handle access is available. External actor
calls keep their syntax. Inside code isolated to the actor, add `await`:

```swift
// Before, inside actor-isolated code:
let progress = snapshot()

// After:
let progress = await snapshot()
```

## Slipstream sync progress climbs from 0 during a catch-up

`SynchronizerState.syncStatus` on `SlipstreamSynchronizer` reports `.syncing(progress, _)`.
During a catch-up of more than 100 blocks (queued scan work while `isRecovering` is false),
`progress` now starts at 0 and climbs to 1 as the catch-up runs. Before, a wallet that was
synced when it was last closed reported 1.0 for the whole catch-up.

```swift
// Before, a week-long catch-up:
// .syncing(1.0, false) … .syncing(1.0, true), .upToDate

// After:
// .syncing(1.0, false), .syncing(0.02, false) … .syncing(0.97, true), .upToDate
```

Two things follow for a client:

- After a start (a launch, or a return from the background) the value can be 1.0 for a moment
  and then drop to a low number, once the engine has learnt how far behind the wallet is. Do not
  treat a drop as an error, and do not show 100% while the status is still `.syncing`.
- Within one catch-up the value never goes down while the synchronizer keeps its engine handle.
  It starts again from 0 for the work that is left when the SDK opens a new handle (a launch, a
  stall recovery, `switchTo(endpoint:)`), and when a resume follows a stop during which more
  than 100 new blocks arrived (about two hours). It is not monotonic from one catch-up to the
  next.

A restore, an account import, a catch-up of 100 blocks or fewer and `.upToDate` are unchanged.
A rewind above the restore's recovery height counts as a catch-up.
No call site needs to change to compile.

## `TorClient` methods await cold startup

`TorClient.isolatedClient`, `httpRequest`, `getExchangeRateUSD`, `connectToLightwalletd`,
`sleep` and `wake` now have explicit `async` signatures. External actor calls already using
`await` keep their existing syntax. Code isolated to the actor must add `await`, for example:

```swift
// Before, in actor-isolated code:
let isolated = try isolatedClient()

// After:
let isolated = try await isolatedClient()
```

Throwing methods can now report `CancellationError` when their preparation is cancelled and
`URLError(.timedOut)` when its startup deadline expires. `sleep` and `wake` continue ignoring
preparation errors.

## `ZcashError.slipstreamEngineNotQuiescent` carries the refused stop's report

`ZRUST0155` now carries the `SlipstreamStopReport` of the stop that refused the operation, so its
`localizedDescription` can say which of the engine's waits ran out and after how long. Patterns
that ignore the payload keep compiling; a value of the case now needs one:

```swift
// Before
XCTAssertEqual(error as? ZcashError, .slipstreamEngineNotQuiescent)
let refusal = ZcashError.slipstreamEngineNotQuiescent

// After: compare the code, or build the case from a report. `ZcashError` equality compares
// only the code, so any report matches: an error equals `refusal` whatever report it carries.
XCTAssertEqual((error as? ZcashError)?.code, .slipstreamEngineNotQuiescent)
let refusal = ZcashError.slipstreamEngineNotQuiescent(
    SlipstreamStopReport(settled: false, drained: true, settleWait: .seconds(10), drainWait: .zero)
)

// Unchanged: these match the case whatever it carries.
// catch ZcashError.slipstreamEngineNotQuiescent { ... }
// case .slipstreamEngineNotQuiescent: ...

// New: bind the report to see which wait ran out.
if case .slipstreamEngineNotQuiescent(let report) = error {
    log(report.refusalReason ?? "")
}
```

## `SlipstreamEngine.stop()` returns a `SlipstreamStopReport`

The stop used to answer only whether it proved the wallet file quiescent. It now says what it
found, and the old answer is the report's `isQuiescent`:

```swift
// Before
let quiescent = await engine.stop()
if !quiescent {
    // The engine could not prove its pass and its wallet writer had stopped.
}

// After
let report = await engine.stop()
if !report.isQuiescent {
    // `report.settled` and `report.drained` say which of the two waits ran out, and
    // `report.settleWait` and `report.drainWait` how long each took.
}
```

A call that discards the result, such as `await engine.stop()`, compiles unchanged.

## Imported accounts return their viewing keys — `Account.ufvk` and `Account.uivk`

`Synchronizer.listAccounts()`, and every other API that returns an `Account`, now returns the
viewing keys of an account imported without derivation data, such as a hardware-wallet or a
view-only account. Its `ufvk` and `uivk` used to be `nil`. Its `seedFingerprint` and
`hdAccountIndex` are still `nil`, so recognise such an account by `hdAccountIndex == nil`; a test
for `ufvk == nil` no longer matches it.

Whatever a wallet derives from `account.ufvk` changes for these accounts. A wallet that passes
`account.ufvk` to `AccountMetadataKey.derivePrivateUseMetadataKey(ufvk:privateUseSubject:)` derived
such an account's keys from `ufvk: nil`, and now derives different ones, which cannot read the
metadata written under the old keys. To keep that metadata reachable, go on deriving with
`ufvk: nil` for an imported account that already has metadata.

Before:

```swift
let isImported = account.ufvk == nil

// `account.ufvk` was `nil` for an imported account, so this derived the keys of `ufvk: nil`.
let keys = try metadataKey.derivePrivateUseMetadataKey(
    ufvk: account.ufvk,
    privateUseSubject: subject
)
```

After:

```swift
let isImported = account.hdAccountIndex == nil

// An imported account that already has metadata keeps the keys it was written under.
let keys = try metadataKey.derivePrivateUseMetadataKey(
    ufvk: isImported && hasStoredMetadata(for: account.id) ? nil : account.ufvk,
    privateUseSubject: subject
)
```

Such an `Account` also no longer equals, or hashes like, the value an earlier version returned, so
match accounts by `id`. Its `Codable` encoding now includes `ufvk` and `uivk`: an `Account` a wallet
stores or sends carries the account's viewing key, so keep it only where that key may go.

## `ZcashError` gained cases — viewing key checks

`ZcashError` and `ZcashErrorCode` have three new cases, which only the viewing key checks throw. An
exhaustive `switch` over either type stops compiling until they are handled.

- `rustDescribeUnifiedFullViewingKey` (`ZRUST0172`): `DerivationTool.describeUnifiedFullViewingKey(_:)`
  could not check the key.
- `rustFindAccountKeyOverlap` (`ZRUST0170`): `Synchronizer.findAccountSharingKeyComponents(_:)` could
  not look the key up, for instance because the wallet database could not be read.
- `accountKeyOverlapMultipleAccounts` (`ZRUST0171`): `Synchronizer.findAccountSharingKeyComponents(_:)`
  found more than one account that shares a viewing key component with the key, so importing the key
  would fail.

The payloads of the first two are the rust layer's message, which never contains any part of the key.
With one exception, those two failures say nothing about the key itself, so report that the key could
not be checked, not that it is invalid. The exception is a key for another network than the wallet's:
`findAccountSharingKeyComponents(_:)` throws `rustFindAccountKeyOverlap` for it every time, so build
the `UnifiedFullViewingKey` for the wallet's own network, or check it first with
`DerivationTool.describeUnifiedFullViewingKey(_:)`, which returns `nil` for it. The third is an answer
about the key: its import would fail, so refuse it.

```swift
case .rustDescribeUnifiedFullViewingKey, .rustFindAccountKeyOverlap:
    // The check itself failed, so the key is neither accepted nor rejected: offer another attempt.
    break
case .accountKeyOverlapMultipleAccounts:
    // Several accounts share the key's components, so importing it would fail: refuse it.
    break
```

## `ZcashError` gained a case — `rustSetAccountName`

`ZcashError` and `ZcashErrorCode` have a new case, `rustSetAccountName` (`ZRUST0173`), which only
`Synchronizer.renameAccount(_:name:)` throws: the name could not be stored, for instance because no
account has the given UUID or the name contains a null character. The account keeps the name it had.
An exhaustive `switch` over either type stops compiling until the new case is handled.

```swift
case .rustSetAccountName:
    // The account kept its old name: say that the rename failed, and keep showing the old name.
    break
```

## The package is `zodl-swift-wallet-sdk` and the module is `ZODLSwiftWalletSDK`

The package, its library product, and its module are renamed, and the repository has moved to
`https://github.com/zodl-inc/zodl-swift-wallet-sdk`. There is no compatibility product under the
old name, so every import site changes. SwiftPM derives the `package:` argument of
`.product(name:package:)` from the last path component of the URL you declare, so update
`.package(url:)` and `package:` together. GitHub redirects the old URL; a manifest that keeps it
must keep `package: "zcash-swift-wallet-sdk"` to match.

Before:

```swift
// Package.swift
.package(url: "https://github.com/zodl-inc/zcash-swift-wallet-sdk.git", from: "4.0.0")
.product(name: "ZcashLightClientKit", package: "zcash-swift-wallet-sdk")
```

```swift
import ZcashLightClientKit
@testable import ZcashLightClientKit
@_spi(Testing) @testable import ZcashLightClientKit

let height: ZcashLightClientKit.BlockHeight = 1
```

After:

```swift
// Package.swift — 6.0.0 is the first release containing the rename (unreleased as of
// this writing; until it exists, pin a revision of main instead of a version range).
.package(url: "https://github.com/zodl-inc/zodl-swift-wallet-sdk.git", from: "6.0.0")
.product(name: "ZODLSwiftWalletSDK", package: "zodl-swift-wallet-sdk")
```

```swift
import ZODLSwiftWalletSDK
@testable import ZODLSwiftWalletSDK
@_spi(Testing) @testable import ZODLSwiftWalletSDK

let height: ZODLSwiftWalletSDK.BlockHeight = 1
```

If your dependency uses the explicit-name form, `.package(name: "ZcashLightClientKit", url: …)`,
drop the `name:` argument or set it to `"zodl-swift-wallet-sdk"`.

Two strings that were derived from the old module name change at runtime: a `ZcashError`
bridged to `NSError` has the domain `ZODLSwiftWalletSDK.ZcashError`, and the SPM resource bundle
is `zodl-swift-wallet-sdk_ZODLSwiftWalletSDK.bundle`. Match on `ZcashError`'s code or cases
rather than on either string.

## `TransactionSubmissionStatus` gained a case — `rejected`

`TransactionSubmissionStatus` has a new case, `rejected(SubmitRejection)`, for a transaction a
the servers explicitly refused, every refusal for good, while none accepted it. The SDK no longer resubmits such a transaction, and its inputs stay
reserved until it expires, so show it as rejected (until its state becomes expired) rather than as
still sending. `Synchronizer.rejectedTransactionIdsStream` reports the same transactions as a set.

```swift
// Before: exhaustive over the three cases.
switch await synchronizer.transactionSubmissionStatus(for: transaction.rawID) {
case .awaiting, .submitted: showSending()
case .accepted: showSent()
case nil: break
}

// After
switch await synchronizer.transactionSubmissionStatus(for: transaction.rawID) {
case .awaiting, .submitted: showSending()
case .accepted: showSent()
case .rejected(.tooLarge): showTooManyNotesUntilExpiry()
case .rejected: showRejectedUntilExpiry()
case nil: break
}
```

## `ZcashError` gained cases — gift card rounds

`ZcashError` and `ZcashErrorCode` have three new cases. `giftCardTooManyNotes` (`ZGIFT0017`) is
thrown by `GiftCardRedeemer.redeem`, before creating or broadcasting anything, for a card with more
notes than one claim may spend; it replaces `rustProposalTransactionTooLarge` from that call.
`giftCardRoundFailed(_:_:)` (`ZGIFT0018`) and `giftCardRoundExpired(_:_:)` (`ZGIFT0019`) carry a
round number and the ids of every claim transaction sent so far, for redemptions of several rounds.
An exhaustive `switch` over either type stops compiling until they are handled.

```swift
// Before
} catch ZcashError.rustProposalTransactionTooLarge {
    showCardTooFragmented()
}

// After
} catch ZcashError.giftCardTooManyNotes {
    showCardTooFragmented()
} catch let ZcashError.giftCardRoundFailed(round, txIds), let ZcashError.giftCardRoundExpired(round, txIds) {
    showRoundStopped(round: round, sent: txIds)
}
```

## Minimum platforms raised — iOS 16 and macOS 14

`Package.swift` now declares `.iOS(.v16)` and `.macOS(.v14)`, and the `libzcashlc` XCFramework is built
for the same minimums. SwiftPM refuses a dependency whose platforms are newer than the depending target's,
so raise yours to at least these:

```swift
// Before
platforms: [.iOS(.v13), .macOS(.v12)]

// After
platforms: [.iOS(.v16), .macOS(.v14)]
```

`.macOS(.v14)` exists from `PackageDescription` 5.9, and `.iOS(.v16)` from 5.7. If your own manifest
declares an older `swift-tools-version`, spell the platforms as strings instead:
`platforms: [.iOS("16.0"), .macOS("14.0")]`.

In an Xcode project, set the iOS Deployment Target to 16.0 and the macOS Deployment Target to 14.0
(`IPHONEOS_DEPLOYMENT_TARGET`, `MACOSX_DEPLOYMENT_TARGET`).

## NU7 activates on mainnet — measure block spans with `TargetBlockSpacing`

NU7 activates on mainnet at height 3,543,405, as it does on testnet at 4,465,026. From that height the
target block spacing is 25 seconds instead of 75, and the default expiry of a transaction the SDK builds is
120 blocks instead of 40: the same 50 minutes. Nothing stops compiling, but code that turns a count of
blocks into time at a fixed 75 seconds a block is a factor of three off for every span from that height on,
and so is code that reads a transaction's expiry as its target height plus 40.

`TargetBlockSpacing(network:)` knows the spacing at every height. `seconds(from:to:)` is the target time of
the blocks after `from` through `to`, each at its own spacing, so a span that crosses the activation is right
on both sides of it; `estimatedSeconds(from:to:secondsPerBlock:)` converts at a pace you measured instead.
A migration schedule's heights follow the same rule: ZIP 318 states its delays in 75-second blocks, so from
NU7 the same wait is three times as many blocks apart in `nextExecutableAfterHeight` and `expiryHeight` of a
`MigrationTransferProposal`.

```swift
// Before: every block taken as 75 seconds.
let secondsUntilBroadcast = Double(proposal.nextExecutableAfterHeight - tip) * 75
let minutesToMine = Double(expiryHeight - targetHeight) * 75 / 60

// After: each block at its own spacing.
let spacing = TargetBlockSpacing(network: network)
let secondsUntilBroadcast = spacing.seconds(from: tip, to: proposal.nextExecutableAfterHeight)
let minutesToMine = spacing.seconds(from: targetHeight, to: expiryHeight) / 60
```

## `RustErrorKind` gained a case — `anchorNotFound`

`RustErrorKind`, the type of `RedactedRustError.kind`, has a new case, `anchorNotFound`: creating
transactions from a proposal failed because the wallet has not scanned far enough to anchor them.
Such failures were previously reported as `proposalInvalid`.

An exhaustive `switch` over `RustErrorKind` stops compiling until the new case is handled. Do not
fold it into `proposalInvalid`, where it used to land: a wallet should treat it as "scan further,
then retry", not as a bad request.

```swift
// Before: exhaustive over the cases 5.2.0 had.
catch ZcashError.rustCreateToAddress(let error) {
    switch error.kind {
    case .proposalInvalid:
        showAsBadRequest(error.message)
    // ... the rest of RustErrorKind's cases
    }
}

// After: the new case is "scan further, then retry", not a bad request.
catch ZcashError.rustCreateToAddress(let error) {
    switch error.kind {
    case .proposalInvalid:
        showAsBadRequest(error.message)
    case .anchorNotFound:
        keepSyncingThenRetry()
    // ... the rest of RustErrorKind's cases
    }
}
```

## `ZcashError` gained cases — send-max

`ZcashError` and `ZcashErrorCode` have three new cases, `rustProposalTransactionTooLarge`
(`ZRUST0174`), `rustProposalTransparentMemo` (`ZRUST0175`) and `rustProposalUnsupportedAddress`
(`ZRUST0176`), which `proposeSendMax` throws (the first also from `proposeTransfer` and
`proposefulfillingPaymentURI`).
An exhaustive `switch` over either type stops compiling until they are handled. They carry no
payload. `RustErrorKind` likewise gains `transactionTooLarge` and `transparentMemo`.

A wallet that treated every `rustProposeSendMaxTransfer` as one condition should handle the
send-max cases it now sees instead:

```swift
do {
    let proposal = try await synchronizer.proposeSendMax(accountUUID: account, recipient: recipient, memo: memo, mode: .maxSpendable)
} catch ZcashError.rustProposalTransactionTooLarge {
    // Too many notes for one transaction: offer to send a smaller amount.
} catch ZcashError.rustProposalTransparentMemo {
    // Drop the memo for this recipient.
} catch ZcashError.rustProposalUnsupportedAddress {
    // The address cannot be paid by this wallet.
} catch ZcashError.rustProposeSendMaxTransfer(let failure) {
    // Anything else; `failure.kind` names the condition.
}
```

## `ZcashError` gained a case — out-of-range server block height

`ZcashError` and `ZcashErrorCode` have a new case, `compactBlockProcessorServerBlockHeightOutOfRange`
(`ZCBPEO0025`). `SDKSynchronizer`'s sync fails with it on mainnet and testnet when the connected
lightwalletd reports a chain tip above `Int32.max`. No real chain reaches that height, so only a
broken or malicious server causes it. `SDKSynchronizer.switchTo(endpoint:)` reports the case as
`synchronizerServerSwitch`. A regtest or other custom network does not check that tip during sync, and
`SlipstreamSynchronizer` never reports the case. The case carries no payload: the height the server
reported is not part of the error. An exhaustive `switch` over either type stops compiling until it is
handled. Handle it like the other server-validation failures, `compactBlockProcessorNetworkMismatch`
and `compactBlockProcessorWrongConsensusBranchId`: the server is unusable, so offer another one.

```swift
case .compactBlockProcessorServerBlockHeightOutOfRange:
    // The server's chain tip is not one a real chain reaches: offer another server.
    break
```

## `ZcashError` gained cases — Ledger hardware wallets

`ZcashError` and `ZcashErrorCode` have twenty-four new cases, `ZLEDG0001` to `ZLEDG0024`, which
only the Ledger API throws: `LedgerBluetoothScanner`, `LedgerBluetoothTransport`, `LedgerDevice`,
`LedgerZcashApp`, `LedgerDeviceIdentity` and `Synchronizer.signPCZTWithLedger`. An exhaustive
`switch` over either type stops compiling until they are handled. Ten of them carry a payload: a
status word (`ledgerWrongApp`, and `ledgerDeviceRefused`, which also says whether the refusal is
transient), a reason (`ledgerAppTooOld`, `ledgerCapsMismatch`, `ledgerTransactionNotSignable`,
`ledgerMalformedReply`, `ledgerInvalidInput`, `ledgerInternal`) or the underlying error
(`ledgerBluetoothConnectionFailed`, `ledgerTransportFailed`). `ZcashError.ledgerIsRestartable`
says which of them a fresh attempt could get past.

```swift
case .ledgerUserRejected, .ledgerAppOpenRejected:
    // The user declined on the device: offer another attempt.
    break
case .ledgerTransportReplaced:
    // Another connection to the same device displaced this one: do not reconnect from here.
    break
case .ledgerBluetoothDisconnected, .ledgerTimeout, .ledgerTransportClosed, .ledgerTransportFailed:
    // The transport is closed: open a new connection before trying again.
    break
```

## `ZcashError` gained cases — gift cards, claim recording, Sapling parameters

`ZcashError` and `ZcashErrorCode` have nineteen new cases: the gift-card errors `ZGIFT0001` to
`ZGIFT0016`, which only `GiftCard(link:)` and `GiftCardRedeemer` throw;
`rustProposalRequiresSaplingParams` (`ZRUST0157`), which `createProposedTransactions` throws for a
proposal it cannot inspect; and `synchronizerTrustedTransactionIdMismatch` (`ZSYNCO0010`) and
`rustSetTransactionTrust` (`ZRUST0158`), which `GiftCardRedeemer` only logs. An exhaustive
`switch` over either type stops compiling until they are handled. The gift-card cases carry no
payload.

```swift
case .giftCardCheckTimedOut, .giftCardCheckDisconnected, .giftCardCheckSyncStalled:
    // The card's balance is unknown, not zero: offer another check.
    break
case .giftCardCleanupTimedOut:
    // Cleanup continues and keeps the card: wait for it before creating another redeemer.
    break
```

## `TxId` validates its length — `init(_: [UInt8])` throws

`TxId.init(_ id: [UInt8])` now throws `ZcashError.txIdNot32Bytes` for anything but 32 bytes,
and `TxId.id` is a `let`.

```swift
// Before
let txId = TxId(bytes)
var copy = txId
copy.id = otherBytes

// After
let txId = try TxId(bytes)
let copy = try TxId(otherBytes)
```

## Bounded Tor GET requests

After successful Tor enablement, use
`httpGetOverTor(for:retryLimit:timeoutMilliseconds:)` for GET requests that need one
positive timeout. The original budget starts before synchronizer and Tor actor
admission and includes executor waiting, native retries, and response-body collection.
Set `retryLimit: 0` to disable retries. A missing prepared runtime throws
`torClientUnavailable`; this method does not bootstrap Tor.

Cancellation or expiry before the request acquires runtime ownership can complete
while a synchronizer or Tor actor remains busy. If admission occurs later, it observes
the same original cancellation or deadline and performs no HTTP work. Once runtime
ownership begins, cancellation waits for the bounded native operation and safe cleanup.
All clients share a limit of two active bounded GETs, and a slot remains occupied until
disposal finishes. Cleanup, including shutdown when the request is the runtime's final
owner, can extend caller completion beyond the HTTP timer.

`httpRequestOverTor(for:retryLimit:)` and its existing GET/POST behavior remain
available unchanged. The admission and cleanup hardening adds no further public
signature changes.

Custom `Synchronizer` conformers and test doubles must add:

```swift
func httpGetOverTor(
    for request: URLRequest,
    retryLimit: UInt8,
    timeoutMilliseconds: UInt64
) async throws -> (data: Data, response: HTTPURLResponse)
```

Custom `ClosureSynchronizer` conformers add the same three arguments followed by
`completion: @escaping (Result<(data: Data, response: HTTPURLResponse), Error>) -> Void`.
Custom `CombineSynchronizer` conformers return
`SinglePublisher<(data: Data, response: HTTPURLResponse), Error>` instead of using
`async throws`. The SDK's `ClosureSDKSynchronizer` and `CombineSDKSynchronizer` already
forward these requests to their underlying async synchronizer. The closure adapter
exposes no cancellation handle. The inherited Combine gateway does not propagate
subscriber cancellation to its underlying async task, so cancelling a subscription is
not guaranteed to cancel or stop the request. There is no unbounded fallback
implementation. Direct `TorClient` users can call
`httpGet(for:retryLimit:timeoutMilliseconds:)` on a prepared client.

## `ZIP318Kind` gained a case — `canonicalCrossingPayment`

`ZcashTransaction.Overview.ZIP318Kind`, the type of `zip318Kind`, has a fifth case,
`canonicalCrossingPayment`: a canonical pool crossing that pays a third party. It has the same
on-chain shape as a migration `transfer` but is not a migration this account made. Transactions of
this kind were previously decoded as `notClassified`. The encoding stays append-only, so the four
existing cases keep their meaning.

An exhaustive `switch` over `ZIP318Kind` stops compiling until the new case is handled. Like
`nonconforming`, it is not this account's migration activity: a host that derives migration
progress or labels from `preparation` and `transfer` must not group the new case with them.

```swift
// Before: exhaustive over the four cases 4.2.0 had.
switch overview.zip318Kind {
case .preparation, .transfer:
    markAsMigrationActivity(overview)
case .nonconforming, .notClassified:
    showAsOrdinaryTransaction(overview)
}

// After: the new case is a third party's canonical crossing, not this account's migration.
switch overview.zip318Kind {
case .preparation, .transfer:
    markAsMigrationActivity(overview)
case .nonconforming, .canonicalCrossingPayment, .notClassified:
    showAsOrdinaryTransaction(overview)
}
```

## Migration runs are sized per account — stamp `Account.keystoneKeySource` on a Keystone import

The SDK now reads the `keySource` an account was created or imported with. An account tagged
`Account.keystoneKeySource` (`"keystone"`, compared case-insensitively) has every Orchard→Ironwood
migration run sized to one 96-action Keystone QR signing round; every other account, `nil`
included, keeps the 50-note-per-run sizing it had. No signature changes, but a host that derives
the tag from a display string should switch to the constant, because any other value silently
selects the in-process sizing:

```swift
// Before: a lowercased display string — one localization away from "not a Keystone account".
let accountUUID = try await synchronizer.importAccount(
    ufvk: ufvk,
    seedFingerprint: seedFingerprint,
    zip32AccountIndex: accountIndex,
    purpose: .spending,
    name: name,
    keySource: String(localizable: .accountsKeystone).lowercased(),
    birthday: birthday
)

// After: the SDK's own constant.
let accountUUID = try await synchronizer.importAccount(
    ufvk: ufvk,
    seedFingerprint: seedFingerprint,
    zip32AccountIndex: accountIndex,
    purpose: .spending,
    name: name,
    keySource: Account.keystoneKeySource,
    birthday: birthday
)
```

An account already imported under another tag cannot be re-tagged, and importing the same viewing
key again is rejected as a collision: delete the account (`deleteAccount(_:)`) and import it again
under the constant, accepting the rescan from its birthday.

What to re-check in a migration UI for a Keystone account:

- **More, smaller runs.** `estimateMigrationRuns(accountUUID:)` reports more runs on a large or
  fragmented balance, each with `Run.keystoneSigningSessions == 1`; the total preparation fees and
  the wall-clock migration (each run carries its own broadcast spread) grow with the run count.
  Copy that promised one scan per migration should promise one scan per run.
- **In-flight runs keep their shape.** A run committed before the upgrade was planned under the
  flat cap and may still need several rounds; `restartCurrentMigrationStep(accountUUID:)` cancels
  it and re-plans under the new sizing.
- **`residualAfterMigration(accountUUID:)` now means the whole migration's remainder.** It equals
  `estimateMigrationRuns(accountUUID:).finalResidual` (zero → `nil`), not what the next run alone
  leaves; on a multi-run balance the old figure was mostly the balance the later runs migrate. A
  single-run balance reads the same value as before while the run is pending or in flight — but
  once a run completes, the call now reports the dust that remains where it previously reported
  `nil`, so re-test a `Complete` screen that showed a residual card or a "Lock balance" offer only
  for a non-`nil` value: it now has one. A balance whose canonical split the wallet's notes cannot
  fund now reads the whole spendable balance as the remainder, where the old read threw. Offer
  `lockMigrationResidual(accountUUID:)` only once `proposeMigrationTransfers(accountUUID:)`
  returns the empty schedule — the lock takes every spendable note. A host that already holds an
  estimate can read its `finalResidual` instead of paying for a second multi-run estimate.

## `Synchronizer` gained a new requirement — `evaluateServerSwitch`

`Synchronizer` protocol now requires `evaluateServerSwitch(current:candidates:fetchThresholdSeconds:nBlocksToFetch:network:) async -> LightWalletEndpoint?`.
Any custom `Synchronizer` conformer or test double must now implement it, returning the endpoint worth switching to or `nil` to stay on the current one.
Delegating the decision logic is not required; a stub returning `nil` preserves prior behavior for doubles that never switch.

```swift
// A conformer that skips server switching (prior behavior):
func evaluateServerSwitch(
    current: LightWalletEndpoint,
    candidates: [LightWalletEndpoint],
    fetchThresholdSeconds: Double,
    nBlocksToFetch: UInt64,
    network: NetworkType
) async -> LightWalletEndpoint? {
    return nil
}
```

## `SynchronizerEvent` gained a case — `syncStalled(attempt:gaveUp:)`

`SynchronizerEvent` is a public enum, so an exhaustive `switch` over it stops compiling until the new case is handled:
`switch must be exhaustive`. Nothing else breaks — `if case`, a `switch` with a `default`, and any code that ignores
the event are unaffected.

The event reports a sync pass that stopped making progress. `gaveUp == false` means the SDK is restarting the pass
itself (`attempt` is 1-based, and counts restarts since the engine handle was opened or last switched);
`gaveUp == true` means it has stopped trying, either because it reached its restart cap or because a restart could not
bring the pass back up — the second of those also moves the sync status to `.error`. REACTING to it is optional: a case
with an empty body restores prior behavior, because the SDK's recovery does not depend on the host doing anything.

```swift
// Before: exhaustive over the four cases the enum had.
switch event {
case .minedTransaction(let transaction): show(transaction)
case .foundTransactions(let transactions, _): show(transactions)
case .storedUTXOs(let inserted, _): show(inserted)
case .connectionStateChanged(let state): show(state)
}

// After: one more case. Ignoring it is a valid choice, but say so explicitly.
switch event {
case .minedTransaction(let transaction): show(transaction)
case .foundTransactions(let transactions, _): show(transactions)
case .storedUTXOs(let inserted, _): show(inserted)
case .connectionStateChanged(let state): show(state)
case .syncStalled(let attempt, let gaveUp):
    // A wallet that surfaces connection trouble can treat attempt 1 as the SDK
    // reconnecting by itself and warn the user only from attempt 2, or when it gives up.
    if gaveUp || attempt > 1 { showReconnecting(gaveUp: gaveUp) }
}
```

## Coinholder voting: the `zcash_voting` 5.x round session

The SDK drives a voting round itself now. `VotingRoundSession` replaces the step-by-step
`VotingRustBackend` calls a host used to sequence: building and proving delegations, signing them,
submitting them, casting votes, delivering helper shares and confirming them all happen inside one
call, `run(signer:policy:overrides:events:)`, which returns a `VotingRoundRunReport` saying where it
stopped and why. Nothing in this area keeps its old call site, so this is a rewrite of the voting
host rather than a set of edits.

Two things to know before reading the sequence. The delegation circuit (voting-circuits 0.12) is
unchanged from the 4.0.x line this SDK already shipped, so it does not gate this upgrade by itself —
see the rollout note at the end for what a vote chain must serve instead. And
`VotingRustBackendError.rustError(_:)` and `.invalidData(_:)` are gone: every
failure from the crate now arrives as `VotingError`, with `kind`, `retryable` and `message`, so a
`catch` that bound their `String` is rewritten as

```swift
// Before
catch VotingRustBackendError.rustError(let message) {
    show(message)
}

// After
catch let error as VotingError {
    switch error.kind {
    case .noSpendableNotes, .insufficientEligibility:
        showNotEligible()          // a state to show, not a fault to report
    case .pirUnavailable where error.retryable:
        // `endpoint` names the server that failed and `httpStatus` what it answered.
        noteUnavailable(endpoint: error.endpoint, status: error.httpStatus)
        retryLater()
    default:
        show(error.message)        // written to be read by a person
    }
}
```

### The call sequence

```swift
// Once per process, before anything proves. `configureProving` must come FIRST:
// warming starts the proving pool, and starting it fixes the policy, after which
// a disagreeing policy is refused (`configureProving` answers `false`).
_ = try VotingRustBackend.configureProving(VotingProvingPolicy(maxActiveHeavyJobs: 1))
try VotingRustBackend.warmProvingCaches()

// Once per wallet: open the sidecar and scope it. An existing schema-13 database
// is migrated in place as it opens.
let backend = VotingRustBackend()
try backend.open(path: votingDatabasePath, networkId: networkId)
try backend.setWalletId(walletId)

// Once per round: open a session on the route the voter chose. `.tor` fails closed —
// it throws rather than opening the round over plain HTTP.
let session = try await synchronizer.makeVotingRoundSession(
    backend: backend,
    inputs: inputs,                                        // VotingSessionInputs
    binding: VotingSessionBinding(roster: roster, hotkeySecret: Data(hotkey.storedSecret)),
    route: .tor,
    isCustomServer: false,                                 // true only for a server the voter added
    epoch: operationEpoch
)

// Lay the round out before recording anything against it. `setupBundles()` is
// what creates the round's row — it writes the row before it reads the wallet —
// and every later write needs that row: a `setBallotIntents` on a round the
// sidecar has never seen fails on its foreign key as `VotingErrorKind.storage`.
var plan = try session.plan()

// A round an older SDK left mid-submission is display-only: bundle setup,
// precompute and `run` would re-dispatch what it already sent. See "Rounds
// caught mid-submission by the upgrade" below.
guard !plan.hasLegacyInFlightSubmission else {
    showRecordedRoundWithoutDriving(plan)
    return
}

// `needsDraftSetup` says the voter still has proposals to answer, not that the
// bundles are missing — `needsBundleSetup` says that — so this lays a round out
// on its first pass and, on a later one, hands `setupBundles()` a round that
// already has rows. That is allowed but not free: the call lays the round out
// again from the notes the account is eligible with now, and refuses as
// `invalidInput` when that layout does not reproduce the stored rows exactly.
if plan.needsDraftSetup || plan.needsBundleSetup {
    do {
        _ = try await session.setupBundles()
    } catch let error as VotingError {
        // An account with nothing eligible is a state to show, not a fault, and
        // the round row it created survives the refusal — so the ballot can
        // still be recorded below.
        guard error.kind == .noSpendableNotes || error.kind == .insufficientEligibility else { throw error }
        showNotEligible()
    }
}

// Record the ballot against the roster the host authenticated; it answers the
// refreshed plan. A round whose bundles could not be laid out yet still owes
// them, and says so through `needsBundleSetup`. Whether the ballot itself is
// answered is a separate question from bundle setup, checked below.
plan = try session.setBallotIntents([
    VotingBallotIntent(proposalId: 1, decision: .choice(0)),
    VotingBallotIntent(proposalId: 2, decision: .skipped)
])
if plan.needsBundleSetup {
    _ = try await session.setupBundles()
    plan = try session.plan()
}

// While the voter is still choosing, pay for what the run would otherwise pay for.
// A proof that finishes is persisted and reused by the run.
for bundleIndex in plan.delegationBundlesNeedingWork {
    _ = try await session.precomputePir(bundleIndex: bundleIndex)
    _ = try await session.precomputeDelegationProof(bundleIndex: bundleIndex) { progress in
        show(progress)            // VotingDelegationProgress: stage and fraction
    }
}

// The ballot is answered once every rostered proposal has an intent and no
// unrostered intents remain outstanding: `openProposals.isEmpty &&
// unrosteredIntents.isEmpty`. Proceed to `run` on that — never on `allDecided`,
// which is a completion flag: it turns true once every rostered proposal is
// either skipped or has its chosen vote confirmed on every bundle. A ballot of
// nothing but skips satisfies it at once, while a ballot carrying a single
// fresh choice waits for a confirmation that `run` itself is what produces. So
// a host gating on it here stalls exactly the rounds that have voting to do.
guard plan.openProposals.isEmpty && plan.unrosteredIntents.isEmpty else {
    askVoter(plan.openProposals, plan.unrosteredIntents)    // keep collecting, then call setBallotIntents again
    return
}

// Drive the round. Use `.software(seed:)` once the voter has authenticated; use
// `.keystoneStored` once this round's device signatures have been stored (below).
// The seed reaches only Rust's signer, for this call, and is zeroized there.
let report = try await session.run(signer: .software(seed: seed)) { event in
    render(event)                 // best effort; the report is what you act on
}
```

Keystone rounds take one extra hop before that `run`: ask for the redacted PCZTs, show them as QRs,
and store what the device signs.

```swift
let requests = try await session.keystoneSigningRequests(bundleIndices: plan.delegationBundlesNeedingSigning)
let signed = try await showQRsAndCollectSignatures(requests)      // [VotingKeystoneSignedBundle]
let stored = try await session.storeKeystoneSignatures(signed)
show("\(stored.inserted) stored, \(stored.alreadyPresent) already there")

let report = try await session.run(signer: .keystoneStored) { event in render(event) }
```

`storeKeystoneSignatures(_:)` is one atomic, idempotent batch, so re-storing after an interrupted QR
session reports `alreadyPresent` instead of failing. It refuses an empty batch and a repeated bundle
index as `VotingErrorKind.invalidInput`: a set that covers nothing, or that shows a bundle twice, is
not the set of QRs that covers a round.

Each response is read and then checked against the request it answers before anything is stored. A
response this wallet cannot use is refused as `VotingErrorKind.invalidInput`, and nothing of the
batch is stored, not even the entries that did verify. Two ways it can be unusable, one refusal for
both: bytes that are not a signed PCZT carrying a spend-authorization signature, and a signature
that does not sign that bundle's current signing request — the wrong bundle's QR, or one from
before the round's bundles were rebuilt. `VotingError.bundleIndex` names the bundle whose response
was refused, so the host can ask for that one QR again rather than the whole set; scanning the right
response for it afterwards stores it, and a response that already verified is reported through
`alreadyPresent` rather than stored again.

When the round's bundles were rebuilt, fetch `keystoneSigningRequests(bundleIndices:)` again before
asking the user to scan. A request is built from the bundle's stored PCZT, sighash and randomized
key, so a response to the request that preceded the rebuild cannot verify however often it is
rescanned.

Let the user rescan on that error rather than treating it as a round that has to be started over:
the check exists because the sidecar keeps the first signature stored for a bundle and offers no way
to replace it, so a wrong one that got in would strand that bundle for the whole round.

Keep one signer mode for a round: a round signed with stored Keystone signatures is not switched to
the software signer on a later run, and the reverse.

### Handling every quiescence

A run does not fail — it stops, and `report.quiescence` says why. Handle each
`VotingRoundQuiescenceKind`:

```swift
switch report.quiescence.kind {
case .noWorkLeft:
    // Nothing left to do for now.
case .needsBundleSetup:
    _ = try await session.setupBundles()                    // then run again
case .needsBallot:
    // `openProposals` still need a decision; `unrosteredIntents` are durable intents
    // outside the authenticated roster, which block casting until cleared with
    // `backend.clearBallotIntents(roundId:proposalIds:)`.
    askVoter(report.quiescence.openProposals, report.quiescence.unrosteredIntents)
case .needsDelegationSignatures:
    // `bundles` is what a Keystone device still owes a signature for.
    startKeystoneFlow(for: report.quiescence.bundles)
case .backgroundShareWorkOnly:
    // Helper shares are delivered but unconfirmed. Nothing blocks the voter;
    // schedule `trackShares` (below) rather than running again.
    scheduleShareTracking(report.quiescence.shares)
case .chainTerminal, .chainRecoveryStalled:
    // `step` and `chainOutcome` name what ended; `chainOutcome.diagnosticMessage`
    // is the redacted text to show. Running again does not move it by itself —
    // see the note on `retryBlockedCombinedCast(roundId:bundleIndex:)` below.
    show(report.quiescence.chainOutcome?.diagnosticMessage)
case .persistedChainTerminal:
    // Durable chain state this run could not advance. The reason is on the
    // persisted plan and survives a restart, which is where to read it: a live
    // `chainOutcome` exists only for a submission the run itself observed.
    // A row with a diagnostic, `terminal == false` and `phase == .signed` is a
    // bundle whose combined cast the chain keeps refusing; its `bundleIndex` is
    // the one to name in `retryBlockedCombinedCast(roundId:bundleIndex:)` below,
    // and this loop is where a host learns it. A `terminal` row needs manual
    // handling instead: no further delegation step is ever planned for it.
    for status in report.plan?.delegationStatuses ?? [] where status.diagnosticMessage != nil {
        show(
            bundle: status.bundleIndex,
            terminal: status.terminal,
            kind: status.diagnosticKind,
            message: status.diagnosticMessage
        )
    }
    // A vote submission that ended the same way quiesces here too, and leaves
    // no diagnostic on any delegation status. The plan carries no per-vote
    // status at all, so for that case `report.plan?.blockingRecovery` is the
    // whole of what a host has once the run that observed it is over.
case .failures:
    // `report.failures` carries each `VotingRoundStepFailureRecord`; `skippedBundles`
    // is the authoritative list of what a failure isolated.
    show(report.failures)
case .passBudgetExhausted:
    // `remaining` is the work the pass did not reach: run again.
    runAgain()
case .cancelled:
    break                                                    // this session is finished
case .unknown:
    break                                                    // a newer crate's reason
}
```

Read `report.failures` whatever the quiescence kind is. A non-empty list does **not** imply a
`.failures` quiescence: a run can isolate one bundle, carry on with the rest and finish as
`.noWorkLeft` with failures recorded, and `report.skippedBundles` is the authoritative list of what
was isolated. A host that only shows failures under `.failures` will silently drop the bundle that
was skipped.

One terminal state a host *can* move is an advisory combined-cast block: when the chain keeps
refusing a bundle's combined cast, the wallet stops re-proving that delegation, and running again
changes nothing until the voter says the cause is fixed.
`VotingRustBackend.retryBlockedCombinedCast(roundId:bundleIndex:)` forgets that rejection streak and
answers whether there was one to forget, so it belongs behind a deliberate "try again" rather than
behind an automatic retry.

Share tracking is its own bounded pass, with no signer, and its own quiescence
(`VotingShareTrackingQuiescenceKind`):

```swift
let tracking = try await session.trackShares { event in render(event) }
switch tracking.quiescence.kind {
case .allConfirmed, .nothingToTrack, .voteEndReached, .cancelled:
    stopTracking()
case .failing, .passBudgetExhausted:
    rearmWithBackoff()             // bounded by the round's vote end
case .alreadyDriving:
    break                          // another pass already holds this round
case .unknown:
    break                          // a newer crate's reason
}
```

`run` and `trackShares` are exclusive per session: a second one while the first is in flight throws
`VotingRustBackendError.sessionBusy`.

### Cancelling, account and route changes, and shutdown

`cancel()` stops a run or a tracking run at its next boundary, permanently — a cancelled session is
finished, not paused, and further work on that round needs a new session. It does **not** interrupt
a proof already running inside `precomputeDelegationProof(bundleIndex:progress:)`: the crate takes no
cancellation signal for a native proof at this revision, so that call runs to completion (the proof
is persisted and reused, so nothing is wasted). `syncVoteTree(nodeUrl:)` — a session call now, not a
backend one — is `async` but likewise not cancellable.

`setOperationEpoch(_:)` invalidates passes that captured an older epoch: bump it when the voter
switches wallets or leaves the flow, and every bounded pass started under the older epoch stops at
its next boundary.

**A route change means a new session.** The route is chosen once, at
`makeVotingRoundSession(backend:inputs:binding:route:isCustomServer:epoch:)`, and is fixed for the session's whole
life: there is no setter, and `.tor` never falls back to `.direct`. It governs every service the
session touches, not only chain traffic — helper delivery, PIR queries and vote-tree sync all ride
the same route, because a PIR query hides which rows are fetched, not who fetches them. So a Tor
toggle in the middle of a voting flow — the voter turning Tor on or off, or the synchronizer losing
its Tor client — is handled the same way as a wallet switch: `cancel()`, bump
`setOperationEpoch(_:)` so anything still in flight stops at its next boundary, `await close()` the
session, then `VotingRustBackend.resetVoteTree(roundId:)` for the round, and open a new one with the
new route. Nothing durable is lost by doing so: bundle rows, proofs and stored signatures live in
the sidecar, and the new session picks the round up where the old one left it.

The reset is the step that is easy to miss, and skipping it keeps the old route alive. The tree
client the closed session synced on outlives it for as long as it holds any round's state, and it
owns the transport it was built over — on a `.tor` session, that session's isolated Tor client. A
voter who turns Tor off therefore leaves that client in memory until the round's tree is reset or
the sidecar is closed. The new session resyncs from scratch either way, so the reset costs nothing
the route change was not already paying for.

An account switch needs the same reset, and needs it in the right order: the reset addresses the
sidecar and the wallet id **bound at the time of the call**, so it must run before
`VotingRustBackend.setWalletId(_:)`. After the switch it resets the new wallet's clients and
silently leaves the old wallet's tree, and the transport it holds, in memory:

```swift
// Leaving a round, switching accounts: cancel, close, reset, THEN rebind.
session.cancel()
session.setOperationEpoch(nextEpoch)
await session.close()
try backend.resetVoteTree(roundId: roundId)   // still the OLD wallet id
try backend.setWalletId(newWalletId)
```

Not every configuration change needs that. The helper fleet, the vote-tree nodes and the round's
timing are not fixed the way the route is: `updateHostConfiguration(_:)` replaces any of them on a
live session at any time, including while a run or a tracking pass is in flight, with no `cancel()`
and no new session. A field it names replaces the session's current value, a field it leaves absent
keeps whatever is there, and what it merges outlives the call — a later run that names nothing is
still driven against it.

`close()` cancels, waits for every call still in flight, and frees the handle; every call afterwards
throws `VotingRustBackendError.sessionClosed`. Because neither a running proof nor
`syncVoteTree(nodeUrl:)` takes a cancellation signal, `close()` called while one is in flight does not
return until that call finishes — cancelling orders the wait, it does not shorten it. It does not
drain the event queue, so one more call into the events closure can arrive after `close()` has
returned — what it carries is an already decoded Swift value, nothing the freed handle owned, but a
host that tears down the state its closure writes to should expect that last callback. Close the
sessions before closing the backend, and close both before deleting the sidecar file —
`VotingRustBackend.close()` never blocks, so a host that means to delete the file rather than stop
using it should let everything it started finish first.

That order is not advice about tidiness. Backends opened on one sidecar path share one connection,
and a live session keeps its own reference to it, so deleting the file while a session is open
leaves that session writing into a database the deletion made unreachable by name. The next
`VotingRustBackend.open(path:networkId:)` on the same path does **not** join it — it creates a fresh
database there — so the wallet and the surviving session diverge silently, and everything the
session recorded is gone when it closes. Nothing throws; the two just stop being the same file.
Close every session, then the backend, then delete.

### What replaced each removed call

| Removed from `VotingRustBackend` | Now |
| --- | --- |
| `initRound`, `setupBundles(roundId:notes:)` | `VotingRoundSession.setupBundles()`, `async`, returning `VotingBundleLayout`. The session selects the notes from the wallet itself, so `VotingNoteInfo` is gone with them. |
| `getRoundState`, `getBundleCount` | `VotingRoundSession.plan()` or `VotingRustBackend.roundPlan(roundId:proposalIds:)`, both answering `VotingRoundPlan`. Read its derived flags (`needsBundleSetup`, `needsDelegationSigning`, `hasUnconfirmedShares`, `primaryAction`) instead of matching step kinds. |
| `precomputeDelegationPir` | `VotingRoundSession.precomputePir(bundleIndex:)` — no notes, endpoints or layout arguments; the session holds them. Its endpoint-picking helpers (`PirSnapshotResolver`, `PirSnapshotResolverError`, `PirSnapshotProbeOutcome`, `PirSnapshotProbing`, `HTTPPirSnapshotProbe`) are removed with it; see the note below. |
| `buildPczt`, `buildAndProveDelegation`, `generateDelegationInputs`, `generateNoteWitnesses`, `generateVanWitness`, `verifyWitness`, `validatePirProof`, `vanCommitment` | `VotingRoundSession.precomputeDelegationProof(bundleIndex:progress:)` for a proof ahead of time; otherwise `run(signer:policy:overrides:events:)` does it. |
| `VotingProvingIntent` and the `intent:` parameter of `buildAndProveDelegation` | No replacement: a proving call no longer takes an intent. The priority is the host's own scope instead — `VotingRustBackend.withInteractiveProvingBoost` wraps `run(signer:policy:overrides:events:)` and `precomputeDelegationProof(bundleIndex:progress:)`, and a proof outside that scope runs at the pool's resting priority. What is gone is the `.speculative` distinction: within one boosted scope a precompute prepared ahead of the voter's Confirm and a proof the voter is waiting on are proved alike. |
| `signDelegationRequest`, `extractPcztSighash`, `extractSpendAuthSig` | `run(signer: .software(seed:))`. Sighashes, PCZTs and signatures no longer cross into Swift for a software wallet. |
| `storeKeystoneSignature`, `clearKeystoneSignature`, `getStoredPcztSighash` | `VotingRoundSession.keystoneSigningRequests(bundleIndices:)` and `storeKeystoneSignatures(_:)`, then `run(signer: .keystoneStored)`. |
| `getKeystoneSignatures` | `VotingRustBackend.keystoneSignatures(roundId:)` (renamed; `sig`, `sighash` and `randomizedKey` are `Data` now). |
| `commitVote`, `markVoteSubmitted`, `confirmVoteSubmission`, `getVotes`, `getVoteTxHash`, `storeVoteTxHash`, `getCommitmentBundle`, `recordVcPosition`, `storeVanPosition` | `run(...)`; the report's `chainOutcomes` and the plan's `completedVoteDisplay` are what a host reads back. |
| `getDelegationSubmission`, `getDelegationTxHash`, `storeDelegationTxHash`, `addSentServers`, `getWalletNotes`, `storeTreeState` | `run(...)`. The driver owns submission and its bookkeeping. |
| `recoverWireJson`, `recoverableShareIndices`, `computeShareNullifier`, `recordShareDelegation`, `markShareConfirmed`, `getShareDelegations`, `getUnconfirmedDelegations` | `VotingRoundSession.trackShares(policy:overrides:events:)`, with `VotingRustBackend.pendingShareRounds()` to find the rounds that still owe it. Helper payloads no longer cross into Swift, so `VotingWireEncryptedShare` and `VotingDelegationSubmission` are gone. |
| `restoreRecoveredDelegation`, `clearRecoveryState` | No replacement. A round recovers from its own persisted state when a session runs it again; the only deliberate discard is `deleteRound(roundId:discardingRecovery: true)`. |
| `clearRound` | `deleteRound(roundId:discardingRecovery:)`, which refuses by default once part of the round has reached the network. |
| `resetTreeClient` | `resetVoteTree(roundId:)`, which now refuses an empty round id rather than resetting every round's cached tree state. |
| `syncVoteTree(roundId:nodeUrl:)` | `VotingRoundSession.syncVoteTree(nodeUrl:)`, `async` and taking no round id — the session is already bound to one, so the sync takes the session's route instead of reaching the node directly. |

`listRounds()` survives but its `VotingRoundSummary` changed: `phase` is a `String` rather than the
removed `VotingRoundPhase`, and it gained `walletId` and `network`. `deleteSkippedBundles(roundId:keepCount:)`
returns `UInt64`. `resetSessionState(roundId:)` also refuses an empty round id.

**PIR endpoints are yours to choose.** `PirSnapshotResolver` and the four types around it are gone
along with the call that used them. `VotingSessionInputs.pirEndpoints` goes straight to the crate's
PIR fleet, which normalizes and dedupes the list but does not probe it: nothing checks, before the
round runs, that a configured server serves the round's snapshot. A wrong one cannot produce a bad
proof — the connected circuit's root is compared against the round's stored `nullifier_imt_root` and
a mismatch fails the call — but it fails as `VotingErrorKind.invalidInput`, which is not a transport
failure, so the fleet does **not** move on to the next endpoint. If the configured fleet can hold a
server that is behind or ahead of the round's snapshot, filter the list on the host side before
opening the session.

### A transaction hash is not proof a vote finished

Do not treat a delegation or vote transaction hash as completion. A dispatch that reached the chain
without a usable transaction hash records the same `VotingWorkflowPhase` as a healthy submission —
read `VotingDelegationStatus.terminal`, which says that no further delegation step will be planned
for that bundle, and treat `VotingChainOutcomeKind.submittedWithoutHash` and `.rejected` as the
terminal outcomes they are. Retrying on a hash you already hold resubmits.

What a host may treat as finished is what the crate says is finished: `VotingRoundPlan.completedForDisplay`
(with `completedVoteDisplay` for the choices to show), a run whose quiescence is `noWorkLeft`, and a
chain outcome of `confirmed`. Anything else — including `tracking`, which has a hash — is still in
flight. The same rule applies to the event stream: it is a best-effort narration that may drop
events under load, and the `VotingRoundRunReport` a call returns is the authoritative account of what
that call did.

### Rounds caught mid-submission by the upgrade

Opening an existing sidecar migrates it in place to schema 24 and keeps every row. What the
migration does not do is adopt a transaction an older SDK already dispatched: the 5.x chain
lifecycle owns only submissions it reserved itself. A delegation or vote **this wallet built** that
had a transaction hash but no confirmation when the app was updated therefore has no lifecycle row,
and upstream does not support resuming it. If the round is run anyway, the driver plans an advance
step for it and re-dispatches the same transaction — rebuilt from its persisted inputs and re-signed
over the stored sighash, so the bytes need not be identical; the nullifier makes a double count
impossible, but nothing is promised about how that ends.

`VotingRoundPlan.hasLegacyInFlightSubmission` is `true` for exactly those rounds. Check it on the
plan you read when the round is opened, before bundle setup, precompute or `run`, and treat such a
round as display-only: show what it recorded, and do not drive it. Share tracking is unaffected and
can still confirm shares the older build delivered. Rounds the older build only set up, and rounds
whose older submissions were all confirmed, report `false` and are driven normally.

A delegation **imported from a capability package** is not covered by the flag, although its
recorded phase is the same. Its transaction was broadcast by whoever exported the capability, and
this wallet holds no delegation key that could re-sign it: the lifecycle adopts the hash on its
first pass and never dispatches anything again. There is nothing to re-dispatch, so such a round
reports `false` and must be driven normally, and the ballot cannot be cast until the delegation
confirms. A host that treated it as display-only would strand the voter.

`VotingRoundPlan` exposes no steps, so that state is not something to match on the plan. What a host
can read there is the bundle's `VotingDelegationStatus` — its `phase`, its `txHash`, and `terminal`
still `false` — together with `hasInFlightDelegation` and the bundle's presence in
`delegationBundlesNeedingWork`. The step itself appears only where the SDK surfaces one: the
`VotingNextStep` on a `VotingRoundStepProgress`, a `VotingRoundStepFailure`, a
`VotingRoundQuiescence` or a `VotingRoundDriveEvent`, whose `kind` is then
`VotingNextStepKind.advanceImportedDelegation`.

Capability import and export are not part of this SDK, so the upstream guide's imported-delegation
steps do not apply here. A round in this state was imported by an older build, before that surface
was removed (see Removed in `CHANGELOG.md`); there is no call in this SDK that creates one today,
only the advance the driver plans for it on its own.

The three calls that answer it are `VotingRoundSession.plan()`,
`VotingRoundSession.setBallotIntents(_:)` and `VotingRustBackend.roundPlan(roundId:proposalIds:)`.
The plans embedded in a `VotingRoundRunReport` and in the event stream do not carry it and read as
`false`, so read one of those three rather than a plan that arrived with a report.

### Rollout: upgraded chains only

This build needs a vote chain that serves the `delegate-and-cast-vote-batch` and `cast-vote-batch`
routes. The former has no fallback: a chain that does not yet serve it is not reachable through some
older, separate pair of calls, so shipping this SDK ahead of that chain upgrade leaves voting closed
on it, exactly as an unupgraded delegation circuit did before. An HTTP 404 or 405 from either route is
not proof that a mutation was never dispatched — it is an ambiguous outcome, not a clean rejection, so
read it under the same rule as "A transaction hash is not proof a vote finished" above rather than as
license to resubmit blind. What a host sees for one is a `VotingChainSubmissionOutcome` whose
`diagnosticKind` is `VotingChainDiagnosticKind.endpointUnsupported`, when the answer carries the
gateway's own `{"error": ...}` envelope, or `.routeAnswerReplaced`, when it does not — a bare 404 or
405, or an HTML page returned with status 200. The second says only that something that is not the
gateway answered: a proxy can produce either after forwarding the POST upstream, which is why
neither establishes non-dispatch. Ship the wallet build that carries this SDK together with the chain upgrade
it depends on, not ahead of it, and keep the voting entry point closed on any network that has not
been upgraded.

### Voting on a custom network: only where the consensus branch agrees

The voting identity a custom network resolves to carries the base network's identity, and nothing
else — not the activation heights registered with it. That is not an omission this SDK can fix: the
voting crate derives the consensus branch for a delegation from that identity alone, re-checks it in
three separate validators, and refuses a branch id supplied from outside. Note selection *does*
honour the registered heights, so the two halves of a round can resolve different branches at the
same height.

Voting accepts Ironwood notes at NU6.3, NU7 and NU8 snapshots. Testnet activates NU8 at height
4,726,000 and the voting schedule agrees, so a testnet round whose snapshot is at or above it opens.
A custom or regtest network is refused at a snapshot where its consensus branch differs from the
one its base network's voting schedule selects. Mainnet activates NU8 at 3,685,000 and its voting
schedule agrees, so a mainnet round whose snapshot is at or above it opens. The regtest schedule
has no NU8 height, so a regtest-based network that sets `NetworkActivationHeights.nu8` is refused at
a snapshot at or above that height. A mainnet-based network with NU8 at 3,685,000, or a
testnet-based one with NU8 at 4,726,000, agrees and is accepted.
The TX1 PCZT signing profile remains V6/NU6.3. The supplied snapshot branch is checked against the voting base identity's schedule, so a
custom registered schedule must select the same branch as that identity at the round's snapshot.
Standard mainnet and testnet schedules align with their own voting identities.
`makeVotingRoundSession(backend:inputs:binding:route:isCustomServer:epoch:)` compares them and refuses, naming both
branches and the snapshot height, as the first thing it does once its inputs decode — so a host
reads one clear reason rather than an unsupported note version from note selection or an unsupported
branch id from a delegation step:

```swift
do {
    let session = try await synchronizer.makeVotingRoundSession(
        backend: backend, inputs: inputs, binding: binding, route: route,
        isCustomServer: isCustomServer, epoch: epoch
    )
    drive(session)
} catch let error as VotingError where error.kind == .invalidInput {
    // Opening refuses several things as `.invalidInput` — a malformed round id and an anchor that
    // is not a `TreeState` among them — so show the message rather than labelling every one of them
    // a chain mismatch. This one names both branches and the height:
    // "…select consensus branch Nu6_2 at the round's snapshot height 4_200_000, but voting
    //  delegation follows the Mainnet schedule, which selects Nu7…"
    showRoundUnavailable(error.message)
}
```

The rule is per round, not per chain: the comparison is made at that round's snapshot height, so a
custom chain whose schedule differs elsewhere but selects the same branch there opens and votes as
the base network does. Keep registered heights mirroring the actual node or lightwalletd `nuparams`:
sync and spending use those heights, so they cannot be changed to make a voting round agree. For a
later custom regtest snapshot, configure both the registered heights and actual node to select NU7
at that snapshot.

Mainnet and testnet are unaffected — a standard network is compared against itself and agrees at
every height. `ZcashNetworkBuilder.network(for: .regtest)` registers
`NetworkActivationHeights.allActiveFromGenesis` by default, which activates NU6.3 at height 1 and
leaves NU7 disabled. The voting crate's built-in regtest schedule activates NU6.3 at height 10 and
NU7 at height 11, so the default schedule agrees only at snapshot 10; snapshots 1–9 and 11+ are
rejected.

### Validate every stage before shipping

Exercise each of these explicitly before shipping against a live network — every one is a distinct
path through the round session, not a variation the others happen to cover:

- a fresh software vote, start to finish
- Keystone signing carried across a restart
- recovery after a restart
- share tracking carried through to vote end
- an account switch during work
- opening a completed legacy sidecar
- opening a legacy in-flight sidecar (`VotingRoundPlan.hasLegacyInFlightSubmission`)
- a delegation imported from a capability under the previous SDK
- both routes, Tor and direct
- PIR and vote-tree sync over Tor, timed — Tor's latency makes both slower than direct, and only a
  wall-clock run surfaces whether a host's own timeouts or progress UI assumed the direct-route pace

## Proposal errors carry `RedactedRustError` instead of `String`

`ZcashError.rustCreateToAddress`, `.rustProposeTransferFromURI`, and `.rustProposeSendMaxTransfer`
now carry a `RedactedRustError` rather than a `String`. Pattern matches that bind the payload stop
compiling; read `.message` for the text, or better, switch on `.kind`:

```swift
// Before
catch ZcashError.rustCreateToAddress(let message) {
    show(message)
}

// After
catch ZcashError.rustCreateToAddress(let error) {
    show(error.message)          // redacted, safe to put in a support ticket
}
```

The type change is what makes the message safe to display and to submit. `ZcashError.detail` (and
therefore `errorDescription`) renders an associated value only when it is a `RedactedRustError`, so
a raw rust string — which may still contain an amount or an address — cannot reach a user-visible
description by accident.

Three things move at the same time:

- **Proposal failures no longer throw `.rustCreateToAddress`.** That case now means only "signing an
  already-confirmed proposal failed". Building a proposal throws `.rustProposeTransfer`,
  `.rustProposeTransferFromURI`, `.rustProposeSendMaxTransfer`, or
  `.rustProposeOrchardToIronwoodMigration` depending on the entry point. A host that caught
  `.rustCreateToAddress` to cover "sending failed" must catch the proposal cases too.
- **Two conditions get their own cases**, because they are states of a healthy wallet rather than
  errors, and a host should render them as such:

  ```swift
  catch ZcashError.rustProposalScanRequired {
      show("Still syncing. Try again once your wallet has caught up.")
  } catch ZcashError.rustProposalInsufficientFunds(let available, let required) {
      show("You can spend \(available.decimalString()) ZEC; this needs \(required.decimalString()).")
  }
  ```

  `available` is the SPENDABLE balance, which can be below the balance being displayed while notes
  await confirmations. That gap is the likeliest explanation for a wallet that says it holds more
  than it will send.
- **`ZcashError` gains `detail: String?`**, appended to `errorDescription` in parentheses when
  present. Any snapshot test pinning the exact `localizedDescription` of one of the affected cases
  needs updating.

## The SDK-side migration state machine is removed — `migrationAdvanceStep` replaces it

The public 5-state `MigrationState` enum, `MigrationAttentionReason`, and
`migrationState(accountUUID:)` are removed (this was never in a released SDK, so there is no
deprecation period). The SDK no longer derives a state machine of its own on top of the engine at
all: `migrationAdvanceStep(accountUUID:) async throws -> MigrationAdvance?` drives the upstream
engine's public `advance_migration` API (the return type wraps the step with an advisory outlook —
see "`migrationAdvanceStep` returns `MigrationAdvance`" below). The broadcast-first ordering and
prove step's kind are native to the pinned librustzcash revision (upstream PR #2871); its
`Reevaluate` and `Replan` results project onto the existing `.requiresAttention(id:)` case.
`nil` means no run is stored at all (nothing was ever committed for the account); a stored run's
`.step` answers `.requiresAttention(id:)`, `.prove(transactions:)`, `.broadcast(_:)`,
`.rebuild(id:)`, `.waiting`, or the terminal `.complete` — priority order attend > broadcast >
prove > rebuild, and a cancelled run also reports `.complete` rather than ever being driven
further.

Every `MigrationState` case a host rendered UI off has a direct replacement — table below — but note
the shape is different: `migrationAdvanceStep` answers "what does the run need next", not "what is
the run's overall status", so a host that switched over the old 5 cases now reads several signals
together instead of one:

| Old `MigrationState` case | Replacement |
| --- | --- |
| `.notStarted` | `migrationAdvanceStep(accountUUID:) == nil && migrationProgress(accountUUID:) == nil` |
| `.splitPendingConfirmation` | `!migrationTransactionStatuses(accountUUID:).isPreparationPhaseComplete` |
| `.inProgress(progress)` | `migrationAdvanceStep` is `.prove`/`.broadcast`/`.waiting` + `migrationProgress(accountUUID:)` for the progress payload |
| `.requiresAttention(.invalidTransfer)` | `migrationAdvanceStep` is `.requiresAttention(id:)` (the engine surfaces it FIRST, ahead of any actionable step); the per-row detail is the new `.invalid(reason:)` case of `MigrationTransactionStatus.State` (`fundingSpent` / `rejectedInvalid` / `rejectedExpired`, with `blockedOn == .invalid`), and `hasInvalidMigrationTransfers(accountUUID:)` remains the boolean check |
| `.requiresAttention(.transferExpired)` | `migrationAdvanceStep` is `.rebuild(id:)` (an already-expired PREPARATION instead reports the new `.expired` case of `MigrationTransactionStatus.Blocker` in `migrationTransactionStatuses(accountUUID:)` — its remedy is `restartCurrentMigrationStep(accountUUID:)`, not a rebuild) |
| `.complete` | `migrationAdvanceStep == .complete` (per-run, including a cancelled run — see below) |

`.complete` is **per-run, never "nothing left to migrate"**: whether a migratable balance remains
(several successive runs, or funds received later) is answered by
`proposeMigrationTransfers(accountUUID:)` alone — an empty schedule means no. This was already true
of the removed `MigrationState.complete` and carries over unchanged to `migrationAdvanceStep ==
.complete`.

Discharging each step:

- `.requiresAttention(id:)` → a transaction of the run is `.invalid(reason:)` (its funding note was
  spent outside the migration, or the network rejected its broadcast) and no automatic step can
  advance the run right now: SYNC and call `migrationAdvanceStep(accountUUID:)` again, which
  adjudicates against the newly scanned data and re-offers the work where the obstruction was
  transient. Only if attention persists, surface the attention UX over the invalid
  `migrationTransactionStatuses(accountUUID:)` row(s) and then `restartCurrentMigrationStep(accountUUID:)`
  (cancel and re-plan). Invalid rows are excluded from delivery and from the sync gate — a dead
  transfer is never served and gates nothing.
- `.broadcast(_:)` → `performMigrationBroadcast(accountUUID:_:options:)`, passing the case's own
  payload — submit and end the session (a broadcast session must not sync).
- `.prove(transactions:)` → the WHOLE provable batch is ready, and the batch IS the instruction:
  `proveMigrationTransactions(accountUUID:_:maxProofs:)` at a sync wake-up (see
  `migrationSyncWakeups(accountUUID:)`). Its return names the PREPARATIONS it proved; submit each
  one yourself (see "A proved preparation is yours to submit" below). A `.transfer(crossing:)`
  entry's broadcast follows in its own LATER session (proving has no deadline of its own — a
  missed wake-up defers the proof, never invalidates it).

  ```swift
  // Before
  case let .prove(id, kind): ...
  // After
  case let .prove(transactions): ...  // transactions.first carries what the old single step did
  ```
- `.rebuild(id:)` → `refreshStaleMigrationTransfers(accountUUID:usk:)` (needs spend authority — a
  spending key in-process, or the external-signer re-serve ceremony for `usk: nil`).
- `.waiting` → nothing is actionable now: register OS wake-ups at the heights
  `migrationSyncWakeups(accountUUID:)` returns, plus each `migrationTransactionStatuses(accountUUID:)`
  row's `scheduledHeight` for the broadcast windows.

## The app has no semantic goal: the conduit, the executors, and reads

`finalizeReadyMigrationTransfers(accountUUID:)` and
`executeNextPendingMigrationTransfer(accountUUID:options:useEstimatedTip:)` are **removed**, along
with the `MigrationTransferAttempt` enum. Neither shipped in a release, so there is no deprecation
period. The ruling behind the removal, verbatim:

> "`executeNextPendingTransfer` is *also* wrong, yes. The app should have no semantic goal except
> to advance the migration and perform the advancement's dictates."

Both were kind-filtered drives wearing semantic names. `finalizeReadyMigrationTransfers` looped the
advance and executed only `.prove`, stopping on anything else; `executeNextPendingMigrationTransfer`
cranked once, executed only `.broadcast`, and re-interpreted every other step as an outcome of its
own. A driver that cranks the conduit and switches over the step sees all of that directly — and
more precisely, since `.nothingDue` collapsed six distinct situations into one word.

The migration ACTION surface is now exactly three things: the CONDUIT
(`migrationAdvanceStep(accountUUID:)`), the INSTRUCTION EXECUTORS
(`proveMigrationTransactions`, `performMigrationBroadcast`, `refreshStaleMigrationTransfers`), and
READS — plus `takeMigrationPreparation(accountUUID:byTxid:)`, which is not a fourth executor but
the retrieval half of the prove executor's own return (see below).

### The replacement: drive it yourself

```swift
// Before — two semantic entry points, each with its own idea of what the migration needs
let proved = try await synchronizer.finalizeReadyMigrationTransfers(accountUUID: account)
switch try await synchronizer.executeNextPendingMigrationTransfer(
    accountUUID: account,
    options: options,
    useEstimatedTip: true
) {
case .nothingDue:            break
case .awaitingProof(let id): showAwaitingProof(id)
case .executed(let result):  handle(result)
}

// After — crank, then perform the crank's dictate with the crank's own payload
switch try await synchronizer.migrationAdvanceStep(accountUUID: account)?.step {
case .prove(let instruction):
    let outcome = try await synchronizer.proveMigrationTransactions(accountUUID: account, instruction, maxProofs: 4)
    for txid in outcome.preparationTxids {
        let prepared = try await synchronizer.takeMigrationPreparation(accountUUID: account, byTxid: txid)
        // Ordinary raw-transaction submission — whatever the app already uses — then the app's own
        // record path, then the engine's mark, which takes the retrieval result straight back.
        let submission = await submitRawTransaction(prepared.pczt)
        record(submission, for: prepared.id)
        if case let .accepted(txId) = submission {
            try await synchronizer.recordMigrationPreparationBroadcast(
                accountUUID: account,
                prepared,
                result: .success(txId: txId)
            )
        }
    }
case .broadcast(let instruction):
    let result = try await synchronizer.performMigrationBroadcast(accountUUID: account, instruction, options: options)
    handle(result)
case .rebuild:
    _ = try await synchronizer.refreshStaleMigrationTransfers(accountUUID: account, usk: usk)
case .requiresAttention(let id):
    showAttention(id)
case .waiting, .complete, .none:
    break
}
```

Mapping the removed outcomes:

| Removed | Now |
| --- | --- |
| `finalizeReadyMigrationTransfers`'s loop | the driver's own: crank, prove, crank again. Proving can unblock rows the batch did not name, so re-cranking is how you drain a run — and unlike the sweep, a driver that sees a now-due `.broadcast` can deliver it instead of merely stopping. |
| `.nothingDue` | whichever step the crank actually returned. Six distinct situations reported the same word: `.waiting`, `.complete`, `.requiresAttention(id:)`, `.rebuild(id:)`, `nil` (no stored run), and a `.prove` batch with no `isScheduleDue` member (opportunistic proving work — the lane had nothing to *deliver*, but the run had plenty to do). |
| `.awaitingProof(id:)` | a `.prove` step containing a target whose `isScheduleDue` is `true`. Same information, from the step itself. |
| `.executed(result)` | `performMigrationBroadcast`'s return value, a bare `MigrationTransferResult`. With an instruction in hand there is no empty outcome to distinguish it from. |

`proveMigrationTransactions(accountUUID:_:maxProofs:)` takes a **proof budget** the removed sweep
never offered: each proof is seconds of CPU, so a background session bounds what it takes on and
cranks again next time. It must be at least `1`; a lower value throws
`rustMigrationProveTransactions` rather than silently proving nothing. Skips (a row already proved,
or one whose anchor the wallet cannot resolve yet) do not spend the budget.

### A proved preparation is yours to submit, the ordinary way

`proveMigrationTransactions(accountUUID:_:maxProofs:)` no longer returns a bare `Int`. It returns
`MigrationProveOutcome` — `totalProved` plus `preparationTxids`. **Breaking, with no deprecation
period** (nothing here has shipped in a release): a caller that used the count reads
`outcome.totalProved`.

The ruling behind the new shape, verbatim in substance:

> A proved preparation is a complete PCZT (signatures + proofs); its submission is the ORDINARY
> path, not the engine's delivery ceremony — preparations are ZIP 318-exempt, and the engine's own
> contract is that a preparation is broadcast as soon as it is proved.

Four clauses follow from it, and the surface implements exactly them:

1. **The prove return lists the preparations it proved, and only those.** A transfer's txid is
   never returned, because appearing in that list means "retrievable" — and a transfer is served
   by the drive's `.broadcast` instruction alone. A driver therefore makes **no kind judgment of
   its own**: the return carries it.
2. **The accessor IS the take seam.** `takeMigrationPreparation(accountUUID:byTxid:)` resolves
   `txid -> row -> the store's atomic broadcast seam` in ONE database transaction: the wallet's
   own record of the transaction binds AT RETRIEVAL, not after submission. It is not a byte read.
   It is idempotent — a consumer that crashed between retrieving and submitting re-retrieves
   exactly the same bytes over the same record — so retrieve **at submission time**, not eagerly.
3. **It is preparation-gated.** A transfer's txid is refused with
   `rustMigrationTakePreparation`, whose message states that transfers are served by the drive's
   broadcast instruction alone. An unknown txid, and a preparation whose proof is not persisted,
   are refused the same way; the latter is the readiness gate, discharged by proving again.
4. **The DTO carries the engine transfer id**, alongside the finalized transaction bytes and the
   row's stored txid, so the app records the submission's outcome through its standard record path
   with no identity of its own to keep.

Then **close the loop** with `recordMigrationPreparationBroadcast(accountUUID:_:result:)`. The
accessor bound the WALLET's record at retrieval, but the ENGINE's own per-row `Proved -> Broadcast`
mark is what `performMigrationBroadcast(accountUUID:_:options:)` makes on its success arm — and a
preparation the app submitted never travels that path. This member is that same mark, made by the
app at the same moment. It takes the `PreparedMigrationTransfer` the accessor returned (possession
of the retrieval result is what says you hold the submission you are reporting on), is
preparation-gated in the same register (a transfer's id is refused; that lane records itself), and
is for **acceptances** — a non-acceptance needs no call, because the engine's network-error outcome
records nothing by design and leaves the row exactly as re-servable as silence would.

Retrieved-but-never-submitted is a bounded, engine-modelled state, not a leak: the record is
idempotent, the preparation carries a ZIP 203 expiry, and an unsubmitted row surfaces through the
ordinary attention path once it expires. Submitted-but-never-marked is bounded too — and with the
mark in place it is now the ACCIDENT, not the ordinary path: an app that crashed between submitting
and marking still converges, because the engine promotes any in-flight transaction its scan sees
mine (by the id it stored when it BUILT the transaction) and a later re-serve of the same bytes
draws a duplicate rejection the SDK records as success.

The bytes are a FINALIZED CONSENSUS TRANSACTION, submittable as-is — no extraction step, no
`MigrationNetworkPrivacyOptions`, no broadcast session. Do not build a parallel submit path for
them: use the raw-transaction machinery the app already has.

`performMigrationBroadcast(accountUUID:_:options:)` has **no `useEstimatedTip`**. That parameter
existed because the delivery lane advanced internally; the conduit always projects the wall-clock
estimate, so the acceleration is applied once, at the crank. (`hasOverdueMigrationTransfers` keeps
its `useEstimatedTip` — it is a read, not a lane.)

### Instructions are opaque: the executors cannot be called un-instructed

Continuing the ruling:

> "And as such it should be provided with no *capabilities* for such semantic goals."

`MigrationAdvanceStep.broadcast` carries a new `MigrationBroadcastInstruction` instead of a bare
`UInt32` id, and **neither `MigrationBroadcastInstruction` nor `MigrationProveTarget` has a public
initializer**. The advance marshaling is their only producer, so the only way to hold an instruction
is to have cranked `migrationAdvanceStep(accountUUID:)` — holding one *is* the proof that you did.
Un-instructed proving or broadcasting no longer compiles.

Source-compatibility consequences for a host:

- `case .broadcast(let id)` where `id` was a `UInt32` becomes
  `case .broadcast(let instruction)`; read `instruction.id` where you need the id for display,
  logging, or correlating with a `migrationTransactionStatuses(accountUUID:)` row.
- Code that CONSTRUCTED a `MigrationProveTarget` (only test fixtures could have — the SDK never
  asked for one) no longer compiles. There is no replacement, by design; drive a real crank
  instead, or stub at your own seam. This mirrors `AccountUUID`, which has been construction-free
  since it shipped.

This is a **Swift-surface property, not a security boundary**. At the C ABI everything is forgeable,
and the Rust executors' per-row state gating — a non-`Proved` row is refused, a row not awaiting its
proof is skipped — remains the actual safety backstop, not the authority model. The instruction type
makes the correct call shape the only one that compiles; it does not make the incorrect one
impossible.

One behavioral consequence worth planning for: a **stale instruction throws**. The removed delivery
call re-advanced inside its single-flight guard, so a concurrent or replayed call reported
`.nothingDue`. `performMigrationBroadcast` cannot — it has an instruction, not a question — so the
broadcast seam's staleness refusal surfaces as
`ZcashError.rustMigrationTakeBroadcastTransaction`. Discharge it by cranking
`migrationAdvanceStep(accountUUID:)` again, not by retrying the executor. Single-flight itself is
unchanged: concurrent broadcasts on one account (including a `submitNoteSplit` racing a
`performMigrationBroadcast`) still serialize rather than throw on contention, and the privacy-gate
marking and record-after-submit ordering are byte-for-byte what they were.

The ceremony/consent lane is deliberately untouched: `prepareNoteSplit` / `submitNoteSplit` and the
propose/sign/store family are PRE-drive consent flows — a user approving a plan that does not exist
yet — so there is no instruction for them to carry.

### Removed: `rescheduleOverdueMigrationTransfer` / `pendingMigrationTransferProposal`

Both the pre-release name and the rename are gone, before ever shipping in a release, along with
error code `rustMigrationPendingTransferProposal` (ZRUST0123). A kind-filtered peek at the queue
("the next TRANSFER, specifically") is a malformed question under the advance design: any answer
either masks imminent work of another kind or contradicts what the drive would serve. Take the
scheduling answer from `migrationAdvanceStep`'s outlook — which names the next serviceable work of
ANY kind — and the display answer from `migrationTransactionStatuses(accountUUID:)` plus the
committed `MigrationSchedule` you already hold. Drop the call.

### Signing-session counts are precomputed by the engine, not derived in Swift

`MigrationRunEstimate.Run.signingSessions(maxTransactionsPerSession:)` and
`MigrationRunEstimate.totalSigningSessions(maxTransactionsPerSession:)` are removed. They computed
`ceil(transactions / maxTransactionsPerSession)`, which UNDERCOUNTS the real signing workload:
external-signer effort is actions, not a transaction count (a preparation transaction weighs 16
Orchard-family actions, a transfer 3), so — for example — 6 preparations plus 1 transfer is 99
actions, one Keystone round over the 96-action budget, needing 2 rounds, while any count-based
ceiling admitting ≥ 7 transactions per session claimed 1.

Replacement: `MigrationRunEstimate.Run` gains `actions: Int` (the signing workload) and
`keystoneSigningSessions: Int` (the number of Keystone signing ROUNDS the upstream engine's own
optimal `MinRounds` packing computes for the run, under the new `MigrationSigningBudget.keystone`
== 96 budget), and `MigrationRunEstimate` gains the cross-run sums `totalActions`/
`totalKeystoneSigningSessions`. Both are read-only, verbatim engine passthrough — there is no
Swift-side computation to call with a different budget; for an actual PCZT batch (any budget, order
preserved) use the new `Synchronizer.batchMigrationPcztsForSigning(_:maxActionsPerSession:)`
instead.

### Model initializer changes

- `MigrationTransactionStatus.init(...)` gains two required parameters: `dependsOn: [UInt32]` (the
  ids of the same run's transactions that must mine before this one can be built or broadcast; empty
  when it depends on nothing) and `anchorBoundaryHeight: BlockHeight?` (the bucketed boundary a
  TRANSFER's anchor was drawn against; always `nil` for a preparation, which anchors near-tip at
  proving time instead of a drawn boundary). A new `Array<MigrationTransactionStatus>.isPreparationPhaseComplete`
  computed property answers `.splitPendingConfirmation`'s replacement above.
- `MigrationUnsignedTransferPczt.init(...)` gains a required `actions: Int` (the signer action
  weight for budget batching — 16 for a preparation, 3 for a transfer; `0` on the signed
  counterparts `applyKeystoneBatchSignatures(pczts:batchSignResponse:)` reconstructs, which carry no
  stored kind to weigh).
- `MigrationSchedule.init(...)` gains a required `preparations: [MigrationPreparationStep]` (the
  note-preparation transactions of the same plan — the transfer rows alone do not surface the
  preparations that mint their funding notes). `Codable` decode is back-compatible: a copy persisted
  before this field existed decodes it as an empty array.
- `MigrationSchedule`'s `encode(to:)` deliberately OMITS `proposalHandle`: the handle identifies a
  process-lifetime native plan cache entry, so no persisted copy could ever identify a live plan —
  every decoded copy (round-tripped or legacy) therefore carries handle `0`, the documented
  "re-propose instead of committing a persisted schedule" contract, by construction.
- `MigrationTransactionStatus.State` gains `.invalid(reason: MigrationInvalidReason)` (with
  `MigrationInvalidReason.fundingSpent` / `.rejectedInvalid` / `.rejectedExpired`) and
  `MigrationTransactionStatus.Blocker` gains `.invalid`: the engine's event-recorded death states
  (a foreign spend of a funding note, or a terminal network rejection). Chain inclusion outranks
  the mark — a row the wallet's scan has observed mined reports `.mined`, never `.invalid`. An
  exhaustive `switch` over either enum stops compiling until the new case is handled.

### New members

`proveMigrationTransactions(accountUUID:_:maxProofs:)`,
`performMigrationBroadcast(accountUUID:_:options:)`,
`migrationSyncWakeups(accountUUID:)`, `estimatedMigrationChainTip()`,
`estimatedMigrationSecondsPerBlock()`,
`batchMigrationPcztsForSigning(_:maxActionsPerSession:)`, and `hasOverdueMigrationTransfers(accountUUID:useEstimatedTip:)`
(the pre-existing `hasOverdueMigrationTransfers(accountUUID:)` becomes a convenience overload
defaulting `useEstimatedTip` to `false`). The two `estimated*` members take NO account: the
projection reads the wallet-shared blocks table, so — like the batching group — one answer serves
every account (an earlier unreleased iteration carried an unused `accountUUID:`; drop the argument).
See each member's doc comment for its full contract; the estimated-tip and sync-gate notes below
cover the cross-cutting parts.

There is no repair entry point at all, and nothing to call to get one. Every repair the SDK once
exposed is now the engine's, performed on every `migrationAdvanceStep(accountUUID:)`: a funding
note spent outside the migration is discovered by the satisfiability oracle from scanned wallet
data; a recorded broadcast is promoted to mined; and a transaction this process submitted whose
broadcast was never recorded — a crash, or a failed persist, between submitting and recording — is
recognized by the id the engine derived when it BUILT it, and promoted just the same. An earlier
unreleased iteration exposed that last one as `reconcileUnrecordedMigrationBroadcasts(accountUUID:)`
(and before that, `reconcileMigrationInvalidations(accountUUID:)`); delete the call.

### `useEstimatedTip`

`hasOverdueMigrationTransfers(accountUUID:useEstimatedTip:)` gains a `useEstimatedTip: Bool`
parameter (a protocol-extension overload without it defaults to `false`, so existing one-argument
call sites keep compiling unchanged). `true` opts the due-ness check into the wall-clock chain-tip
estimate `estimatedMigrationChainTip()` projects from the most recently scanned blocks'
header times: the estimate may only ACCELERATE scheduled-height due-ness (the effective tip is
`max(scanned, estimated)`) and expiry is always evaluated against the SCANNED tip, never the
estimate — so a wallet that wakes between syncs can deliver an already-due transfer without first
paying for a sync, and an estimator failure silently degrades to the scanned-tip behavior rather
than blocking or crashing the call.

The same rule applies to `migrationAdvanceStep(accountUUID:)`, which needs no parameter for it: the
conduit ALWAYS projects and passes the estimate. That is the only place the acceleration enters
now — the instruction executors judge nothing, so they take no tip.

### The sync gate is behavior-based: one condition, no timer

`isMigrationSyncBlocked()`/`migrationSyncBlockedStream` block sync for exactly ONE reason now, and
it is present-tense: **a migration submission is in flight** — the transaction has reached the
network but its outcome is not recorded yet. Ordinarily that is a matter of seconds. The
120 s self-expiring marker behind it is (re-)armed at the last pre-submit instant, after the Tor
bootstrap, so a slow bootstrap does not burn its window; its deadline is a CRASH-RECOVERY ceiling
(a crash between submit and record must not wedge sync forever), not a privacy interval, and a
marker observed implausibly far in the future (a backwards clock step) is clamped/ignored rather
than wedging sync.

Two conditions that blocked sync earlier in this pre-release window are gone.

**The post-broadcast privacy buffer is REMOVED**, along with
`Synchronizer.migrationPrivacySyncBufferDuration` (both the protocol requirement and its
protocol-extension default) — delete any reference; nothing replaces the property, because there
is no duration left to report. The buffer paused sync for a fixed window after each broadcast so
the broadcast would not be correlated with a fresh sync. That reasoning was backwards: a fixed
delay is itself a correlation SIGNATURE — broadcast at T, sync reliably at T + delay, repeated
across every broadcast of a migration that runs for days — so time-based spacing was the wrong
abstraction, not an insufficient dose of the right one. It is not lengthened or randomized; it is
deleted. What replaces it is behavioral and belongs to the host: a wake serves the drive's
instruction and does not auto-append a sync, so a sync session starts for a REASON (the outlook
naming sync-bound work, an organic scheduled sync, or the user). User intent that requires sync — a
manual balance refresh, an attempt to create a transaction — is never held; the seconds-scale
in-flight marker is the only wait, and only because a submission is genuinely mid-flight. A gate
file persisted by an earlier build still carries the buffer's `resumeAt` field; it is read
gracefully and ignored, so an in-flight marker beside it survives the upgrade and a stale buffer
never blocks a post-upgrade launch.

**A READY-broadcast clause is REMOVED** (danny + nuttycom, 2026-08-05) — it blocked sync whenever a
proved, schedule-due transfer was servable, and was field-implicated in a live wedge where it
blocked the very sync whose scanned progress the pending broadcast needed. The probe it consulted
had no consumer left afterwards and has since been removed from the FFI and the welding entirely.
No gate path consults any work-pending query.
`hasOverdueMigrationTransfers(accountUUID:useEstimatedTip:)` remains available, but purely as an
informational one (re-arm background execution, launch reconciliation) — it deliberately counts
due-but-unproved `Signed` rows too, whose proofs are produced AT sync wake-ups, so gating sync on
it would starve the very work that clears it.

The broadcast-or-sync session split itself is unaffected: an app open whose next step is a
broadcast runs a no-sync delivery session, which is a statement about THAT session, not a hold on
sync in general.

## `migrationAdvanceStep` returns `MigrationAdvance`, wrapping the step with an advisory outlook

`migrationAdvanceStep(accountUUID:)` (and the welding pair) now returns `MigrationAdvance?`
instead of `MigrationAdvanceStep?`: the same step, plus the engine's advisory OUTLOOK
(librustzcash #2936) — `next: MigrationNextWork?`, naming the kind of the migration's next
serviceable work and the earliest target height it becomes serviceable at, assuming the returned
step is executed (`nil` means nothing height-schedulable: what follows is chain-driven,
user-driven, or the migration is terminal).

```swift
// Before
let step = try await synchronizer.migrationAdvanceStep(accountUUID: accountUUID)
switch step {
case .prove(let transactions): ...
case .broadcast(let instruction): ...
...
}

// After
let advance = try await synchronizer.migrationAdvanceStep(accountUUID: accountUUID)
switch advance?.step {
case .prove(let transactions): ...
case .broadcast(let instruction): ...
...
}
// `advance?.next`, when present, says what session to plan for once `.step` is executed -- a
// `.broadcast` outlook needs no sync, a `.prove` one is sync-bound. `migrationSyncWakeups`
// remains the proving-schedule authority; the outlook is one call's lookahead only.
```

Existing call sites that only pattern-matched the step's cases now unwrap `.step` first (or switch
over `advance?.step` directly, as above); the outlook is additive and safe to ignore.

## `MigrationAdvanceStep` gained two cases — `pausedForNetworkUpgrade` and `interruptedByNetworkUpgrade`

`MigrationAdvanceStep` is a public enum, so an exhaustive `switch` over the `.step` of
`migrationAdvanceStep(accountUUID:)` stops compiling until both new cases are handled:
`switch must be exhaustive`. `if case`, and a `switch` with a `default`, are unaffected.

Both come from the gate that keeps the migration from acting across the NU7 network upgrade, and both
are answered from the wallet's own chain tip, in front of the engine's step:

- `.pausedForNetworkUpgrade(activationHeight:)` — the engine's step is one the gate holds back: a rebuild or a
  re-plan before activation. Valid committed work may still be proved and broadcast up to activation.
  Do nothing now and ask again as the chain advances. Nothing is handed out to
  execute, and there is no outlook.
- `.interruptedByNetworkUpgrade(activationHeight:)` — the wallet's tip plus one has reached activation, so
  the next candidate block uses the new branch, and an unmined transaction of the run uses the old branch.
  The run cannot complete. Cancel it with `cancelMigrationRun(accountUUID:)` and offer a new migration.
  Other transactions of the run may already have mined or may still mine; interruption does not make every
  input available at once. Cancellation releases eligible advisory reservations, while recorded spends
  retain the wallet's expiry and scan restrictions, even if submission failed or was never attempted.

`.reevaluate` has a second meaning once the next candidate block uses the new branch: when every unmined
old-branch transaction may already have been submitted, the wallet must scan through the last preactivation
block before declaring the run stranded. Sync and ask again, as for a rejected broadcast.

```swift
// Before
switch try await synchronizer.migrationAdvanceStep(accountUUID: account)?.step {
case .prove(let instruction): ...
case .broadcast(let instruction): ...
case .rebuild: ...
case .replan, .reevaluate, .waiting, .complete, nil:
    break
}

// After
switch try await synchronizer.migrationAdvanceStep(accountUUID: account)?.step {
case .prove(let instruction): ...
case .broadcast(let instruction): ...
case .rebuild: ...
case .pausedForNetworkUpgrade(let activationHeight):
    // Nothing to perform. Show the run as paused for the upgrade that activates at `activationHeight`.
    break
case .interruptedByNetworkUpgrade:
    // The run cannot complete: cancel it and offer a new migration.
    try await synchronizer.cancelMigrationRun(accountUUID: account)
case .replan, .reevaluate, .waiting, .complete, nil:
    break
}
```

`Synchronizer` also gained `setMigrationNetworkUpgradeGateBypass(_:)`, `migrationAvailability()` and
`cancelMigrationRun(accountUUID:)`, which have default implementations, so a custom conformer needs no change.

`MigrationAvailability.Phase` has two cases: `.available` and `.pausedUntilNetworkUpgrade`. The latter
pauses only new scheduled work until the next block is at the NU7 activation height. Immediate migration
remains available, and `isImmediateLaneAvailable` is always `true` under this policy; the field remains for
compatibility. Proof and broadcast of valid committed work continue before activation. Every submission
still checks consensus branch, expiry and the submission server's height, independently of the internal
scheduling bypass. `TransactionSubmissionRefusal` contains only `.wrongConsensusBranch` and `.expired`.

## `restartCurrentMigrationStep` returns `MigrationRestartOutcome`

`Synchronizer.restartCurrentMigrationStep(accountUUID:)` now returns a `MigrationRestartOutcome` in place of
the `MigrationSchedule`. A restart always cancels the account's stored run. While the wallet's tip plus one is
below NU7 activation it plans nothing after that, because a scheduled run planned now would be built for the
consensus branch the upgrade ends, so it succeeds with `.cancelledUntilNetworkUpgrade(activationHeight:)` and the height
at which the upgrade activates. A call site that used the returned schedule stops compiling, and any
`Synchronizer` conformer or test double must return the new type. A conformer without migration support is
unaffected: its default still throws.

```swift
// Before
let schedule = try await synchronizer.restartCurrentMigrationStep(accountUUID: account)
// Re-confirm `schedule` with the user, then commit it.

// After
switch try await synchronizer.restartCurrentMigrationStep(accountUUID: account) {
case .replanned(let schedule):
    // What the call returned before: re-confirm `schedule` with the user, then commit it.
    break
case .cancelledUntilNetworkUpgrade(let activationHeight):
    // The run is cancelled and nothing was planned. Show that a new migration waits for the upgrade,
    // and offer one once the wallet's tip plus one reaches `activationHeight`.
    break
}
```

`.replanned` is the only outcome once the wallet's tip plus one reaches activation. A plan proposed before a
restart that answers `.cancelledUntilNetworkUpgrade` can no longer be committed. For internal builds,
`setMigrationNetworkUpgradeGateBypass(_:)` makes the restart plan at every height.

## `ZcashError` gained a case — `migrationPausedUntilNetworkUpgrade`

`ZcashError` and `ZcashErrorCode` have a new case, `migrationPausedUntilNetworkUpgrade` (`ZRUST0159`), whose
payload is the NU7 activation height of the wallet's network. While the wallet's tip plus one is below activation,
the calls that plan, build, sign, store or rebuild a scheduled migration run throw it, and nothing is planned,
built, signed, stored or broadcast: `prepareNoteSplit`, `submitNoteSplit`, `proposeMigrationTransfers`,
`signAndStoreMigrationSchedule`, `refreshStaleMigrationTransfers`, `createUnsignedNoteSplitPCZTs`,
`storeSignedNoteSplitPCZTs`, `createUnsignedMigrationTransferPCZTs` and `storeSignedMigrationSchedulePCZTs`.
The reads, the proving and broadcast executors and the immediate lane are not affected. It is judged at the
wallet's own chain tip plus one, and a network with no NU7 activation height never throws it. The judgment needs that
tip, so a wallet that has none yet fails these calls with their rust error instead (sync first). That includes
`refreshStaleMigrationTransfers`, which used to answer the empty schedule for an account with no stored run, or
a terminal one, whatever the wallet's tip, and still does with `setMigrationNetworkUpgradeGateBypass(_:)` on or
on a network with no NU7 activation height. An exhaustive `switch` over either type stops compiling until it is
handled.

```swift
case .migrationPausedUntilNetworkUpgrade(let activationHeight):
    // Scheduled migration waits for the upgrade: show the pause rather than a failure, and offer the
    // migration again once the wallet's tip plus one reaches `activationHeight`.
    break
```

For internal builds, `setMigrationNetworkUpgradeGateBypass(_:)` turns the refusal off.

## `ZcashError` gained two cases — `rustMigrationAvailability` and `rustMigrationCancelRun`

`ZcashError` and `ZcashErrorCode` have two new cases, `rustMigrationAvailability` (`ZRUST0160`) and
`rustMigrationCancelRun` (`ZRUST0161`), each with the rust layer's message as its payload. `migrationAvailability()`
throws the first, notably for a wallet that has no chain tip yet on a network with an NU7 activation height, and
`cancelMigrationRun(accountUUID:)` throws the second. An exhaustive `switch` over either type stops compiling
until they are handled.

```swift
case .rustMigrationAvailability:
    // The wallet has not synced yet, so the migration's options cannot be judged: sync, then ask again.
    break
case .rustMigrationCancelRun:
    // The run could not be cancelled and is still stored: log it, and try again.
    break
```

Both calls are new requirements of `Synchronizer` with default implementations that throw, so a custom
conformer needs no change.

## `ZcashError` gained a case — `migrationSubmissionRefused`

`ZcashError` and `ZcashErrorCode` have a new case, `migrationSubmissionRefused` (`ZRUST0162`), whose payload is a
`TransactionSubmissionRefusal`: why a migration transaction cannot be valid in the next block, which is the one
after the higher of the wallet's chain tip and the latest block height of the server the transaction is about to
go to. `performMigrationBroadcast`, `submitNoteSplit` and `takeMigrationPreparation` throw it, and the
transaction they refuse is neither submitted nor recorded in the wallet. An exhaustive `switch` over either type
stops compiling until it is handled.

```swift
case .migrationSubmissionRefused(let refusal):
    switch refusal {
    case .wrongConsensusBranch, .expired:
        // The transaction can never be mined: sync, then crank `migrationAdvanceStep(accountUUID:)` again,
        // which says what becomes of the run (an interrupted one is cancelled, an expired transfer rebuilt).
        break
    }
```

The crank judges the run at the wallet's own chain tip, and the refusal is judged at the higher of that and the
server's height, so a wallet that is behind the server is offered the same instruction again until it has synced.

These calls also change how they reach the network, with no signature change. `performMigrationBroadcast` and
`submitNoteSplit` connect to the submission server and read its height before they take the transaction from the
wallet, so `ZcashError.migrationTorUnavailable` now arrives before the wallet is touched, and a server whose height
cannot be read yields `MigrationTransferResult.networkError(retryable: true)` with nothing submitted or recorded.
That includes `submitNoteSplit` before the NU7 upgrade has activated: it contacts the submission server first, and
only then is refused with `migrationPausedUntilNetworkUpgrade`, so ask `migrationAvailability()`, which makes no
network request, before calling it. `takeMigrationPreparation` makes one network request of its own, to the
synchronizer's lightwalletd server, and throws the request's error when it fails. With Tor enabled that request uses
a Tor group named after the transaction's txid, which is not the circuit the sync uses and is shared with no other
transaction; no change is needed in the app. See `CHANGELOG.md`.

## Every submission is checked against the next block

Every transaction the SDK submits is checked before it reaches a server, not only a migration's. That covers the
streams of `createProposedTransactions(proposal:spendingKey:)`, `createProposedTransactions(proposal:spendingKey:ovkPolicy:)`
and `createTransactionFromPCZT(pcztWithProofs:pcztWithSigs:)`, `Broadcaster.submit`, and the background resubmission
of a transaction that has not been mined. The SDK reads the latest block height of the server the transaction is about to go
to, on the connection it submits over, and refuses a transaction that cannot be valid in the next block, the one after the
higher of that height and the wallet's chain tip: one built for another consensus branch than that block's, which is what the NU7
activation does to a transaction created before it and not yet sent, or one that has expired by then. Nothing else changes for a
transaction that can be valid, apart from the extra request, and a normal send is never held back in the blocks before the
activation. Immediate migration remains available under this policy and follows the same normal transaction validity
checks. Use `migrationAvailability()` when offering the scheduled option; immediate migration needs no availability prerequisite.

A refusal is reported as the failure of the call, under the local code and the stable description of its
`TransactionSubmissionRefusal`, which no server sends. Nothing was submitted, and no block can include the transaction as it
is, so the caller syncs and creates it again. The sync matters: a wallet that is behind the server would build a transaction
that is refused again, and the refused one, which the wallet stored when it created it, returns its inputs to the spendable
balance only at its expiry height:

```swift
// Before
case .submitFailure(let txId, let code, let description):
    // A server rejected the transaction. Show `description`.
    break

// After
case .submitFailure(let txId, let code, let description):
    if code == TransactionSubmissionRefusal.wrongConsensusBranch.code || code == TransactionSubmissionRefusal.expired.code {
        // The SDK did not submit it: it cannot be valid in the next block. Sync, then create the transaction again.
    } else {
        // A server rejected the transaction. Show `description`.
    }
```

`Broadcaster.submit` reports the same refusal as `TransactionSubmissionOutcome.rejected(code:message:)` when every endpoint has
answered, none accepted the transaction and at least one refused or rejected it, so the check above applies to its `code` as well;
an endpoint still pending when `responseTimeout` ends makes the outcome `.timedOut` instead. When the server's height cannot be read,
nothing is submitted either. The height is the first request of a submission, so this is reported like any other failure to reach the
server, and a caller that handles that needs no change: a stream reports `TransactionSubmitResult.grpcFailure(txId:error:)` for the
transaction, with the ones after it `.notAttempted`, and an endpoint of `Broadcaster.submit` counts as unreachable. A transaction the
check cannot judge at all, because it does not parse or the wallet database is missing, is not submitted and ends a stream with
`ZcashError.rustCheckTransactionSubmittable` (below).

Three enums gained a case, so an exhaustive `switch` over any of them stops compiling until it is handled. `ZcashError` and `ZcashErrorCode` have
`rustCheckTransactionSubmittable` (`ZRUST0163`), whose payload is the rust layer's message: the transaction could not be judged, so it was
not submitted. `TransactionEncoderError` has `notSubmittable(_:)`, whose payload is the `TransactionSubmissionRefusal`; the
synchronizers and the broadcaster report a refusal as above, so it is not one a consumer meets from them.

```swift
case .rustCheckTransactionSubmittable:
    // The transaction was not submitted because it could not be judged. Log it, and try again.
    break
```

## The pool-migration surface rides the final engine

The Orchard→Ironwood migration group (never in a released SDK) is rewired onto the final engine
crates (`zcash_pool_migration` and `zcash_client_sqlite`'s pool-migration store). For integrators
tracking the unreleased surface:

- **The external-signer note-split pair went plural.** The engine builds N preparation
  transactions, not one split transaction, so
  `createUnsignedNoteSplitPCZT(accountUUID:) -> Data` is now
  `createUnsignedNoteSplitPCZTs(accountUUID:for:) -> [MigrationUnsignedTransferPczt]` (it also
  creates the run, persisted unsigned -- `schedule`, from `proposeMigrationTransfers`, identifies
  the cached plan to build from by its opaque `proposalHandle` when this call is the one creating
  the run; a stored non-terminal run resumes handle-free), and
  `storeSignedNoteSplitPCZT(accountUUID:_: Data)` is now
  `storeSignedNoteSplitPCZTs(accountUUID:_: [MigrationSignedTransferPczt])` (all-or-nothing; the
  returned `PreparedMigrationTransfer` is a storage receipt whose `pczt` really is a PCZT and whose
  `txid` is zeroed — the broadcastable value is served by the delivery lane). One signing ceremony still covers the whole
  migration together with `createUnsignedMigrationTransferPCZTs`.
- **`MigrationState.complete` is PER-RUN.** It means "the stored run is fully mined", never
  "nothing left to migrate": ask `proposeMigrationTransfers` whether anything remains (an empty
  schedule means no), and only then treat the account as done. Sequential runs are first-class — a
  new commit over a completed run starts the next one.
- **`MigrationState.readyToPropose` and `MigrationAttentionReason.syncRequiredBeforeNext` are
  removed** (not merely unreachable): the note split and the schedule commit atomically, so
  neither case ever had a real value to carry. This is source-breaking for an exhaustive `switch`
  over either enum — drop the corresponding `case`.
- **`includeResidual` is removed** from `proposeMigrationTransfers`, `restartCurrentMigrationStep`,
  and `refreshStaleMigrationTransfers`: the engine plans canonically and ZIP 318 keeps the residual
  in Orchard, so the parameter never had a real choice behind it. **`isSyncRequiredBeforeNextMigrationTransfer`
  is removed entirely** for the same reason: the note split and the schedule commit atomically, so
  a sync-required gate before the next transfer never had a use.
- **`refreshStaleMigrationTransfers(accountUUID:usk:)` really rebuilds expired transfers.** It
  rebuilds every EXPIRED transfer of the stored run in place: each rebuilt transfer re-spends the
  SAME funding note (recovered by nullifier identity, never an equal-value substitute) on a fresh
  schedule — a fresh memoryless delay from the current tip, a fresh canonical expiry, and a
  freshly drawn boundary anchor — and returns the run's full `MigrationSchedule` as stored AFTER
  the refresh (the current stored schedule when nothing had expired; empty when no run is stored
  or the run is terminal), persisted ALL-OR-NOTHING: a mid-refresh failure persists NONE of the
  batch's rebuilds, so a successful return's schedule is exactly what was atomically committed,
  never a partial batch. The rebuilt rows' fresh scheduled/expiry heights exist nowhere but in
  that returned schedule — re-display it and use it for every later consent echo; a pre-refresh
  copy fails the verified echo with `migrationPlanStale` from then on. `usk` is now
  `UnifiedSpendingKey?`: pass a spending key to sign each rebuilt transfer anew in-process, or
  `nil` for the external-signer (Keystone) lane, which leaves the rebuilt transfers awaiting their
  signature so the existing `createUnsignedMigrationTransferPCZTs` / `storeSignedMigrationSchedulePCZTs`
  ceremony re-serves and completes them. A `FundingNoteUnavailable`-class failure (the expired
  transfer's exact funding note was spent outside the migration) throws naming
  `restartCurrentMigrationStep` (cancel and re-plan the remaining balance) as the remedy.
- **Two new errors:** `migrationPlanStale` (ZRUST0128 — the schedule/note-split consent echo no
  longer matches what is about to be signed; the echo is VERIFIED, never inert display data.
  Recovery depends on when it fires: BEFORE a run is committed, the mismatch is against the
  previewed plan — propose again and re-display. AFTER a run is committed, the mismatch is
  against the stored run itself, and re-proposing cannot converge (proposals re-randomize and
  never touch the committed run) — instead re-read the current stored schedule, which
  `refreshStaleMigrationTransfers(accountUUID:usk:)` returns and the unsigned-transfer PCZT
  serve path works from, and re-display that) and `migrationProvingUnavailable` (ZRUST0127 —
  proving failed hard).
- **`MigrationTransferProposal.anchorHeight` is a reference height** (the proposal-time tip), not
  a commitment-tree anchor: ZIP 374 defers real anchors to proving time.

## The immediate migration lane leaves the engine

The immediate (single-transaction) Orchard→Ironwood migration is no longer proposed or tracked by
the migration engine's own schedule/commit machinery. It is now an ordinary send-max transfer that
the app executes through the normal transaction pipeline, with one new call to record the outcome:

- **`proposeImmediateMigration(accountUUID:) async throws -> MigrationSchedule` is now
  `proposeImmediateMigration(accountUUID:) async throws -> ImmediateMigrationProposal`.**
  `ImmediateMigrationProposal` carries an ordinary `Proposal` — feed it to
  `createProposedTransactions(proposal:spendingKey:)` (software accounts) or
  `createPCZTFromProposal(accountUUID:proposal:)` (Keystone accounts) exactly like any other
  transfer — plus the decoded `amount` (the net value crossing into Ironwood) and `fee`. There is
  no engine plan cache behind it: nothing about the returned proposal can go stale the way a
  `MigrationSchedule` preview can, and `signAndStoreMigrationSchedule` is not part of this lane (it
  remains for `proposeMigrationTransfers`'s gradual path).
- **New: `recordImmediateMigration(accountUUID:txid:) async throws`.** Call it after a successful
  broadcast (software or Keystone lane) so the platform migration state machine reports the sweep:
  `InProgress(0 of 1)` while unmined, then a quiet `NotStarted` once it mines. A MINED immediate
  sweep is CONSUMED — it is NOT surfaced as `Complete`, so there is nothing for the user to
  acknowledge and no per-run completion screen (the sweep zeroes the spendable Orchard balance, so
  the balance-gated "Migration Required" prompt does not re-offer unless new Orchard funds arrive
  later; an unmined sweep that expires likewise falls back to `NotStarted` so the prompt re-offers
  while funds remain). One row per account — a new record supersedes any previous one. Not
  broadcast-sensitive itself (no `migrationBroadcastDuringSync` guard): the actual broadcast already
  rides the guarded `createProposedTransactions`/`createTransactionFromPCZT` path.
- **`MigrationProgress` gains `isImmediate: Bool`** (additive — the public memberwise initializer
  defaults it to `false`, so existing `MigrationProgress(...)` construction sites keep compiling
  unchanged). It is `true` only while the immediate (send-max) lane's sweep is in progress and
  `false` for engine-tracked schedule runs, letting the app keep the immediate aftermath quiet (no
  per-transfer progress UI).
- **Removed** (internal welding surface, never reachable from outside the SDK):
  `ZcashRustBackendWelding.migrationProposeImmediateTransfers` and its FFI,
  `zcashlc_migration_propose_immediate_transfers`. Replaced by the general-purpose
  `proposeSendMaxTransfer(accountUUID:recipient:memo:orchardOnly:)` (called with `orchardOnly: true`
  and `recipient` set to the account's own address, `memo: nil`) — a plain "spend everything to one
  recipient" primitive the migration engine itself never touches.
- **`MigrationSchedule` itself is unaffected** and still backs `proposeMigrationTransfers` /
  `signAndStoreMigrationSchedule` (the gradual, privacy-path schedule).

## Residual locking and the run-count estimate join the migration group

The `Synchronizer` migration group gains three account-scoped requirements. Like the rest of the
group they come with protocol-extension defaults that throw an "unimplemented" `LocalizedError`, so
a custom `Synchronizer` conformer keeps compiling — but it must override them to offer the real
behavior (`SDKSynchronizer` does):

- **New: `lockMigrationResidual(accountUUID:) async throws -> Zatoshi`.** The "Lock balance" choice
  at migration `Complete`: locks every currently-spendable, not-already-locked legacy-Orchard note
  until explicit unlock and returns the total locked (`Zatoshi(0)` is legitimate — nothing was
  spendable). The lock never expires on its own; locked value leaves `PoolBalance.spendableValue`
  but stays in `PoolBalance.lockedValue` (and therefore in `total()`). Idempotent-additive:
  repeating the call locks (and reports) only notes that became spendable since. A concurrent-lock
  race throws (`rustMigrationLockResidual`, ZRUST0132) and may be retried.
- **New: `unlockMigrationResidual(accountUUID:) async throws -> Int`.** The release half: clears
  ALL of the account's output locks and returns the cleared count (safe — the SDK never creates
  proposal-scoped output locks). "Migrate anyway" over a locked residual composes as this call
  followed by `proposeImmediateMigration(accountUUID:)`; locked notes are excluded from note
  selection, so the unlock must come first.
- **New: `estimateMigrationRuns(accountUUID:) async throws -> MigrationRunEstimate`.** The rounds
  preview for the multi-round migration UI: how many migration RUNS ("rounds") migrating the whole
  spendable Orchard balance takes, per run both what it migrates and what preparing it costs, and
  the final residual that never migrates. External-signer session counts are a query on the result
  (`totalActions`/`totalKeystoneSigningSessions`), not a parameter. The zero-run estimate is a
  legitimate answer, not an error.
## `WalletInitMode` removed — `prepare()` derives the init flow

The `WalletInitMode` enum is gone. `prepare(with:walletBirthday:...)` no longer takes a
`for walletMode:` parameter — the SDK derives the flow itself:

- an account already exists in `data.db` → open the existing wallet;
- no account + a (past) birthday → **restore**: `recover_until` is set to the current chain tip, so
  the `[birthday … tip]` backfill is tracked as recovery (`SynchronizerState.isRecovering`);
- no account + `nil` birthday → **new wallet**: starts at a reorg-safe recent height, no recovery phase.

A deliberate re-scan is an explicit action — `rewind(_:)` — not an init mode. Update call sites:

```swift
// OLD:
try await synchronizer.prepare(with: seed, walletBirthday: birthday, for: .restoreWallet, ...)
// NEW:
try await synchronizer.prepare(with: seed, walletBirthday: birthday, ...)
```

## The live per-transaction migration status read joins the migration group

The `Synchronizer` migration group gains one account-scoped requirement. Like the rest of the
group it comes with a protocol-extension default that throws an "unimplemented" `LocalizedError`,
so a custom `Synchronizer` conformer keeps compiling — but it must override it to offer the real
behavior (`SDKSynchronizer` does):

- **New: `migrationTransactionStatuses(accountUUID:) async throws -> [MigrationTransactionStatus]`.**
  The live per-transaction detail view behind `migrationProgress(accountUUID:)`'s aggregate
  summary: every committed migration transaction's kind (preparation layer/index or transfer
  crossing), lifecycle state (`broadcast`/`mined` fold the engine's txid/mined-height payload into
  the matching case, so illegal combinations are unrepresentable — a MINED row's txid is NOT
  carried by the engine's own state model), scheduled/expiry heights, readiness, and next
  action/blocker, keyed by a stable id. A verbatim marshal of the engine's own
  `MigrationState::transaction_statuses`, mined-reconciled at read like every sibling; an empty
  array means no stored run or no transactions, not an error. New error code
  `rustMigrationTransactionStatuses` (ZRUST0135).

## The Keystone batch-signing bridge joins the migration group

The `Synchronizer` migration group gains four DB-free, account-free requirements — no
`accountUUID` parameter, since all four operate purely on caller-held PCZT bytes and a scanned
device response, never the wallet database or the migration engine. Like the rest of the group,
the three throwing members come with a protocol-extension default that throws an "unimplemented"
`LocalizedError`, so a custom `Synchronizer` conformer keeps compiling; the fourth
(`resetKeystoneSignBatchDecoder()`) is non-throwing and gets an inert no-op default instead
(mirroring `isMigrationSyncBlocked()`'s treatment). `SDKSynchronizer` overrides all four with real
behavior, forwarding straight to the rust backend rather than through the per-account migration
actor:

- **New: `buildKeystoneSignBatchQRParts(requestId:pczts:maxFragmentLen:) async throws -> [String]`.**
  Builds the animated multi-part QR frames for a Keystone batch-signing request covering `pczts`
  (preparation PCZTs first, then transfer PCZTs, in schedule order). Every PCZT is redacted for
  the batch-Signer role INSIDE this call before it reaches the wire — callers must NOT pre-redact,
  and must retain their own unredacted `pczts`: those bytes, in the SAME order, are what
  `applyKeystoneBatchSignatures(pczts:batchSignResponse:)` applies the device's signatures onto.
- **New: `resetKeystoneSignBatchDecoder() async`.** Discards any in-flight multi-part scan
  session. Only one decode session exists at a time; call this on scan-screen entry, retry, and
  exit. Non-throwing and infallible.
- **New: `decodeKeystoneSignBatchPart(_:expectedRequestId:) async throws -> KeystoneBatchDecodeResult`.**
  Feeds one scanned QR frame to the active (or freshly started) decode session. Returns the new
  public `KeystoneBatchDecodeResult` model: `complete`/`progress` while more frames are needed;
  once complete, the signatures-only response bytes (no PCZT is echoed by the device) and, when
  the response envelope carried it, the new public `KeystoneFirmwareVersion` — the ONLY way to
  learn the signing device's firmware version in this batch flow, since the "signed" PCZTs are
  reconstructed from caller-held bytes plus signatures, never from device-returned PCZT bytes. A
  request-id mismatch at completion throws (a stale/unrelated scan).
- **New: `applyKeystoneBatchSignatures(pczts:batchSignResponse:) async throws -> [MigrationSignedTransferPczt]`.**
  Applies the ceremony's Keystone batch signatures to `pczts`, positionally — `pczts` MUST be the
  SAME array, in the SAME order (including the SAME unredacted bytes), passed to
  `buildKeystoneSignBatchQRParts(requestId:pczts:maxFragmentLen:)`. Returns one signed PCZT per
  element, ready for the existing `storeSignedNoteSplitPCZTs(accountUUID:_:)` /
  `storeSignedMigrationSchedulePCZTs(accountUUID:_:)` calls.

New error codes `rustMigrationKeystoneBuildSignBatchQrParts` (ZRUST0136),
`rustMigrationKeystoneDecodeSignBatchPart` (ZRUST0137), and
`rustMigrationKeystoneApplyBatchSignatures` (ZRUST0138). Like the rest of the migration group, the
Closure/Combine wrapper synchronizers do not mirror these four members.

## The debug fast-reschedule endpoint is removed

`debugRescheduleMigrationTransfers(accountUUID:) async throws -> Int` (DEBUG/QA only) and its error
code `rustMigrationDebugRescheduleTransfers` (ZRUST0139) are gone before ever shipping in a release.
Its purpose — rewriting a committed migration schedule's transfer heights so real broadcast delivery
could be exercised without waiting out ZIP 318's privacy delay — is superseded on the engine side by
compressed test-network scheduling at commit time. There is no replacement; drop the call.

## Custom (regtest-style) networks and `NetworkType.regtest`

`NetworkType` gained a third case, `regtest`. **This is a source-breaking change for exhaustive
`switch` statements over `NetworkType`** — add a `.regtest` arm (or a `default`) when updating.

Custom networks let the SDK talk to a custom-parameter chain (for example a modified-mainnet
Ironwood testing backend) whose network upgrades activate at arbitrary heights:

- `ZcashNetworkBuilder.regtest(activationHeights:)` builds a regtest-identity network with the given
  `NetworkActivationHeights`. Network upgrades activate in order: a `nil` height means the upgrade
  has no height of its own and activates together with the next upgrade that has one, or not at all
  when no later upgrade has one. Heights that go backwards, an upgrade below an earlier one, are not
  registered, and `prepare` throws `ZcashError.customNetworkActivationOrder`. Mirror the `nuparams` of the node/`lightwalletd` you connect to.
- `ZcashNetworkBuilder.custom(base:activationHeights:)` combines a chosen base identity (address
  encoding + expected `chainName`, e.g. `.mainnet` for a modified-mainnet backend) with custom
  heights. On-disk databases still use the `regtest`-slot name prefix, so a custom network never
  collides with a real mainnet/testnet wallet in the same container.
- Server validation relaxes for custom networks: `ValidateServerAction` and
  `evaluateBestOf(endpoints:...)` skip the chain-name and consensus-branch-ID checks (the server of a
  modified chain may identify with its base chain's name and a nonstandard branch id). The
  Sapling-activation-height check still applies.
- Coinholder voting reads these heights for note selection but not for its delegation branch, which
  the voting crate derives from the base network alone. A round session opens only where the custom
  network's consensus branch at the round's snapshot height equals the base network's, and throws `VotingError` with `kind == .invalidInput` otherwise.
  The default regtest heights agree with voting only at snapshot 10: snapshots 1–9 and 11+ are
  rejected. For later regtest snapshots, explicitly configure the registered heights and actual node
  to select NU7 at the snapshot. Keep registered heights aligned with the actual node/lightwalletd
  `nuparams` because sync and spending use them. See "Voting on a custom network: only where the
  consensus branch agrees" above.

**Process-global registration and ordering.** The custom network's parameters are registered with
the Rust core **once per process** (the first `Initializer` created with a custom network does this).
Anything that resolves the custom network id before that registration — e.g. a
`DerivationTool(networkType: .regtest)` created before any `Initializer` — fails with
"custom network (id 2) used before it was configured", and key validators return `false`. Create the
`Initializer` first, or call `ZcashRustBackend.setCustomNetwork` yourself at startup. Registering a
**different** custom network later in the same process is a configuration bug: the newest values win
process-globally while earlier instances keep their own per-instance state (checkpoint sources,
constants), so the two desynchronize — the registration call reports this (and asserts in debug).

## `Synchronizer` gained `proposeSendMax`

`Synchronizer`, `ClosureSynchronizer`, and `CombineSynchronizer` each gained a new required method,
`proposeSendMax(accountUUID:recipient:memo:mode:)`, alongside the existing `proposeTransfer`. It
proposes a transaction that spends the maximum amount available in the account — as much as the new
`MaxSpendMode` allows — to a single recipient. The proposal draws on shielded funds only (Sapling,
Orchard, Ironwood); transparent balance is never selected and must be shielded first (see
`proposeShielding`). Unlike `proposeTransfer`, no `amount` is passed; the fee is already accounted
for by the returned proposal. Any external conformer of these protocols must implement the new
method.

## `ZcashError` gains `slipstreamEngineNotQuiescent` — some `SlipstreamSynchronizer` mutations can now refuse

`ZcashError` is a public enum, so an exhaustive `switch` over it stops compiling until the new case
is handled:

```swift
// Before: exhaustive over ZcashError's existing cases.
switch error {
case .rustCreateToAddress(let error):
    show(error.message)
// ... the rest of ZcashError's cases
}

// After: one more case to add.
switch error {
case .rustCreateToAddress(let error):
    show(error.message)
// ... the rest of ZcashError's cases
case .slipstreamEngineNotQuiescent:
    show("Still finishing the previous step — try again in a moment.")
}
```

The new case (`ZRUST0155`) is what `SlipstreamSynchronizer.importAccount`, `deleteAccount`,
`switchTo(endpoint:)` and `restartSync(at:)` now throw, and what `rewind(_:)` and `wipe()` now
fail their publisher with, when the engine could not confirm — within its bounded stop budget —
that its previous pass and its wallet writer had both stopped before the mutation. The wallet is
left exactly as it was found: nothing partial is written, nothing is deleted, no second handle is
opened. Where the operation stopped a running pass (`importAccount`, `deleteAccount`,
`switchTo(endpoint:)`, `rewind(_:)` and `wipe()`), the refusal restarts that pass before the error
is reported; `restartSync(at:)`, normally called when nothing is running, restarts a pass only if
one was. The SDK's own stall recovery meets the same refusal when it reopens the engine and reports
it as `.error(.slipstreamEngineNotQuiescent)` on the state stream alongside
`syncStalled(attempt:gaveUp: true)`. Retrying is the right response to a writer that is merely
slow, but the refusal clears only when the engine's own pass actually finishes, never on a timer: a
pass wedged inside a synchronous step keeps every later attempt refusing until it finishes, which
may never happen within the current process, and each attempt can take tens of seconds, because the
stop waits out its pass and writer budgets and the restart that follows a refusal can wait as long
again. Treat a refusal that persists across a few attempts as one that will not clear, and stop
retrying.

```swift
// Before: the mutation either succeeded or threw a rust/network failure.
try await synchronizer.deleteAccount(accountUUID)

// After: a live writer the engine could not account for is now a distinct, retriable case.
do {
    try await synchronizer.deleteAccount(accountUUID)
} catch ZcashError.slipstreamEngineNotQuiescent {
    // The account was NOT deleted. Surface a "still busy" message and retry once or twice; a
    // refusal that persists will not clear (see above).
} catch {
    // Existing handling.
}
```

`importAccount`, `switchTo(endpoint:)` and `restartSync(at:)` follow the same shape.
`rewind(_:)` and `wipe()` are Combine APIs, so the same case arrives as a publisher failure rather
than a thrown error:

```swift
synchronizer.wipe()
    .sink(
        receiveCompletion: { completion in
            if case .failure(ZcashError.slipstreamEngineNotQuiescent) = completion {
                // The wallet database was NOT deleted. Retry once or twice; a refusal that
                // persists will not clear (see above).
            }
        },
        receiveValue: { _ in }
    )
    .store(in: &cancellables)
```

`SlipstreamSynchronizer` is the only affected conformer; `SDKSynchronizer` does not use this engine
and never throws or fails with this case.

# Migrating from previous versions to v2.8.0-rc.1

## `prepare` now validates the seed against the existing wallet

If the wallet database already contains seed-derived account(s) and the seed passed to `prepare`
does not match them, `prepare` throws `ZcashError.initializerSeedMismatch` (`ZINIT0006`) instead of
silently opening the old wallet (which desynced the app's stored seed from the on-disk account).
Restoring a different wallet requires `wipe()` first. Wallets whose only accounts are imported
(hardware-wallet UFVKs) are exempt — there is no seed-derived account to compare.

## PendingDb is no longer used

PendingDb is no longer used. Wallet developers should take care about deleting
the database file since the SDK will no longer require it or any of the
information stored.

Failed transactions will be treated as "Expired-Unmined" instead. The SDK won't
track failures on its own. Wallet developers would have to account for those.

## The shielded voting API is back, with breaking changes

The shielded voting API was removed on 2.7.0-rc.1 and is restored here on the
Ironwood (NU6.3) stack. `VotingRustBackend`, the `Voting*` types and
`PirSnapshotResolver`/`PirSnapshotProbing`/`HTTPPirSnapshotProbe` are available
again, but the API is not the one that shipped before 2.7.0-rc.1: `zcash_voting`
absorbed orchestration the SDK used to drive step by step, and made the
intermediate steps private. Wallet developers upgrading from a pre-2.7.0-rc.1
version must make the changes below. Wallet developers coming from 2.7.0-rc.1,
where voting was absent, can adopt the API as documented.

### Voting hotkeys are no longer derived from the wallet seed

This is the change most likely to affect a shipped wallet.

A voting hotkey is now an app-owned random value. `generateHotkey` is a type
method that takes only a network, and returns a `VotingHotkey` carrying a
`storedSecret`, the `rawOrchardAddress` derived from it, and that address's
`addressIndex`:

```swift
let hotkey = try VotingRustBackend.generateHotkey(networkId: networkId)
// Persist hotkey.storedSecret. Nothing else in VotingHotkey needs storing.
```

**The application must persist `storedSecret`.** It cannot be re-derived from
the wallet seed, so restoring a wallet from its seed phrase does not restore the
ability to vote with a hotkey whose secret was lost, and any voting power already
delegated to that hotkey becomes unusable. The SDK does not store it for you.
Calling `generateHotkey` again produces an unrelated hotkey rather than
recovering the previous one.

Hotkeys derived from a wallet seed by an earlier SDK version do not carry over.
Every API that previously took a hotkey seed now takes the stored secret instead.

`VotingHotkey` no longer exposes `secretKey`, `publicKey` or `address`; upstream
dropped the public key, and the address is now the raw Orchard address bytes.

### Committing a vote is a single call

`buildVoteCommitment`, `signCastVote`, `buildSharePayloads` and `encryptShares`
are replaced by one `commitVote`, which builds the proof, signs the cast vote,
derives the helper-share payloads and persists the recovery state. It is
idempotent: calling it again for the same round, bundle and proposal returns the
persisted result rather than rebuilding the proof.

The encrypted shares it returns are the ciphertexts the vote proof commits to.
There is no longer a standalone share-encryption step, because shares encrypted
outside the commitment would not correspond to any vote.

### The voting network is chosen when the database is opened

`open` takes the network, and fixes it for the lifetime of the handle. The calls
that used to take a `networkId` of their own no longer do, so a round can no
longer be initialized — or a vote committed — against a network the handle
disagrees with.

```swift
// Before
try backend.open(path: dbPath)
try backend.initRound(roundId: roundId, networkId: networkId, snapshotHeight: h, ...)

// After
try backend.open(path: dbPath, networkId: networkId)
try backend.initRound(roundId: roundId, snapshotHeight: h, ...)
```

`initRound`, `commitVote` and `precomputeDelegationPir` drop their `networkId`
parameter, and `VotingDelegationKeyInputs` drops its `networkId` property — omit
it from the initializer call. `generateHotkey`, `generateDelegationInputs`,
`extractOrchardFvk` and `generateNoteWitnesses` are unaffected: the first three
are type methods with no handle, and the last one's `networkId` selects the
*wallet* database's consensus parameters, not the voting identity.

An unknown network id now throws from `open` rather than from each later call.
A custom (regtest) network takes its voting identity from the registered base
network, so a modified-mainnet chain votes with mainnet hotkeys and address
HRPs; `open` throws if `zcashlc_set_custom_network` has not run yet.

### Other API changes

- `decomposeWeight` is removed. It has no replacement: share construction is now
  entirely internal to the voting crate.
- `buildPczt` and `buildAndProveDelegation` take the hotkey stored secret in
  place of a raw hotkey address. `buildAndProveDelegation` additionally requires
  the sender FVK, seed fingerprint, account index and round name, which the
  voting crate now needs together in order to construct delegation keys.
- `markVoteSubmitted` requires the cast-vote transaction hash. A vote is recorded
  as submitted by persisting the transaction that carried it, so that a restarted
  wallet resumes polling for that transaction instead of rebuilding the vote.
- `recordShareDelegation` no longer accepts a nullifier. The voting crate derives
  it from the vote's recovery state, so a caller can no longer record a nullifier
  that disagrees with the share it belongs to.
- `storeCommitmentBundle` is replaced by `recordVcPosition`.
- `VotingBundleSetupResult` gained `droppedCount`, the number of notes the
  canonical bundling policy discarded. A non-zero value means the wallet holds
  voting notes that will not be voted with, which `eligibleWeight` alone does not
  reveal.
- `setupBundles` now rejects an empty note set instead of returning an empty
  bundle layout.
- Round identifiers must be 64 lowercase hexadecimal characters encoding a
  canonical Pallas field element. Shorter or non-canonical identifiers are
  rejected by `initRound`.
- Types that carry key material or note secrets — `VotingHotkey`,
  `VotingNoteInfo`, `VotingPczt` and `VotingDelegationKeyInputs` — now conform to
  `Undescribable`, so they render as `--redacted--` rather than exposing their
  contents through logging, string interpolation or reflection.

## `AccountBalance` gained an Ironwood pool

`AccountBalance` gains a public `ironwoodBalance` pool for the Ironwood (NU6.3) shielded protocol,
alongside `saplingBalance` and `orchardBalance`. Reading code keeps compiling, but any place that
enumerates the shielded pools by hand — totalling them, rendering a per-pool breakdown, deciding
whether a balance is fully shielded — needs to account for the third pool or it will silently
under-report once NU6.3 activates. The value stays zero until then.

`AccountBalance` and `PoolBalance` have no public initializer, so this cannot break construction in
your code; balances are only ever produced by the SDK.

## `Broadcaster` redesign (multi-server submission)

The `Broadcaster` API introduced in the 2.6.0-alpha tags has changed:

- Create APIs return `[CreatedTransaction]` (fields: `txId`, `raw` — non-optional, `expiryHeight`) instead of `[ZcashTransaction.Overview]`. The `.foundTransactions` event still emits overviews. A transaction created in a previous app session can be rebuilt for submission with `CreatedTransaction(overview:)`.
- `submit(_ rawTransaction: Data, to: LightWalletEndpoint)` is gone. Use:

```swift
let outcome = await synchronizer.broadcaster.submit(
    transaction: createdTransaction,
    to: endpoints           // [LightWalletEndpoint]; timing: defaults to SubmissionTiming.default
)
```

`submit` no longer throws — it returns a `TransactionSubmissionOutcome` (`accepted(by:)`, `rejected(code:message:)`, `unreachable`, `timedOut`, `notAttempted`, `cancelled`). Treat `timedOut` as pending: the transaction may still have been broadcast.

- Retry semantics: the endpoint list passed to `submit` is persisted as the transaction's retry plan. The SDK's background resubmission retries pending transactions through those endpoints (sequentially) instead of the synchronizer's default endpoint, and never auto-submits transactions created through `Broadcaster` that the app hasn't submitted yet. If the plan store cannot be read, background resubmission skips the affected transactions rather than falling back to the default endpoint. Transactions the store has no plan for at all — anything sent through `Synchronizer` rather than `Broadcaster`, including everything created before this release — keep the previous behaviour and are retried against the synchronizer's endpoint. Plans are kept until the transaction expires (so a chain reorg cannot detach a transaction from its recorded endpoints), and `Synchronizer.wipe()` deletes the plan database file.
- The retry plan is recorded before any network attempt and stays recorded when `submit` returns `.cancelled` or `.timedOut`: background resubmission may still broadcast the transaction later. Treat those outcomes as "outcome unknown", not as "not sent".
- `LightWalletEndpoint` now conforms to `Equatable`. If your app declared that conformance retroactively, remove your declaration.

## `Initializer.InitializationResult` gained `.seedNotRelevant`

`Initializer.InitializationResult` (returned by `Initializer.initialize` and `Synchronizer.prepare`) gained a new case, `.seedNotRelevant`, returned when the rust layer reports that the provided seed does not match the accounts already present in the wallet database. Any exhaustive `switch` over `InitializationResult` must add a case for it. `prepare`/`initialize` can now return `.seedNotRelevant` in situations where they previously returned `.success` over a mismatched database — handle it the same way you already handle `.seedRequired`.

## Unmined transactions past their expiry are reported as `.expired`

`ZcashTransaction.Overview.getState(for:)` now returns `.expired` for an unmined transaction whose
expiry height is non-zero and at or below the height you pass in, even when the wallet database's
`expired_unmined` flag has not been set. These transactions previously stayed `.pending`
indefinitely — most visibly sends that were unmined when the wallet migrated across a
consensus-rule change. Transactions with no expiry height (`0`) are unaffected and still report
`.pending` while unmined.

This is a behavioural change with no compile-time signal. Apps that key UI, retry, or bookkeeping off
`.pending` will now see those transactions move to `.expired`, which is the state they should already
have been in. Verify that your `.expired` handling is reachable and does something sensible; a
transaction can now arrive there without the database flag ever flipping.

## Already-accepted transactions no longer report a submit failure

`Synchronizer.createProposedTransactions` and `Synchronizer.createTransactionFromPCZT` emit
`TransactionSubmitResult.success` instead of `.submitFailure` when the submit RPC rejects a
transaction the server turns out to already hold. On a non-zero error code the SDK asks the same
lightwalletd whether the txid is in mempool or chain, and trusts that answer over the rejection.

Apps that surfaced every `.submitFailure` as a failed send will show fewer of them. If you matched on
specific error codes or message text to recognise "already in mempool" / "already in chain" yourself
(Zebra's `MempoolError::InMempool` and `AlreadyQueued`, zcashd's `RPC_VERIFY_ALREADY_IN_CHAIN`),
remove that special-casing — the SDK now resolves those cases before you see them.

## New wallets get a server-derived birthday

For `WalletInitMode.newWallet`, the birthday is taken from a lightwalletd tree state one reorg
horizon below the chain tip rather than from the bundled checkpoint, so first launch scans far less
history. `Initializer.walletBirthday` therefore reflects the server's tree state height, not a
checkpoint height, and the two will not agree. Apps that persist, display, or assert on the birthday
should read it back from the initializer after `prepare` instead of assuming a bundled checkpoint
value. If the server is unreachable the bundled checkpoint is still used.

# Migrating from previous versions to 0.20.0-beta
The `SDKSynchronizer` no longer uses `NotificationCenter` to send notifications.
Notifications are replaced with `Combine` publishers.

`stateStream` publisher replaces notifications related to `SyncStatus` changes.
These notifications are replaced by `stateStream`:
- .synchronizerStarted
- .synchronizerProgressUpdated
- .synchronizerStatusWillUpdate
- .synchronizerSynced
- .synchronizerStopped
- .synchronizerDisconnected
- .synchronizerSyncing
- .synchronizerEnhancing
- .synchronizerFetching
- .synchronizerFailed

`eventStream` publisher replaces notifications related to transactions and other stuff.
These notifications are replaced by `eventStream`:
- .synchronizerMinedTransaction
- .synchronizerFoundTransactions
- .synchronizerStoredUTXOs
- .synchronizerConnectionStateChanged

`latestState` is also new property that can be used to get the latest SDK state in a synchronous way.
`SDKSynchronizer.status` is no longer public. To get `SyncStatus` either subscribe to `stateStream` 
or use `latestState`. 

# Migrating from previous versions to 0.18.x
Compact block cache no longer uses a sqlite database. The existing database
should be deleted. `Initializer` now takes an `fsBlockDbRootURL` which is a 
URL pointing to a RW directory in the filesystem that will be used to store
the cached blocks and the companion database managed internally by the SDK.

`Initializer` provides a convenience initializer that takes the an optional
URL to the `cacheDb` location to migrate the internal state of the 
`CompactBlockProcessor` and delete that database. 

````Swift
    convenience public init(
        cacheDbURL: URL?,
        fsBlockDbRoot: URL,
        dataDbURL: URL,
        pendingDbURL: URL,
        endpoint: LightWalletEndpoint,
        network: ZcashNetwork,
        spendParamsURL: URL,
        outputParamsURL: URL,
        viewingKeys: [UnifiedFullViewingKey],
        walletBirthday: BlockHeight,
        alias: String = "",
        loggerProxy: Logger? = nil
    )
````

We do not make any efforts to extract the cached blocks in the sqlite
`cacheDb` and storing them on disk. Although this might be the logical 
step to do, we think such migration as little to gain since a migration
function will be a "run once" function with many different scenarios to
consider and possibly very error prone. On the other hand, we rather delete
the `cacheDb` altogether and free up that space on the users' devices since
we have surveyed that the `cacheDb` as been growing exponentially taking up
many gigabyte of disk space. We forsee that many possible attempts to copy
information from one cache to another, would possibly fail 

Consuming block cache information for other purposes is discouraged. Users
must not make assumptions on its contents or rely on its contents in any way. 
Maintainers assume that this state is internal and won't consider further
uses other than the intended for the current development. If you consider
your application needs any other information than the ones available through
public APIs, please file the corresponding feature request.

# Migrating from 0.16.x-beta to 0.17.0-alpha.x

## Changes to Demo APP
The demo application now uses the SDKSynchronizer to create addresses and
shield funds.
`DerivationToolViewController` was removed. See `DerivationTool` unit tests
for sample code.
`GetAddressViewController` now derives transparent and sapling addresses
from Unified Address
`SendViewController` uses Unified Spending Key and type-safe `Memo`

## Changes To SDK
### `CompactBlockProcessor`
`public func getUnifiedAddress(accountIndex: Int) -> UnifiedAddress?`
`public func getSaplingAddress(accountIndex: Int) -> SaplingAddress?` derived from UA
`public func getTransparentAddress(accountIndex: Int) -> TransparentAddress?`
is derived from UA
`public func getTransparentBalance(accountIndex: Int) throws -> WalletBalance` now
fetches from account exclusively
`func refreshUTXOs(tAddress: TransparentAddress, startHeight: BlockHeight) async throws -> RefreshedUTXOs`
uses `TransparentAddress`

### Initializer
Migration of DataDB and CacheDB are delegated to `librustzcash`

removed `public func getAddress(index account: Int = 0) -> String`


### Wallet Types
`UnifiedSpendingKey` to represent Unified Spending Keys. This is a binary
encoded not meant to be stored or backed up. This only serves the purpose
of letting clients use the least privilege keys at all times for every
operation.

### Synchronizer
`sendToAddress` and `shieldFunds` now take a `UnifiedSpendingKey` instead
of the respective spending and transparent private keys.
`refreshUTXOs` uses `TransparentAddress`

### KeyDeriving protocol
Addresses should be obtained from the `Synchronizer` by using the `get_address` functions
Transparent and Sapling receivers should be obtained by extracting the receivers of a UA
````Swift
public extension UnifiedAddress {
    /// Extracts the sapling receiver from this UA if available
    /// - Returns: an `Optional<SaplingAddress>`
    func saplingReceiver() -> SaplingAddress? {
        try? DerivationTool.saplingReceiver(from: self)
    }

    /// Extracts the transparent receiver from this UA if available
    /// - Returns: an `Optional<TransparentAddress>`
    func transparentReceiver() -> TransparentAddress? {
        try? DerivationTool.transparentReceiver(from: self)
    }
````

**Removed**
`func deriveUnifiedFullViewingKeys(seed: [UInt8], numberOfAccounts: Int) throws -> [UnifiedFullViewingKey]`
`func deriveViewingKey(spendingKey: SaplingExtendedSpendingKey) throws -> SaplingExtendedFullViewingKey`
`func deriveSpendingKeys(seed: [UInt8], numberOfAccounts: Int) throws -> [SaplingExtendedSpendingKey]`
`func deriveUnifiedAddress(from ufvk: UnifiedFullViewingKey) throws -> UnifiedAddress`
`func deriveTransparentAddress(seed: [UInt8], account: Int, index: Int) throws -> TransparentAddress`
`func deriveTransparentAccountPrivateKey(seed: [UInt8], account: Int) throws -> TransparentAccountPrivKey`
`func deriveTransparentAddressFromAccountPrivateKey(_ xprv: TransparentAccountPrivKey, index: Int) throws -> TransparentAddress`

**Added**
`static func saplingReceiver(from unifiedAddress: UnifiedAddress) throws -> SaplingAddress?`
`static func transparentReceiver(from unifiedAddress: UnifiedAddress) throws -> TransparentAddress?`
`static func receiverTypecodesFromUnifiedAddress(_ address: UnifiedAddress) throws -> [UnifiedAddress.ReceiverTypecodes]`
`func deriveUnifiedSpendingKey(seed: [UInt8], accountIndex: Int) throws -> UnifiedSpendingKey`
`public func deriveUnifiedFullViewingKey(from spendingKey: UnifiedSpendingKey) throws -> UnifiedFullViewingKey`

## Notes on Structured Concurrency

`CompactBlockProcessor` is now an Swift Actor. This makes it more robust and have its own
async environment.

SDK Clients will likely be affected by some `async` methods on `SDKSynchronizer`.

We recommend clients that don't support structured concurrency features, to work around this by  surrounding the these function calls either in @MainActor contexts either by marking callers as @MainActor or launching tasks on that actor with `Task { @MainActor in ... }`
