# Changelog
All notable changes to this library will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this library adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

# Unreleased

## Fixed

- `SDKSynchronizer` no longer asks the server for compact blocks above the last block of the range it is syncing.
  Near the chain tip it asked for up to 300 blocks that did not exist yet, so the sync could never finish against
  a server that refuses such a request as a whole (`OUT_OF_RANGE`) instead of sending the blocks it has. There is
  nothing to change at a call site.

# 9.2.0 - 2026-12-24

## Added

- `Synchronizer.lockMigrationResidual(accountUUID:sourcePool:)` and
  `Synchronizer.unlockMigrationResidual(accountUUID:sourcePool:)`, so the migration leftover can be locked and
  unlocked in Orchard or in Sapling.
- `TorClient.getExchangeRateUSD(timeoutMilliseconds:)`: one attempt at the ZEC/USD rate that ends within
  `timeoutMilliseconds` (30 seconds by default). Calls of `getExchangeRateUSD()` compile unchanged and now end
  within 30 seconds; they had no deadline of their own.

## Changed

- `unlockMigrationResidual(accountUUID:)` releases only the locks `lockMigrationResidual` placed on Orchard
  notes; it released every output lock of the account before.
- The `Synchronizer` requirements are now the two-argument forms. Callers of
  `lockMigrationResidual(accountUUID:)` and `unlockMigrationResidual(accountUUID:)` compile unchanged and act on
  Orchard, because these are now protocol extension methods that forward `.orchard`. A conformer or test double
  that implements only a one-argument form still compiles, but that method no longer satisfies a requirement; see
  MIGRATING.md.
- `TorClient.httpRequest(for:maxBytes:retryLimit:)`, and with it `Synchronizer.httpRequestOverTor(for:retryLimit:)`
  and `httpRequestOverTor(for:maxBytes:retryLimit:)`, end within `request.timeoutInterval`, the retries and the
  body included: 60 seconds for a `URLRequest` that does not set it. Starting Tor, when it is not running yet,
  is not included. Before, each of up to `retryLimit + 1`
  attempts had the Tor client's own connect, request and body deadlines. A caller that needs longer, for a large
  download, sets a longer `timeoutInterval`; see MIGRATING.md.
- `SlipstreamSynchronizer` and `SlipstreamEngine` run `zodl-slipstream` 0.10.0 (was 0.9.0; see its changelog,
  section "0.10.0"). The SDK's Tor circuits to an exit, those of `TorClient` included, can now use Tor's
  congestion control; there is nothing to change for it.
- With Tor on, `SynchronizerState.syncStatus` on `SlipstreamSynchronizer` becomes `.upToDate` when the blocks are
  scanned. The memos, sent outputs and fees of transactions that cannot spend a transparent output of the wallet
  are stored after that and announced by `SynchronizerEvent.foundTransactions`; before, they were fetched first.
  Code that reads transactions once at `.upToDate` must read them again on `foundTransactions`, and a
  synchronizer stopped at `.upToDate` fetches what is left after a later sync. With Tor off, `.upToDate` still
  comes after them; see MIGRATING.md.
- With Tor on, a transparent output found by those later fetches is locked until the server's answer shows whether
  it was spent, for 100 blocks at most. `AccountBalance.unshielded` counts it, and
  `Synchronizer.proposeShielding(accountUUID:shieldingThreshold:memo:transparentReceiver:)` leaves it out.
- `performMigrationBroadcast(accountUUID:_:options:)` and `submitNoteSplit(accountUUID:proposal:usk:options:)` on
  `SlipstreamSynchronizer` hold those later fetches back until they return. The server would otherwise be asked for
  the wallet's earlier transactions next to the new one, and could link them by their timing. With Tor on, a call
  can first wait for the fetches in progress to stop, a batch of 256 transactions at most. The check that throws
  `migrationBroadcastDuringSync` comes after that wait, and a call whose task is cancelled by then throws
  `CancellationError` and sends nothing.
- With Tor on or off, a request for the history of a transparent address that fails in transport is sent once more
  on a fresh connection and is then left for a later sync, and the sync goes on. `.upToDate` can therefore come
  with the history of one or two addresses not read yet.

## Fixed

- A lightwalletd connect over Tor (a server that is not an OHTTP gateway) gives up after at most two attempts of
  20 seconds, each on a fresh circuit; a stuck circuit could hold it for 90 seconds.
- The Orchard migration's broadcasts over Tor ride the synchronizer's Tor client, on isolated circuits, instead of a
  second Tor client in a `migration_tor` subdirectory of the Tor directory, which bootstrapped on its own. That
  subdirectory is deleted at the next migration broadcast over Tor; a wallet that makes none keeps it, unused. Two synchronizers of one Tor directory in the process share one Tor client too.
- A lightwalletd connect over Tor no longer holds the `TorClient` it connects from while it connects, so the other
  Tor calls of the synchronizer do not wait for it.
- The Tor connections of a transaction's group, opened to fetch it, are closed after 10 minutes; one stayed open
  for each transaction fetched for the life of the synchronizer.
- The ZEC/USD rate over Tor (`refreshExchangeRateUSD()`, `exchangeRateUSDStream`) is fetched again after a failed
  attempt, up to 3 attempts within 60 seconds, each on a fresh isolated client and, in `SlipstreamSynchronizer`,
  under a route lease of its own. No attempt starts once the rate is turned off. Within an attempt, an exchange that
  does not answer is cut before the attempt's deadline and counts as one failed source, so the others still give a
  rate. It made one attempt with no deadline before.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3702500.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3707500.json
````

# 9.1.0 - 2026-12-21

## Added

- `MigrationSourcePool` (`.orchard`, `.sapling`) and
  `Synchronizer.proposeImmediateMigration(accountUUID:sourcePool:)`. With `.sapling` it sweeps the account's
  spendable Sapling notes, and only those, to the account's own unified address in one transaction, so the value
  lands in Ironwood. The swept amount is visible on chain as it crosses pools, as with the Orchard sweep, and the
  transaction pays a ZIP 317 fee. It throws `rustProposalTransactionTooLarge` or
  `rustProposalShieldedActionLimitExceeded` when the Sapling notes do not fit one transaction. Building the
  transaction needs the Sapling proving parameters, which `createProposedTransactions(proposal:spendingKey:)`
  downloads.

## Changed

- The `Synchronizer` requirement is now `proposeImmediateMigration(accountUUID:sourcePool:)`. Callers of
  `proposeImmediateMigration(accountUUID:)` compile unchanged and get the Orchard sweep, because it is now a
  protocol extension method that forwards `.orchard`. A conformer or test double that implements only
  `proposeImmediateMigration(accountUUID:)` still compiles, but that method no longer satisfies a requirement: a
  call through `Synchronizer` reaches the default `proposeImmediateMigration(accountUUID:sourcePool:)`, which
  throws an error that is not a `ZcashError`, whose `localizedDescription` is
  "Synchronizer.proposeImmediateMigration(accountUUID:sourcePool:) has no default implementation. Override this
  member in your Synchronizer conformer to provide migration support." Implement the two-argument form instead.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3700000.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4770000.json
````

# 9.0.1 - 2026-12-21

## Fixed

- The state a `SlipstreamSynchronizer` sync pass starts with now reports `SynchronizerState.isSpendableMasked == true`,
  with spendable balances masked, whenever the pass starts without a confirmed chain tip: after a stop longer than the
  chain-tip freshness window, after a server switch, after `restartSync(at:)`, after the synchronizer's own recovery
  from a stalled sync, and on the first start of a new or restored wallet. It previously still reported the earlier
  unmasked balances with `isSpendableMasked == false`, although `SlipstreamSynchronizer.getAccountsBalances()`
  already returned masked balances at that moment. No call-site change is needed.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3690000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3697500.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4760000.json
````

# 9.0.0 - 2026-12-18

## Added

- The sync's own UTXO refresh also finds the unspent coins sent to the wallet's post-quantum transparent receivers, as
  librustzcash's sync does. After it refreshes the transparent UTXOs, it asks a light wallet server that advertises
  post-quantum transparent support (lightwallet-protocol v0.7.0) for the unspent coins of every post-quantum
  receiver each account watches, from NU8 on, or from the account's birthday when that is later. On a network where
  NU8 does not activate, and with a server that does not advertise that support, it asks nothing. Storing a coin can
  make the wallet watch more receivers, which it then asks about in the same pass, in up to 32 queries per account;
  the rest continues on the next sync. The coins it finds count in `AccountBalance.quantumSafeBalance`;
  `SynchronizerEvent.storedUTXOs` still reports transparent UTXOs only. A reply that does not answer the query (a
  coin below its start, one paying a receiver it did not name, or one it cannot check) is not stored and ends that
  account's refresh until the next sync. Failures are logged without addresses and do not fail the sync. Asking
  reveals each post-quantum receiver's lookup address to the server: an account's query names all of its
  post-quantum lookup addresses together, and a later query in the same pass names those it came to watch since.
  The queries are sent the same way the transparent refresh sends its own, each on its own Tor circuit when Tor is
  on. With Tor mode on and no OHTTP gateway, it sends none, because the SDK does not send the refresh's UTXO queries
  over its direct Tor connection.
- The sync finds payments to the wallet's post-quantum transparent receivers. It asks the light wallet server
  for each receiver's history from NU8 on: the wallet asks for none before NU8, as no such payment can exist. A pass
  answers up to 500 of the history requests per address, about 60,500 blocks, and a wallet further behind
  continues on the next pass. It asks
  only a server that advertises post-quantum transparent support (lightwallet-protocol v0.7.0). With Tor mode on,
  it fetches the history through a light wallet server reached directly over Tor too, each request on a Tor
  circuit of its own, isolated from the wallet's other requests, and within the same limits as without Tor.
  Through an OHTTP gateway it is fetched, with Tor on too. With a server that does not advertise that support, or
  on a custom network registered without an NU8 height, it asks nothing and records nothing, so a later sync with a
  supporting server finds the payments. Asking reveals each post-quantum receiver's address to the server, as
  asking about a transparent address does. Each request to the server covers at most 121 blocks, however far behind
  the wallet is, which bounds what one reply can cost. A window of blocks whose reply holds more than 12,100
  transactions is fetched again in smaller pieces, down to one block, so that a receiver paid that much
  inside one window still syncs. The sync logs and does not throw the five new errors of this
  work: `ZcashError.rustNotifyAddressChecked` (`ZRUST0204`), `rustStorePostQuantumHistory` (`ZRUST0205`),
  `rustPostQuantumHistoryTransactionInvalid` (`ZRUST0206`, a reply with a transaction that cannot be parsed),
  `compactBlockProcessorPostQuantumHistoryReplyTooLarge` (`ZCBPEO0026`, a reply with more bytes of
  transactions than the blocks it asks about can hold, 2,000,000 bytes a block, each transaction counting as at
  least 20 bytes, so too many tiny or empty transactions raise it too) and
  `compactBlockProcessorPostQuantumHistoryTransactionTooLarge` (`ZCBPEO0027`, a reply with a transaction
  longer than the largest block, 2,000,000 bytes). None of the reply is stored after any of the last four.
- `DerivationTool.isPostQuantumTransparentAddress(_:)` (SPI group `QuantumSafe`) takes the `Recipient`
  the app pays and tells whether paying it goes to a post-quantum transparent output: a unified recipient
  of the tool's network with a post-quantum P2SH receiver and no Orchard or Sapling one. A transparent,
  Sapling or TEX recipient is never post-quantum. It reads no wallet and does not say whether
  NU8 is active. Such a payment needs NU8 and cannot carry a memo, and its amount must be at least 57
  zatoshis. A Keystone or Ledger account cannot pay it yet. The recipient's wallet finds the funds only through
  a light wallet server that supports post-quantum transparent addresses.
- `ZcashError.customNetworkActivationOrder` (`ZINIT0007`) is the error of a custom network whose
  activation heights go backwards, an upgrade's height below an earlier upgrade's. The Rust core
  refuses such a network. `SDKSynchronizer.prepare` and `SlipstreamSynchronizer.prepare` throw it,
  and so does each throwing method of `OrchardMigration` built for that network. Its message names
  no heights.
- `WalletSeed` is a wallet seed held in memory the SDK wipes when it is released, and redacted in
  `description`, `debugDescription`, `dump` and reflection. Build it with `WalletSeed(bytes:)`, which
  copies the bytes and does not wipe them, so your own array stays in memory until you overwrite it.
  `provisionQuantumSafeReceivers(accountUUID:seed:)` (SPI group `QuantumSafe`) takes it.
- `ZcashError.rustQuantumSafeConditions` (`ZRUST0181`) is the error of reading the Quantum Safe conditions
  from the wallet. `quantumSafeMovableFunds(accountUUID:)` and `quantumSafeConditions(accountUUID:)`
  throw it for an account the wallet does not know, or when the wallet cannot be read. `quantumSafeAvailability(accountUUID:)` never throws it: in
  the same cases it reports `.notSupported`.
- `Zip317.marginalFee(networkType:targetHeight:)` and `Zip317.minimumFee(networkType:targetHeight:)`
  return the ZIP 317 marginal and minimum fee for a transaction expected to be mined at
  `targetHeight` on `networkType`, from librustzcash. For a transaction built now, pass the block
  after the chain tip. They follow the ZIP 2009 fee reduction. They throw the new
  `ZcashError.rustZip317Fee(_:)` (`ZRUST0164`) when `targetHeight` is negative or above
  `UInt32.max`, or when the Rust layer does not know the network.
- `Zip317.quantumSafeCoinSpendFee(networkType:targetHeight:)` (SPI group `QuantumSafe`) returns the
  ZIP 317 fee of a transaction that spends one post-quantum transparent coin in full to one
  transparent address: 53,000 zatoshis from the ZIP 2009 height, and 10,000 zatoshis from NU8
  (mainnet 3,685,000, testnet 4,726,000), where ZIP 317 Revision 3 counts a post-quantum input's
  bytes at a fifth of their size. A shielded destination or shielded change costs more. It does
  not need librustzcash's post-quantum wallet support and does not throw
  `ZcashError.quantumSafeNotSupported`. It throws `ZcashError.rustZip317Fee(_:)` like
  `Zip317.marginalFee(networkType:targetHeight:)`.
- `NetworkActivationHeights.nu8`: the NU8 activation height of a custom (regtest) network, `nil` (not activated)
  by default and in `allActiveFromGenesis`.
- The draft Quantum Safe API (SPI group `QuantumSafe`), on `Synchronizer`, `ClosureSynchronizer` and
  `CombineSynchronizer` and implemented by `SDKSynchronizer`, `SlipstreamSynchronizer`,
  `ClosureSDKSynchronizer` and `CombineSDKSynchronizer`. Availability, movable funds, the conditions, the
  provisioning of post-quantum receivers, the account's post-quantum address, the move fee, the move
  proposal and its submission all work:
  - Types `QuantumSafeAvailability` (`.available`, `.notSupported`), `QuantumSafeAddress`,
    `ShieldedPool` (`.sapling`, `.orchard`, `.ironwood`),
    `QuantumSafeMoveSource` (`.shielded(ShieldedPool, QuantumSafeMoveAmount)`, `.transparent`),
    `QuantumSafeMoveAmount` (`.amount(Zatoshi)`, `.max`), `QuantumSafeMoveProposal` and
    `QuantumSafeMovableFunds`.
  - `quantumSafeAvailability(accountUUID:)` returns `.available` only when the account is derived from the
    wallet's seed and NU8 is active at the block after the chain tip, on any network: on mainnet, from NU8's
    activation at height 3,685,000. For an account the wallet does not know, or before the wallet has
    scanned, it returns `.notSupported`.
  - `quantumSafeMovableFunds(accountUUID:)` returns the spendable value of each shielded pool and of the
    transparent funds, leaving out what is zero: an account with nothing spendable gets no pools and
    `transparent == nil`. The transparent value is what a move can spend now, under the
    transfer confirmations policy the move selects every input under, so it can be below
    `AccountBalance.unshielded`, which counts outputs at any confirmation depth, and below what shielding
    could spend, which a lower confirmations policy governs. It is never above `AccountBalance.unshielded`.
    Freshly received transparent funds become movable only once they meet the transfer confirmations policy:
    a coin the wallet paid itself needs its trusted confirmations (3), any other coin its untrusted ones (10),
    whatever its zero-confirmation shielding allowance. Until the wallet has refreshed its
    chain tip after launch, the balances report nothing as spendable and this call lists nothing. It
    throws the new `ZcashError.quantumSafeNotSupported` (`ZQSAFE0001`) where no move can happen: an
    account not derived from the wallet's seed (Ledger, Keystone, view-only), which does not change, and
    before NU8, which passes; until the wallet knows the chain tip, for example before its first sync,
    every account counts as before NU8. A failure to read the wallet is thrown as it is.
    Every source with a non-zero spendable value is listed, including one too small to deliver anything after the network fee; a caller
    that wants to leave such sources out applies its own threshold, using
    `quantumSafeMoveFee(accountUUID:sources:)` and `Zip317.quantumSafeCoinSpendFee(networkType:targetHeight:)`.
  - `AccountBalance.quantumSafeBalance` (a `PoolBalance`, SPI group `QuantumSafe`) is the account's
    post-quantum transparent balance, read from the same summary as the other balances: the value of the
    post-quantum coins the wallet holds for the account, split into spendable and pending values the
    way a payment selects coins. A coin whose receiver key the wallet holds is in `spendableValue` from
    its 10th confirmation (the confirmation policy's untrusted confirmations, which a payment needs
    before it spends a transparent coin) and in `valuePendingSpendability` before that, even under
    a policy that allows zero-confirmation shielding. A coin the wallet paid itself, as a Quantum Safe
    move's coin is, counts as change: it is in `spendableValue` from its 3rd confirmation (the trusted
    confirmations) and in `changePendingConfirmation` before that.
    A post-quantum coin worth no more than the ZIP 317 marginal fee (1,000
    zatoshis, as post-quantum coins exist only from NU8) is in neither `quantumSafeBalance` nor `unshielded`. The sync finds post-quantum coins
    only from a light wallet server that supports post-quantum transparent addresses. Through one reached directly over
    Tor it finds them through the history of their payments; only its UTXO refresh asks nothing there. Coins it has
    not found are not in the value. Shielding never spends it, and it is not
    part of `AccountBalance.unshielded`. A Quantum Safe move counts in it as `changePendingConfirmation` from the
    moment `submitQuantumSafeMove(_:spendingKey:)` returns until its coin has 3 confirmations. While the wallet
    has not refreshed its chain tip, its spendable value is reported as `valuePendingSpendability`, as
    for the shielded pools. While `SlipstreamSynchronizer` restores a wallet, it reports each account's
    whole balance in one shielded pool, post-quantum coins included, and `quantumSafeBalance` is zero.
  - `quantumSafeConditions(accountUUID:)` returns the type `QuantumSafeConditions` (`isSeedAccount`,
    `isUpgradeActive` and `allHold`), the two conditions behind availability as the wallet reports them.
    The network is not a condition. Availability is `.available` exactly when both hold. It throws for an account the wallet does not know
    and when the wallet cannot be read. It has Closure and Combine variants, and the default for a
    conformer throws `ZcashError.quantumSafeNotSupported` (`ZQSAFE0001`). `QuantumSafeConditions` has a public
    initializer, `init(isSeedAccount:isUpgradeActive:)`, for tests and app-side simulators.
  - `quantumSafeAddress(accountUUID:)` returns the account's post-quantum transparent address, a unified
    address whose only receiver is post-quantum transparent. When the wallet has issued none for the account,
    the call issues one from the receivers stored for the account. Once one
    is issued, every call returns that same address, whether or not it has been paid: the call never issues a
    second one. It needs no seed. Like any transparent address, its balance and the payments to it are public
    on the blockchain. The sync finds payments to this address only from a light wallet server that supports
    post-quantum transparent addresses. Through one reached directly over Tor it finds them through their history;
    only its UTXO refresh asks nothing there. Payments it has not found do not appear in balances or history. It
    throws
    `ZcashError.rustQuantumSafeAddressReceiversNotProvisioned` (`ZRUST0189`) when the account's post-quantum
    receivers are not set up: call `provisionQuantumSafeReceivers(accountUUID:seed:)`, then try again;
    `rustQuantumSafeAddressScanRequired` (`ZRUST0188`) when the wallet does not know the chain tip yet, as
    before its first sync: sync, then try again; `rustQuantumSafeAddressWindowFull` (`ZRUST0190`) when every
    post-quantum receiver of the account's issue window is already used, so the wallet has none left to issue,
    which can happen only before the account's address is issued; `rustQuantumSafeAddressAccountNotFound`
    (`ZRUST0187`) for an account the wallet does not know; and `rustQuantumSafeAddress(_:)` (`ZRUST0191`),
    with a redacted message, when the wallet cannot be read or written. Nothing is issued when it throws. It
    has Closure and Combine variants.
  - `proposeQuantumSafeMove(accountUUID:sources:)` proposes the move and returns a `QuantumSafeMoveProposal`:
    `amountsBySource` is the value of the notes and coins the move spends from each requested source, change
    included, `networkFee` its fee, and `amountReceived` what arrives at the account's post-quantum transparent
    address. `submitQuantumSafeMove(_:spendingKey:)` (returning the same `AsyncThrowingStream` of
    `TransactionSubmitResult` as `createProposedTransactions`) creates the transaction of such a proposal and
    submits it. A `QuantumSafeMoveProposal` made with its public initializer cannot be submitted: the call
    throws `ZcashError.quantumSafeMoveProposalNotSubmittable` (`ZQSAFE0002`). Equality of
    `QuantumSafeMoveProposal` covers the proposal the SDK built, so a proposal is not equal to a hand-built
    one with the same amounts.
  - What a move does on the blockchain and costs: it is one version 7 transaction that spends the chosen
    sources and pays the account's post-quantum transparent address. The network fee is taken out of the
    moved amount, not added to it, so the address receives `amountReceived`, which is less than what leaves.
    Whatever the notes selected for an exact amount hold beyond it returns to the account as change in an
    Ironwood note. A move pays only if what arrives is above the smallest amount a post-quantum output can
    carry. The moved amount is public on the blockchain.
  - `quantumSafeMoveFee(accountUUID:sources:)` returns the fee `proposeQuantumSafeMove(accountUUID:sources:)`
    would charge for the same sources and amounts, as its coin selection would choose them; the fee can
    differ between amounts from the same source. It has Closure and Combine variants.
  - `proposeQuantumSafeMove(accountUUID:sources:)` and `quantumSafeMoveFee(accountUUID:sources:)` throw,
    for the refusals of a move (`quantumSafeMoveFee` throws only the ones its coin selection can reach; it never
    throws `rustQuantumSafeMovePaymentBelowDustThreshold` or `rustProposalInsufficientFunds`, and answers for a
    move that would pay only the fee or a dust payment): `ZcashError.rustQuantumSafeMoveNoReceiver` (`ZRUST0194`) while the
    account's post-quantum receiver is not set up, `rustQuantumSafeMoveNoIronwoodReceiver`
    (`ZRUST0195`) when change has no Ironwood receiver to return to,
    `rustQuantumSafeMovePaymentBelowDustThreshold` (`ZRUST0196`) when what arrives would be below that
    smallest amount, `rustQuantumSafeMoveInsufficientSource` (`ZRUST0197`) when a shielded source cannot give
    the amount asked for or holds notes that are not spendable yet,
    `rustQuantumSafeMoveExactLegacyUnsupported` (`ZRUST0198`) for an exact amount of transparent funds, which
    can only move in full, `rustQuantumSafeMoveShieldingIncomplete` (`ZRUST0199`) when the move would leave
    transparent funds behind that are worth moving, `rustQuantumSafeMoveIncompatibleTxVersion` (`ZRUST0200`)
    when NU8 is not active at the next block, and `rustQuantumSafeMove(_:)` (`ZRUST0201`), with a redacted
    message, for any other failure. A wallet that must scan further throws `rustProposalScanRequired`, and
    `proposeQuantumSafeMove` throws `rustProposalInsufficientFunds` when the selection cannot cover the fee,
    as any proposal does. Sources that name
    one shielded pool twice throw `quantumSafeMoveDuplicateSource` (`ZQSAFE0003`), and an exact amount below
    zero `quantumSafeMoveInvalidAmount` (`ZQSAFE0004`), before the wallet is read.
  - librustzcash sets up each seed-derived account's post-quantum receiver itself, as ZIP 333 specifies, with its
    spending key registered, on every network: whenever `prepare(with:walletBirthday:name:keySource:)` opens the
    wallet with the seed, for every account the seed derives, and when `prepare` creates the account.
    `quantumSafeAddress(accountUUID:)` reads the receiver from the wallet, and the registered key makes the
    post-quantum coins it receives spendable. An account of a wallet an earlier SDK version created has no receiver
    until the wallet is prepared with the seed. `provisionQuantumSafeReceivers(accountUUID:seed:)`
    (`seed: WalletSeed`) asks librustzcash to set up the account's receiver for a wallet prepared without the seed:
    call it when `quantumSafeAddress(accountUUID:)` reports that the account's receivers are not set up. A wallet
    prepared with its seed needs no call to it, and a repeated call changes nothing. The seed must be the one the
    account was derived from: it is checked against the account before librustzcash is given it, and it is never
    logged or put in an error. It throws `ZcashError.rustProvisionQuantumSafeReceiversAccountNotFound` (`ZRUST0182`) for
    an account the wallet does not know, `rustProvisionQuantumSafeReceiversNotSeedAccount` (`ZRUST0183`) for an
    account not derived from a seed (Ledger, Keystone, view-only), `rustProvisionQuantumSafeReceiversSeedMismatch`
    (`ZRUST0184`) for another seed, `rustProvisionQuantumSafeReceiversDerivationRefused` (`ZRUST0185`) when the
    account still has no receiver with a registered key after librustzcash's setup, and
    `rustProvisionQuantumSafeReceivers(_:)` (`ZRUST0186`), with a redacted message, when the wallet cannot be read
    or librustzcash fails to set up the receivers. librustzcash sets them up in one database transaction, so a call
    that fails while setting them up stores none of them. It has Closure and Combine variants: the
    Closure form is `completion: @escaping (Error?) -> Void`, and the Combine form returns
    `CompletablePublisher<Error>`, as `start(retry:)` does.
  - `ZcashTransaction.Overview.quantumSafeMoveValue` is the value that arrived at the account's post-quantum
    address when the transaction is a move to Quantum Safe, and `nil` for every other transaction. A transaction
    is a move when value arrived at that address, none of the account's post-quantum coins was spent, and the
    account paid nothing but the fee. A payment to someone else, a spend of post-quantum coins and a payment
    received at the post-quantum address are not moves. For a move `value` is just the negated fee, so show this
    amount, and present the transaction as a Quantum Safe move ahead of what `poolCrossingValue` and `zip318Kind`
    report.
  - `Proposal` is `Sendable`.
  - A conformer that does not implement these members inherits defaults that report not supported:
    `quantumSafeAvailability(accountUUID:)` returns `.notSupported`, and the other members throw
    `ZcashError.quantumSafeNotSupported` (`ZQSAFE0001`), `quantumSafeMovableFunds(accountUUID:)`
    included, although the SDK's synchronizers return movable funds.
  - Post-quantum transparent funds are reported by `AccountBalance.quantumSafeBalance`, not in
    `AccountBalance.unshielded`, and shielding never spends them.
- Post-quantum OHTTP (experimental; `zodl-ohttp-client` 2.7.0). A key
  configuration that offers the hybrid suite MLKEM1024-P384 is sealed under it; one without it is read and
  sealed exactly as before (the same 33-byte key, the same bytes on the wire). A call's retry after a
  freshness refusal is sealed under the suite of its first attempt or not at all. Hybrid requests take a
  context from a per-process pool of up to 16 sender contexts prepared ahead on utility-QoS background
  threads (dropped on a key change, after 5 minutes, never persisted; inline sealing when the pool is
  empty): `OHTTPEndpoints.warmSenderPool()`, `clearSenderPool()` and `senderPoolStats()` (counts only).
  Optional post-quantum values of `OHTTPNetworkConfiguration`: `signingPublicKeyV2Ed25519`,
  `signingPublicKeyPQ` (and the successor pair `signingPublicKeyV2Ed25519Next`, `signingPublicKeyPQNext`),
  `minSigningGeneration`, `pqFloor` (`none` or `pq1`, either case) and `relayWeightsPublicKeyPQ`.
  The version 2 key-configuration envelope (Ed25519 and SLH-DSA-SHA2-256s, with an anti-rollback state) is
  off by default: `OHTTPConfiguration.envelopeV2StateDirectory` (created with complete-until-first-
  authentication protection, excluded from backups) and a network's version 2 keys turn it on for that
  network, which then fetches and accepts only the
  version 2 envelope (never the version 1 one, from the relay or DNS) and seals under the higher of its `pqFloor` and the floor the
  envelope signs (`pq1`: only the hybrid suite).
  This covers the SDK's own OHTTP transport (the light client calls through the gateway and their key fetches) and
  the routes the Slipstream engine makes on its own (the sync, the anchor lookup, voting): the engine reads the
  version 2 envelope through the SDK's own verifier of the network (one verification budget and one anti-rollback
  state per network for both), seals under the same floor, and prepares hybrid contexts in a pool of its own, which
  `clearSenderPool()` empties too (a running sync refills it as it seals). The version 2 settings reach the engine
  once `OHTTPEndpoints.configure(_:)` accepted the whole configuration, and again before each sync start, anchor
  lookup and voting session: a sync session that is running keeps the settings it started with, and the next one
  uses the new ones, so configure before the first sync. Once the engine has a network's verifier it keeps it for
  the process: `configure(_:)` then refuses any other post-quantum settings for that network and any configuration
  without them, `nil` included (`ZcashError.ohttpConfigurationInvalid` naming `signing_pubkey_v2_ed25519`), until
  the app restarts; a planned key rotation uses the successor pair.
  A failure of the version 2 envelope's anti-rollback state (it cannot be read or written) ends a key fetch at
  its first source with `OHTTPError.envelopeStateError`: no other relay and no DNS resolver is asked, since only
  the app can repair the state. The engine's sync fails the same way, as
  `ZcashError.rustSlipstreamOhttpEnvelopeStateFailed(_:)` (`ZRUST0192`, carrying an `OHTTPEnvelopeV2StateStatus`).
  The error is attributed by the state's status as it is at each poll while the sync is in its error state (a write
  failure only the engine met stays `rustSlipstreamSyncFailed`).
  `OHTTPEndpoints.envelopeV2StateStatus(for:)` reads the state (shared by the SDK and the engine) and
  `OHTTPEndpoints.resetEnvelopeV2State(for:)` repairs one that cannot be read by removing its file: the network then
  fetches its key configuration afresh, with the release's floors and keys alone until the next envelope is
  accepted. The SDK never resets the state by itself. A reset it refuses (the network does not read the version 2
  envelope, the state reads, holds the other network's state, or its storage fails) throws `ZcashError.rustOhttpEnvelopeV2StateReset(_:)`
  (`ZRUST0193`).
  Sender-context pool policy: up to 16 contexts per network, filled after OHTTPEndpoints.warmSenderPool() (the app's
  foreground; a sync start calls it) and refilled only when a request asks it for one, at most 2 fill
  threads on devices of up to 4 cores (else 4), contexts expire 5 minutes after their preparation by the
  monotonic or the wall clock (the time a device was suspended counts) and are dropped when a context is taken, before a
  refill, at clearSenderPool() and senderPoolStats(), and at once on a key change; clearSenderPool() (the app's
  background) empties it, stops a refill that is running and stops refilling until the next warm. The version 2
  envelope is also read from DNS (its manifest and parts, through the same verifier, budget and
  anti-rollback state); the version 1 DNS record is never read for such a network. The key
  configuration read cap is 96 KiB (the version 2 envelope's limit). OHTTPEndpoints.configure(_:) refuses `pqFloor`
  `pq1` on a network without the version 2 envelope on, version 2 keys without `envelopeV2StateDirectory`, and a
  `minSigningGeneration` without the key pair or above its generations; a configuration it refuses leaves the one
  installed before in place, version 2 settings included. A DNS resolver gets one key-fetch timeout for the manifest
  and all the parts together. The new API is marked Experimental in their documentation.
- Version 2 relay weights (experimental): on a network with the version 2 envelope on and a
  `relayWeightsPublicKeyPQ`, the relay weights object a policy version 2 envelope carries (Ed25519 and ML-DSA-87,
  checked on its own) sets the shares of the network's relays and may exclude relays: no request of any kind (post,
  key configuration fetch) goes to an excluded relay while a valid object excludes it, and with every relay excluded
  the key configuration comes from DNS. Its state (the newest object and the rollback floor, which refuses an older
  object across restarts) is kept in `ohttp-relay-weights-v2-<network>.bin` in `envelopeV2StateDirectory` (mode 0600).
  Without the key, with a malformed one, without the network's `relayWeightsPublicKey` or without the version 2
  envelope, the relays work exactly as before (a log line names the field); a state file that cannot be opened or
  written is logged and the state works from memory, never failing a request. The sealing and envelope benchmark
  entry points exist only in a library built with the `device-benchmarks` feature (benchmark builds); elsewhere they
  return false.

- `LedgerSiblingAccount`, and a `siblingAccounts: [LedgerSiblingAccount]` parameter on
  `Synchronizer.signPCZTWithLedger(pczt:accountUUID:binding:siblingAccounts:transport:progress:)`: the
  wallet's other accounts paired with the same Ledger device. A Zcash app from 3.10.0 shows an output
  paying one of them as that account rather than as an address. The signing account is skipped when
  listed. One transaction may pay at most 4 of the listed accounts; more is refused with
  `ZcashError.ledgerOutputNotReviewable`. A sibling paired with another device, not in the wallet, without an Orchard viewing key, or
  at a ZIP 32 index above 100 makes the call throw `ZcashError.ledgerInvalidInput` before anything is
  sent. `signPCZTWithLedger(pczt:accountUUID:binding:transport:progress:)` still compiles and passes no
  sibling accounts. `LedgerSiblingAccount` is `Sendable`.
- `AccountUUID` conforms to `Sendable`.
- `LedgerAppVersion.supportsUserAddressExtension` tells whether the connected Zcash app shows the whole
  unified address a payment was sent to. It is `true` for every app this SDK pairs and signs with, and
  `false` only for an app older than 3.11.0, for which `supportsPczt` is also `false`.
- Several OHTTP relays in front of one gateway: `OHTTPNetworkConfiguration.relayURL` may list relay
  URLs separated by `,` (each entry after the first starting `https://`, at most 8, no relay twice,
  each under the relay URL rules). A value is a list only where a `,` is followed by `https://`, so
  every value accepted before keeps its meaning. Every relay of a list gets an equal share of the
  requests, chosen afresh for each request; a relay whose request failed (no connection, a broken
  exchange, an answer that does not open, an outer `429`, `5xx`, redirect, `401`, `403`, `404`,
  `405`, `407` or `421`) is held out of the choice for a while (once the hold ends, one request at a
  time probes it), and so is one that answers some requests and hangs others. A relay paused by a
  `429` is left out of the choice; with every relay paused a request fails locally, nothing sent. The first relay of the list is the stable one:
  `OHTTPEndpoints.relayURL(for:)` returns it, the route's health and key-configuration cache belong
  to it, and the signed key configuration is fetched through it first, then through the others in
  list order, and only then from DNS. The relays of a list share the key-fetch time: the first gets
  half of it (at least 3 s, at most 10 s), each other one an equal part of what is left. A request
  is never sent twice, to the same relay or another.
- OHTTP relay weights (`zodl-ohttp-client` 2.5.0 and later): `OHTTPNetworkConfiguration` takes an optional
  `relayWeightsPublicKey` (default `""`), the key the gateway's relay weights block (carried in the
  signed key configuration) is signed with. With a key, a valid block sets the shares of the
  network's relays while it is valid; without one nothing changes. `OHTTPEndpoints.configure(_:)`
  throws `ohttpConfigurationInvalid` naming the network and `relay_weights_pubkey` (never the value)
  for a malformed key, the network's own signing key, or a key of the other network (its signing or
  relay weights key).
  `OHTTPEndpoints.relayWeightsBlockID(for:)` returns the id of the block in force, or `""` for the
  app's own shares, for a diagnostics screen.
- `api.swapkit.dev` maps to the mainnet-only gateway alias `swapkit.zodl.com`, whose credentials the
  gateway adds; its traffic counts under the `.swaps` health scope.
- `ZcashError.rustProposalShieldedActionLimitExceeded` (`ZRUST0207`) reports a transaction over a shielded
  action limit of ZIP 218, which no block can include. It is thrown when a transfer, a send-max or a Quantum
  Safe move is proposed (`proposeTransfer`, `proposeSendMax`, `proposeQuantumSafeMove` and its fee quote), where
  NU7 is active at the height the transaction targets; before NU7 the limits do not apply. It is thrown again
  when a proposal is turned into transactions (`createProposedTransactions`) or into a PCZT
  (`createPCZTFromProposal`, whatever its size bound). The shielding proposals keep throwing their own case for
  it. Pay in several smaller transactions, or consolidate small notes first. Redeeming a gift card maps a
  proposal over the action limit to `ZcashError.giftCardTooManyNotes`, as it maps one over the relay limit;
  `GiftCardRedeemer.check()` still throws both errors unchanged.

## Changed

- `proposeTransfer(accountUUID:recipient:amount:memo:)`, `proposefulfillingPaymentURI(_:accountUUID:)` and their
  `sizeBound:` variants now spend the account's Quantum Safe funds after its shielded funds, where they spent shielded
  funds only. `proposeSendMax` still never spends them. Creating the transactions of a proposal that spends Quantum Safe
  funds needs the wallet's seed. `Synchronizer` gains the requirement
  `createProposedTransactions(proposal:spendingKey:ovkPolicy:sizeBound:seed:)`, with `seed: WalletSeed`, and the
  conveniences `createProposedTransactions(proposal:spendingKey:seed:)` and
  `createProposedTransactions(proposal:spendingKey:ovkPolicy:seed:)`, which use `.sender` and `.consensus`.
  `ClosureSynchronizer` gains `createProposedTransactions(proposal:spendingKey:sizeBound:seed:completion:)` and
  `CombineSynchronizer` gains `createProposedTransactions(proposal:spendingKey:sizeBound:seed:)`, each with a
  convenience without `sizeBound:`. `Broadcaster` gains
  `createProposedTransactions(proposal:spendingKey:ovkPolicy:sizeBound:seed:)`, whose default throws. Any conformer or
  test double of `Synchronizer`, `ClosureSynchronizer` or `CombineSynchronizer` must now provide the new requirement,
  and stops compiling until it does. The seedless overloads throw the new
  `ZcashError.rustCreateToAddressQuantumSafeSeedRequired` (`ZRUST0202`) for a proposal that spends Quantum Safe funds,
  before anything is stored; a proposal that spends none is created as before. `RustErrorKind` gains
  `quantumSafeSeedRequired` (37), and an exhaustive `switch` over it, over `ZcashError` or over `ZcashErrorCode`
  stops compiling until the new case is handled. The seed is used for the call only and is never stored. A
  seed that is not the account's throws `ZcashError.rustCreateToAddress`. An app passes the seed when it creates
  the transactions. See [MIGRATING.md](MIGRATING.md).
- A memo to a recipient that is paid only through a transparent output fails with
  `ZcashError.rustProposalTransparentMemo` where it failed with the call's own error case. For a
  payment URI it applies to a transparent, TEX or post-quantum-only unified address:
  `proposefulfillingPaymentURI(_:accountUUID:)` and its `sizeBound:` variant threw
  `ZcashError.rustProposeTransferFromURI` with kind `.invalidPaymentRequest` for a transparent or
  TEX address. For a transfer to a unified address whose only receiver is post-quantum,
  `proposeTransfer(accountUUID:recipient:amount:memo:)`,
  `proposeSendMax(accountUUID:recipient:memo:mode:)` and their `sizeBound:` variants, on
  `SDKSynchronizer` and on `SlipstreamSynchronizer`, throw it where they threw
  `ZcashError.rustProposeTransfer` or `ZcashError.rustProposeSendMaxTransfer`. A memo to a
  transparent or TEX address through those methods still throws
  `ZcashError.synchronizerSendMemoToTransparentAddress`, as before: the Swift check runs first.
  A payment of zero zatoshis to a recipient that is paid only through a transparent output
  (transparent, TEX or post-quantum-only unified address) reports `RustErrorKind.invalidAmount` in
  the redacted report of the call's own error case. It reported `.invalidPaymentRequest` for a
  transparent or TEX address, and `.noteSelectionFailed` for a post-quantum-only address in the last
  release. No call-site change is needed unless you match those cases for these failures: handle
  `rustProposalTransparentMemo` and `.invalidAmount` too.
- A payment to a unified address whose only receiver is post-quantum transparent (typecode `0x04`)
  is proposed as a version 7 transaction once NU8 is active, where it was refused. Before NU8 a
  payment of more than zero zatoshis to it is refused as one to an address with no receiver the
  wallet can pay: `proposeTransfer(accountUUID:recipient:amount:memo:)` and its `sizeBound:`
  variant throw `ZcashError.rustProposeTransfer`, and `proposefulfillingPaymentURI(_:accountUUID:)`
  and its `sizeBound:` variant throw `ZcashError.rustProposeTransferFromURI`, each with
  `RedactedRustError.kind` `.noSupportedReceivers`. `proposeTransfer` and
  `proposefulfillingPaymentURI` reported `.noteSelectionFailed`, so a `catch` that matched it for
  such an address must match `.noSupportedReceivers` instead.
  `proposeSendMax(accountUUID:recipient:memo:mode:)` and its `sizeBound:` variant throw
  `ZcashError.rustProposalUnsupportedAddress` before NU8, as before; that case carries no kind.
  Once NU8 is active, an amount below the smallest a post-quantum output may carry fails with
  kind `.invalidAmount`, in the same cases as above and in `ZcashError.rustProposeSendMaxTransfer`
  for a send-max. Creating a PCZT (Keystone, Ledger)
  for such a payment still fails with `ZcashError.rustCreatePCZTFromProposal`, now with a redacted
  message; that case carries the message only, not a kind.
- `Synchronizer.proveMigrationTransactions(accountUUID:_:maxProofs:)` no longer throws
  `ZcashError.rustMigrationProveTransactions` before the wallet's first scan: it leaves the preparation
  for a later call. While the scan is behind the chain tip, it proves a preparation only once the scan
  reaches the tip, and leaves it for a later call until then; release 8.2.0 proved it at once against an
  older checkpoint. The rest of the batch is proved either way.
- `proposeShielding(accountUUID:shieldingThreshold:memo:transparentReceiver:)` throws
  `ZcashError.rustShieldFunds` when there are funds to shield while the scan is behind the chain tip, and
  goes ahead once the scan catches up. A call with nothing to shield still returns `nil`.
- `Synchronizer`, `ClosureSynchronizer` and `CombineSynchronizer` gain the draft Quantum Safe API as
  `@_spi(QuantumSafe)` requirements with default implementations. A type that conforms to one of these protocols in a file that imports the SDK
  without `@_spi(QuantumSafe)` stops compiling ("does not conform to protocol"), because the
  defaults are not visible there; import the SDK with `@_spi(QuantumSafe)` in that file. See
  `MIGRATING.md`.
- TLS: `libzcashlc` installs the Slipstream engine's rustls crypto provider (aws-lc-rs, offering the hybrid
  post-quantum key exchange X25519MLKEM768 first, with an X25519 share alongside) as the process-wide default
  when it initializes, unless a provider is installed already, and again before it creates a Tor client or opens a
  voting session. Arti's TLS to Tor relays (the SDK's `TorClient` and the engine's Tor) and the other TLS clients
  that use the default provider therefore offer X25519MLKEM768; they were on ring, classical only. A host that
  installs a rustls provider of its own in the process before the SDK initializes keeps it. TLS 1.2 servers and
  servers without the hybrid group are reached as before. Certificate signatures stay classical. Arti's ClientHello
  to Tor relays changes (an extra key share). With two providers linked, Rust code in the process that builds a TLS
  client from the default before the SDK initializes panics: initialize the SDK first.
- Binary size: the engine's TLS now links aws-lc (C, built with the `cc` builder: no CMake or NASM needed) while
  ring stays linked for the Tor support of `zcash_client_backend`; expect each slice of the XCFramework to grow by
  about 1.5 MB or more. iOS builds must keep `IPHONEOS_DEPLOYMENT_TARGET` set (16.0), as the SDK's build scripts
  do: without it aws-lc is compiled for another minimum and the link fails (`___chkstk_darwin`).
- `ZcashError` and `ZcashErrorCode` have two new cases, `rustSlipstreamOhttpEnvelopeStateFailed` (`ZRUST0192`) and
  `rustOhttpEnvelopeV2StateReset` (`ZRUST0193`): an exhaustive `switch` over either stops compiling until they are
  handled.
- `ZcashError` and `ZcashErrorCode` have two new cases, both thrown by `Synchronizer.signPCZTWithLedger`
  before anything is sent to the device and neither restartable: `ledgerUserAddressRefused(_:)`
  (`ZLEDG0025`) when an output's recorded user address does not contain the receiver it pays, and
  `ledgerOutputNotReviewable(_:)` (`ZLEDG0026`) when the transaction pays more other accounts of the
  device than the Zcash app accepts in one transaction (4); updating the app does not help, so split
  the payment into transactions that each pay at most 4 other accounts of the device. An exhaustive
  `switch` over either type stops compiling until the new cases are handled. See MIGRATING.md.
- `Synchronizer.signPCZTWithLedger` throws `ZcashError.ledgerAppTooOld` only when updating the Zcash
  app would clear every reason the transaction is refused. A transaction also
  refused for a reason a newer app keeps, such as a refused user address, throws that reason's error
  instead.
- The `Synchronizer` protocol requirement is now
  `signPCZTWithLedger(pczt:accountUUID:binding:siblingAccounts:transport:progress:)`. The old signature is
  a protocol extension method that forwards with no sibling accounts. A conformer that implements the
  old signature must implement the new one instead, or calls through the protocol reach the default,
  which throws. See MIGRATING.md.
- `LedgerAppVersion` has a new stored property, `supportsUserAddressExtension`. A value encoded by an
  earlier version decodes it as `false`.
- Ledger pairing and signing need Zcash app 3.12.0 or newer, the first that accepts a transaction
  built after NU8. `LedgerDevice.pairAccount(zip32AccountIndex:)` refuses an older app with
  `ZcashError.ledgerAppTooOld` (`ZLEDG0003`) before any key is exported, and
  `Synchronizer.signPCZTWithLedger` refuses one with the same error before anything is sent; tell the
  user to update the Zcash app on their Ledger in Ledger Live. `LedgerAppVersion.supportsPczt` is
  `false` below 3.12.0. Accounts paired with an older app stay paired and sign once the app is
  updated.
- A Zcash app newer than 3.12.0 is not refused: it is held to the limits of 3.12.0, and signs a
  transaction built after NU8. A memo with a line break or a non-ASCII character, such as an accented
  letter or an emoji, signs on it as on 3.12.0.
- `Synchronizer.signPCZTWithLedger` refuses a transaction with a zero-valued shielded output to
  another address, such as a 0 ZEC payment carrying a memo, with
  `ZcashError.ledgerTransactionNotSignable` before anything is sent: the Zcash app from 3.11.1 does
  not show such an output or its memo for review. This takes precedence over
  `ZcashError.ledgerOutputNotReviewable` and `ZcashError.ledgerAppTooOld`, since no app version shows
  one.
- From NU6.3, `Synchronizer.signPCZTWithLedger` refuses a transaction that would move value into the
  Orchard pool with `ZcashError.ledgerTransactionNotSignable` before anything is sent: the device
  would refuse it and the network would not mine it.
- A Zcash app from 3.11.0 shows, for each payment, the whole unified address the user entered, which
  the SDK records in the PCZT. `Synchronizer.signPCZTWithLedger` now checks that address first: when
  it is not a Zcash address on the transaction's network, or does not contain the receiver the output
  pays, the ceremony throws `ZcashError.ledgerUserAddressRefused` before anything is sent.
- The OHTTP core is `zodl-ohttp-client` 2.7.0 (was 2.1.0; see its changelog, sections "2.2.0"
  to "2.7.0"): relay lists and relay weights (see Added), and a relay weights key of the other
  network is refused naming `relay_weights_pubkey`.
- The detail of an OHTTP relay refusal in an error message is the size of its body
  (`<N bytes>`), never its text (it was at most 120 characters of printable ASCII). Code matching
  on those messages must be updated.
- An OHTTP request answered with an outer `400` or `422` is no longer sealed afresh and sent once
  more: it fails with that status (`httpStatusError`), and the cached key configuration is dropped so
  that the next request fetches it afresh. An outer status does not prove that the request did not
  run, and a transaction must not be sent twice. After a gateway key rotation, a request sealed to
  the old key may fail once; retry it at the call site only where sending it twice is harmless.
- `SlipstreamSynchronizer` and `SlipstreamEngine` run `zodl-slipstream` 0.9.0 (was 0.7.1; see its
  changelog, sections "0.8.0" and "0.9.0"). The engine's own OHTTP requests now follow the rules
  above: they are spread over the relays of a `relayURL` list, by the signed relay weights where a
  `relayWeightsPublicKey` is configured (0.7.0 posted every request through the first relay), an
  outer `400` or `422` fails the request instead of sending it a second time, and a relay refusal
  in an error message shows the size of its body, never its text.
- `SynchronizerState.syncStatus` on `SlipstreamSynchronizer` is
  `.error(ZcashError.synchronizerDisconnected)` while the server cannot be reached, where it used to
  stay `.syncing` or `.upToDate`: from 60 seconds into a Tor bootstrap attempt that has not finished
  until Tor is up (each attempt is now cut after 60 seconds and retried; one that failed sooner
  already showed it), when an attempt of the first sync fails before it has reached the server, and
  once synced, from the second failure to reach it until the wallet is back at the server's tip. It
  leaves that state once the server answers: during the first sync it returns to `.syncing`; once
  synced it returns to `.upToDate` when the server has no new block, and is `.syncing` only while a
  catch-up runs. From the fifth failure it is `.error(ZcashError.rustSlipstreamSyncFailed)`, as
  before.
- `UnifiedAddress.ReceiverTypecodes` has a new case `postQuantumTransparent`, returned for the
  receiver typecode `0x04` (post-quantum pay-to-script-hash, format 0, provisional until the ZIP
  Editors assign the typecode). That typecode was `.unknown(4)` before. An exhaustive `switch` over
  `ReceiverTypecodes` stops compiling until the new case is handled; a `switch` with a `default`
  case compiles unchanged, but a receiver with typecode `0x04` now matches `.postQuantumTransparent`
  rather than `.unknown(4)`.
- The Rust core builds against the librustzcash releases `zcash_client_backend` 0.26,
  `zcash_client_sqlite` 0.24, `pczt` 0.11, `zcash_pool_migration` 0.3, `zcash_protocol` 0.12,
  `zcash_address` 0.15, `zcash_transparent` 0.13, `zcash_primitives` 0.32, `zcash_proofs` 0.32,
  `zcash_keys` 0.18, `orchard` 0.17, `sapling-crypto` 0.10 and `zcash_script` 0.7, and runs
  `zodl-slipstream`, `pczt_ledger` and the coinholder voting stack (`zcash_voting` 5.3.0,
  `voting-circuits` 0.14.0, `voting-crypto-deps` 0.4.0, `zakura-wallet-lib` 0.1.0-rc9.6) built against
  the same releases. The wallet database gains new schema upgrades, which run the first time a wallet
  database is opened with this version; an existing wallet needs no action.
  What else changes for a wallet:
  - Every proposal is held to the default relay limit of ZIP 273, 320,000 bytes, the largest
    transaction nodes relay, where only the size of a block (2,000,000 bytes) held it. A proposal
    whose transaction would spend more notes than fit, such as a balance spread over more than about
    100 Orchard notes, is refused when it is proposed. `proposeTransfer`, `proposefulfillingPaymentURI`,
    `proposeSendMax`, `proposeQuantumSafeMove(accountUUID:sources:)`,
    `quantumSafeMoveFee(accountUUID:sources:)` and `proposeImmediateMigration(accountUUID:)` throw
    `ZcashError.rustProposalTransactionTooLarge` (`ZRUST0174`), whose description now reads "The
    transaction would be too large for the network to relay or for the size bound it was proposed
    under."; for `proposeImmediateMigration(accountUUID:)` that replaces
    `ZcashError.rustProposeSendMaxTransfer` (`ZRUST0129`), which it threw for a sweep too large for a
    block. `proposeOrchardToIronwoodMigration(accountUUID:)` throws
    `ZcashError.rustProposeOrchardToIronwoodMigration`. Sending less, which spends fewer notes, can
    succeed, and `proposeMigrationTransfers(accountUUID:)` migrates an Orchard balance of any size.
    `proposeShielding` is effectively unaffected: it spends transparent inputs only up to a tenth of a
    block, which stays under the relay limit, so only a shielding of many unusually large P2SH inputs
    can exceed it, and then it throws `ZcashError.rustShieldFunds`. See `MIGRATING.md`.
  - `proposeShielding` shields from a transparent receiver only when the value a shielding transaction
    can spend there now reaches `shieldingThreshold`. A coinbase output short of maturity (100
    confirmations) does not count, so for a receiver whose only funds above the threshold are such
    outputs it returns `nil`, where it threw `ZcashError.rustShieldFunds`.
  - Applying a Keystone batch signature response fails for a PCZT whose output carries a ZIP 374
    `user_address` and a note commitment that does not match the output's recipient, value and seed.
  - Bech32-encoded addresses and keys whose trailing padding is invalid are rejected.
  - A unified full viewing key of any revision, and a Revision 0 unified incoming viewing key that
    carries typecode `0x04`, are accepted.
  - The transparent dust check counts serialized sizes.
  - A Revision 0 unified address whose items are only transparent ones and unknown ones is refused
    (librustzcash `ParseError::OnlyTransparent`).
  - Transaction history can show a transparent-pool output whose recipient is a unified address, a
    post-quantum output.
- From mainnet's NU8 height (3,685,000), Quantum Safe is offered on mainnet.
  From a chain tip of 3,684,999, whose next block is NU8's first, `quantumSafeConditions(accountUUID:)`
  reports `isUpgradeActive` true on mainnet, `quantumSafeAvailability(accountUUID:)` returns
  `.available` for an account derived from the wallet's seed, and `quantumSafeMovableFunds(accountUUID:)`
  lists its funds instead of throwing `ZcashError.quantumSafeNotSupported`. An app that hid Quantum
  Safe on mainnet by network shows it there once NU8 is active, unless it keeps its own gate.
  `provisionQuantumSafeReceivers(accountUUID:seed:)` and `quantumSafeAddress(accountUUID:)` work on
  mainnet, so the post-quantum address is issued there.
- From NU8 (mainnet 3,685,000, testnet 4,726,000), fees follow ZIP 317 Revision 3: a transparent
  input counts 160 bytes per logical action, where it counted 150, and a post-quantum transparent
  input counts at a fifth of its size. A transaction with 16 or more standard P2PKH inputs can cost
  less from NU8, and `Proposal.totalFeeRequired()` reports it. Spending one post-quantum coin in
  full to one transparent address takes 10 logical actions, 10,000 zatoshis today, where it took 53,
  53,000 zatoshis; `Zip317.quantumSafeCoinSpendFee(networkType:targetHeight:)` returns it.
- Network upgrades activate in order on a network from `ZcashNetworkBuilder.regtest(activationHeights:)`
  or `ZcashNetworkBuilder.custom(base:activationHeights:)`. A `nil` height in
  `NetworkActivationHeights` meant that the upgrade never activates; it now means the upgrade
  activates together with the next upgrade that has a height, and never when no later upgrade has
  one. For example, NU8 at 1,000 with NU7 `nil` activates NU7 at 1,000 too, where NU7 stayed off.
  Heights that go backwards, an upgrade's height below an earlier upgrade's, are not registered,
  and a network registered earlier in the process stays in effect: `prepare` of `SDKSynchronizer`
  and `SlipstreamSynchronizer` and the throwing methods of `OrchardMigration` throw the new
  `ZcashError.customNetworkActivationOrder`. Sapling activates with the next upgrade that has a
  height when `sapling` is `nil`, so a network with only `nu5` at 100 starts at height 100, where
  it started at 1. Give every upgrade the height the node's `nuparams` give it. See `MIGRATING.md`.
- A PCZT that decodes but fails validation, for example one whose two transparent inputs spend the
  same outpoint, is refused as soon as it is read, with an error that says the PCZT is invalid,
  instead of failing later or being taken for another kind of bad input. The PCZT methods throw the
  error they already threw for a PCZT they cannot read. Starting a Ledger signing session on such a
  PCZT fails with a Ledger error of kind `invalidInput` and the message "the PCZT is invalid"; bytes
  that are not a PCZT still fail it with "the PCZT could not be parsed".
- A Ledger signing session whose PCZT fails validation while the session plans, shapes or applies
  it now fails with a Ledger error of kind `invalidInput` and the message "the PCZT is invalid",
  where it failed as `transactionNotSignable` or `malformedReply`. Handle it as bad input from the
  caller, not as a device or app problem.
- Fees follow the ZIP 2009 fee reduction. A transaction proposed for a block at or above mainnet
  height 3,590,000 (testnet 4,465,026) pays 1,000 zatoshis per logical action and at least 2,000,
  where it paid 5,000 and at least 10,000; below that height nothing changes. From that height
  `Proposal.totalFeeRequired()` is lower, and the value at or below which note selection leaves a
  note out, and change counts as dust, falls from 5,000 to 1,000 zatoshis. `Zip317.marginalFee`
  and `NetworkConstants.defaultFee()` keep returning 5,000 and 10,000, the fees before the
  reduction. Both are now deprecated: use `Zip317.marginalFee(networkType:targetHeight:)` and
  `Zip317.minimumFee(networkType:targetHeight:)`.
- `getAccountsBalances()` reports no spendable Sapling or Orchard value, and proposals that spend
  shielded notes fail, while the wallet's scanned height lags the chain tip by the confirmations a
  spend requires or more. Both recover once the wallet has scanned to that depth; before, notes
  could be reported spendable before the scan had reached it. To get there sooner, after a
  chain-tip update or a rewind the wallet scans the unscanned part of the 100 blocks below the
  chain tip ahead of every range other than a verification range.
- The Orchard to Ironwood migration prices each transaction at the fee in effect where it is
  expected to be mined. A plan (`proposeMigrationTransfers(accountUUID:)`,
  `estimateMigrationRuns(accountUUID:)` and the other planning calls) sizes notes and fees at the
  height after the chain tip, and each transfer is built for the later of its scheduled height and
  that height, with that height's consensus branch and fee. A transfer whose funding note holds
  more than its crossing value plus that fee returns the surplus to the Orchard pool as change,
  where it was paid as fee, and then presents two Orchard spends to a signer: the real one and a
  zero-valued one paired with the change output. An expired transfer is rebuilt the same way, at
  its scheduled height. A previewed plan whose transfer fee is not the fee in effect when it is
  committed, as across the fee reduction, throws `ZcashError.migrationPlanStale`: propose again.
- `ZcashError.rustScanBlocks` carries new text for a block whose hash differs from the hash the
  wallet recorded at its height, and for a batch of blocks whose note commitment data conflicts
  with the wallet's note commitment tree. Code matching on those messages must be updated. A
  continuity failure's message now starts with `SCAN_CONTINUITY:`, and `SDKSynchronizer` rewinds on
  every continuity failure, the block-hash mismatch and the commitment-tree conflict included, as
  `SlipstreamSynchronizer` does.
- `UnifiedFullViewingKey(encoding:network:)` and
  `importAccount(ufvk:seedFingerprint:zip32AccountIndex:purpose:name:keySource:birthday:)` refuse a
  key whose P2SH viewing key item (ZIP 48) holds the same public key twice. The first open of a
  wallet database written by an earlier release, in `prepare(with:walletBirthday:name:keySource:)`
  on `SDKSynchronizer` and on `SlipstreamSynchronizer`, throws `ZcashError.rustInitDataDb` when an
  account stored there has such a UFVK.
- Unified addresses, unified viewing keys and ZIP 321 payment URIs that hold an item of typecode
  `0x04` (post-quantum transparent, `.postQuantumTransparent`) are decoded under the rules of
  ZIP 273; before, the item was accepted as unknown. These are now refused:
  - a unified address or UIVK that holds it beside a P2PKH, P2SH or Sapling item, a UIVK that is
    encoded at ZIP 316 Revision 0, or a Revision 0 unified address that holds it without an
    Orchard item;
  - a Revision 2 unified address that holds it under the shielded-only prefix (`zu`, `zutest`);
  - a `0x04` item that is not a well-formed post-quantum receiver;
  - any UFVK that holds it.

  For such a string `UnifiedAddress(encoding:network:)` throws
  `ZcashError.unifiedAddressInvalidInput`, `Recipient(_:network:)` throws
  `ZcashError.recipientInvalidInput`, `DerivationTool.isValidUnifiedAddress(_:)` returns `false`
  and `DerivationTool.getAddressMetadata(_:)` returns `nil`.
  `UnifiedIncomingViewingKey(encoding:network:)` throws
  `ZcashError.unifiedIncomingViewingKeyInvalidInput` and
  `DerivationTool.isValidUnifiedIncomingViewingKey(_:)` returns `false`.
  `UnifiedFullViewingKey(encoding:network:)` throws `ZcashError.unifiedFullViewingKeyInvalidInput`,
  `DerivationTool.isValidUnifiedFullViewingKey(_:)` returns `false`,
  `DerivationTool.deriveUnifiedAddressFrom(ufvk:)` throws `ZcashError.rustDeriveAddressFromUfvk` and
  `importAccount(ufvk:seedFingerprint:zip32AccountIndex:purpose:name:keySource:birthday:)` throws
  `ZcashError.rustImportAccountUfvk`. `proposefulfillingPaymentURI(_:accountUUID:)` and
  `proposefulfillingPaymentURI(_:accountUUID:sizeBound:)` throw
  `ZcashError.rustProposeTransferFromURI` with kind `.invalidPaymentRequest` for a URI that pays
  such an address. An output the wallet already stores that paid such an address no longer
  decodes: `getTransactionOutputs(for:)` and `getRecipients(for:)` return no entries for its
  transaction, and `getTransactionOutputs(for:)` over several transactions leaves that output out.
  The first open of a wallet database written by an earlier release, in
  `prepare(with:walletBirthday:name:keySource:)` on `SDKSynchronizer` and on
  `SlipstreamSynchronizer`, throws `ZcashError.rustInitDataDb` when an account stored there was
  imported with a UFVK that holds a `0x04` item.
- A unified address whose only receiver is post-quantum transparent (typecode `0x04`) counts as
  transparent-only, as a P2PKH address does. A payment of zero zatoshis to it is refused before any
  note is selected, with kind `.invalidAmount`, where it used to fail with kind
  `.noteSelectionFailed`: `proposeTransfer(accountUUID:recipient:amount:memo:)` and its `sizeBound:`
  variant throw `ZcashError.rustProposeTransfer`, and `proposefulfillingPaymentURI(_:accountUUID:)`
  and `proposefulfillingPaymentURI(_:accountUUID:sizeBound:)` throw
  `ZcashError.rustProposeTransferFromURI`. A payment of any other amount, with no memo, through
  these methods fails with kind `.noSupportedReceivers` before NU8, where it used to fail with kind
  `.noteSelectionFailed`, and is proposed as a version 7 transaction once NU8 is active.
- A network from `ZcashNetworkBuilder.regtest(activationHeights:)` or
  `ZcashNetworkBuilder.custom(base:activationHeights:)` has the ZIP 219 Sapling rule, which refuses
  to build a transaction that moves value into the Sapling pool, only when
  `NetworkActivationHeights.nu8` is set.
- Coinholder voting accepts a round whose snapshot is on the NU8 consensus branch as an Ironwood
  snapshot, so a round whose snapshot is at or above NU8 (mainnet 3,685,000, testnet 4,726,000)
  opens. A network from `ZcashNetworkBuilder.regtest(activationHeights:)` or
  `ZcashNetworkBuilder.custom(base:activationHeights:)` is refused where its consensus branch at
  the snapshot height differs from the one the voting schedule of its base network selects:
  `makeVotingRoundSession(backend:inputs:binding:route:isCustomServer:epoch:)` throws `VotingError`
  with kind `.invalidInput`. A regtest-based network, whose schedule has no NU8 height, or a network
  whose NU8 height differs from its base schedule's, is refused for a snapshot where the two
  branches disagree. A mainnet-based network with NU8 at 3,685,000, or a testnet-based one with NU8
  at 4,726,000, agrees and is accepted.
- `ZcashError` and `ZcashErrorCode` have new cases `customNetworkActivationOrder` (`ZINIT0007`),
  `rustZip317Fee` (`ZRUST0164`), `rustGetSingleUseTransparentAddressGapLimitReached` (`ZRUST0180`),
  `rustQuantumSafeConditions` (`ZRUST0181`), `quantumSafeNotSupported` (`ZQSAFE0001`), and the errors of
  `provisionQuantumSafeReceivers(accountUUID:seed:)` (SPI group `QuantumSafe`):
  `rustProvisionQuantumSafeReceiversAccountNotFound` (`ZRUST0182`),
  `rustProvisionQuantumSafeReceiversNotSeedAccount` (`ZRUST0183`),
  `rustProvisionQuantumSafeReceiversSeedMismatch` (`ZRUST0184`),
  `rustProvisionQuantumSafeReceiversDerivationRefused` (`ZRUST0185`) and
  `rustProvisionQuantumSafeReceivers(_:)` (`ZRUST0186`), and the errors of `quantumSafeAddress(accountUUID:)`
  (SPI group `QuantumSafe`): `rustQuantumSafeAddressAccountNotFound` (`ZRUST0187`),
  `rustQuantumSafeAddressScanRequired` (`ZRUST0188`), `rustQuantumSafeAddressReceiversNotProvisioned`
  (`ZRUST0189`), `rustQuantumSafeAddressWindowFull` (`ZRUST0190`) and `rustQuantumSafeAddress(_:)`
  (`ZRUST0191`). An exhaustive `switch` over either type stops compiling until they are handled. See
  `MIGRATING.md`.
- `getSingleUseTransparentAddress(accountUUID:)` throws the new
  `ZcashError.rustGetSingleUseTransparentAddressGapLimitReached` (`ZRUST0180`) when the account has
  reached its gap limit of single-use (swap) addresses, where it threw
  `rustGetSingleUseTransparentAddress(_:)`: a `catch` keyed on that case no longer sees it. A
  single-use address is never released: an unpaid one keeps counting toward the limit, and a paid one
  frees its place only once its payment has 100 confirmations. Tell the user to wait for earlier
  deposits to confirm, then try again. Every other failure still throws
  `rustGetSingleUseTransparentAddress(_:)`, whose payload is now the redacted message of the failure.
- `RustErrorKind` gains `.gapLimitReached` (24), `.quantumSafeAccountNotSeedDerived` (25),
  `.quantumSafeSeedMismatch` (26), `.quantumSafeDerivationRefused` (27), `.quantumSafeReceiversNotProvisioned`
  (28) and `.quantumSafeAddressWindowFull` (29). An exhaustive `switch` over it stops compiling until the new
  cases are handled; see `MIGRATING.md`.
- `ZcashError` and `ZcashErrorCode` have five new cases, the errors the sync logs, and does not throw, when it
  fetches the history of the wallet's post-quantum receivers: `rustNotifyAddressChecked(_:)` (`ZRUST0204`),
  `rustStorePostQuantumHistory(_:)` (`ZRUST0205`), `rustPostQuantumHistoryTransactionInvalid` (`ZRUST0206`),
  `compactBlockProcessorPostQuantumHistoryReplyTooLarge` (`ZCBPEO0026`) and
  `compactBlockProcessorPostQuantumHistoryTransactionTooLarge` (`ZCBPEO0027`). `RustErrorKind`
  gains `.pqHistoryTransactionInvalid` (38), a transaction of a server's reply to a post-quantum history request
  that cannot be parsed or is longer than the largest block. An exhaustive `switch` over `ZcashError`,
  `ZcashErrorCode` or `RustErrorKind` stops compiling until the new cases are handled; see `MIGRATING.md`.
- `ZcashError` gains `.rustProposalShieldedActionLimitExceeded` and `ZcashErrorCode` gains the matching
  `.rustProposalShieldedActionLimitExceeded` (`ZRUST0207`), raised for any transfer, send-max or PCZT over a
  shielded action limit, and `RustErrorKind` gains `.shieldedActionLimitExceeded` (39). An exhaustive `switch` over
  any of them stops compiling until the new case is handled; see `MIGRATING.md`.
- The move to Quantum Safe and its submission add more error cases. `RustErrorKind` gains
  `pqTransferNoReceiver` (30), `pqTransferNoIronwoodReceiver` (31), `pqPaymentBelowDustThreshold` (32),
  `pqTransferInsufficientSource` (33), `pqTransferExactLegacyUnsupported` (34), `shieldingIncomplete` (35) and
  `incompatibleTxVersion` (36). `ZcashError` and `ZcashErrorCode` gain `rustQuantumSafeMoveNoReceiver` (`ZRUST0194`),
  `rustQuantumSafeMoveNoIronwoodReceiver` (`ZRUST0195`), `rustQuantumSafeMovePaymentBelowDustThreshold` (`ZRUST0196`),
  `rustQuantumSafeMoveInsufficientSource` (`ZRUST0197`), `rustQuantumSafeMoveExactLegacyUnsupported` (`ZRUST0198`),
  `rustQuantumSafeMoveShieldingIncomplete` (`ZRUST0199`), `rustQuantumSafeMoveIncompatibleTxVersion` (`ZRUST0200`),
  `rustQuantumSafeMove(_:)` (`ZRUST0201`),
  `quantumSafeMoveProposalNotSubmittable` (`ZQSAFE0002`), `quantumSafeMoveDuplicateSource` (`ZQSAFE0003`) and
  `quantumSafeMoveInvalidAmount` (`ZQSAFE0004`). An exhaustive `switch` over `RustErrorKind`, `ZcashError` or
  `ZcashErrorCode` stops compiling until these are handled; see [MIGRATING.md](MIGRATING.md).

## Fixed

- Unified addresses, unified viewing keys and Sapling addresses and keys written in all-uppercase
  Bech32 or Bech32m, as a QR code encodes them, are accepted, for example by `SaplingAddress(encoding:network:)`, `TexAddress(encoding:network:)`,
  `UnifiedAddress(encoding:network:)`, `UnifiedFullViewingKey(encoding:network:)`,
  `UnifiedIncomingViewingKey(encoding:network:)`, `SaplingExtendedSpendingKey(encoding:network:)`,
  `SaplingExtendedFullViewingKey(encoding:network:)` and the matching `DerivationTool` validators;
  they were refused. Each of these types that stores its input keeps the text as given, so
  `stringEncoded` returns the uppercase string and the value is not `==` to the one built from the
  lowercase form of the same address or key. A string that mixes upper and lower case is still
  refused.
- `createTransactionFromPCZT(pcztWithProofs:pcztWithSigs:)` keeps the lock time that a transparent
  input of the PCZT requires, so the transaction it builds has the lock time its signatures commit
  to.
- A scan continuity failure that persists past 10 immediate rewinds now waits about 5 seconds
  before each further rewind instead of rewinding in a tight loop. Sync never fails because of it,
  and stopping the synchronizer during the wait ends it at once.
- A `SlipstreamSynchronizer` sync pass no longer fails when the wallet database is written from
  another connection while the pass writes to it. Such a pass is retried after 5 seconds, then 15
  seconds, and `syncStatus` stays `.syncing`; before, the first pass after a start could end in
  `.error(ZcashError.rustSlipstreamSyncFailed)` and recovered only 15 seconds later. Once those
  three attempts are spent, it fails as before.
- Transparent funds received at, or spent from, an address the wallet added after it stored the
  transaction are now found; the first open of the wallet database checks the transactions it
  already stores. When the wallet finds transparent funds that an account received or spent in a
  block below the account's birthday, it lowers the birthday to that block and scans from there
  again, blocks already scanned included.
- `ZcashTransaction.Output.fromAccount` names the sending account for the outputs of a transfer
  between two accounts of one wallet that the wallet stored before it learned that one of its
  accounts funded it. It was `nil`, as for a receipt from an unknown sender. The first open of the
  wallet database corrects the transactions it already stores.
- A transaction or transparent output mined above the chain tip the wallet knew, or a range scanned
  above it, no longer leaves the blocks in between out of the scan.
- An account imported from a UFVK whose transparent item is a P2SH viewing key (ZIP 48) tracks the
  external and internal ZIP 48 gap addresses of that key; it tracked only the default address.
- `SlipstreamSynchronizer` recovers from a scanned block whose hash differs from the hash the wallet
  recorded at its height, and from a note commitment tree conflict, as it does from a reorg: it
  truncates to 10 blocks below and scans again. After five such recoveries in a row the pass fails.
  Before, such a pass failed.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3680000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3687500.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4750000.json
````

# 8.2.1 - 2026-12-15

## Added

- `ZcashSDK.nu8ConsensusBranchID`, the consensus branch ID of the NU8 network upgrade (`0x42E13092`).

## Changed

- The SDK supports the NU8 network upgrade, which activates at height 3,685,000 on mainnet and
  4,726,000 on testnet. From activation it accepts the NU8 consensus branch ID that lightwalletd
  reports, builds transactions for the NU8 branch, and reads transactions that carry it. SDK 8.2.0
  and earlier stop syncing at NU8 activation with `ZcashError.compactBlockProcessorWrongConsensusBranchId`
  (ZCBPEO0011) on every sync cycle.
- Scheduled pool migration pauses until NU8 activates, as it did before NU7: a scheduled run must not
  straddle the upgrade, because its transactions are built for one consensus branch. Until then the
  calls that plan, build, sign or store a scheduled run throw
  `ZcashError.migrationPausedUntilNetworkUpgrade(_:)`, which 8.2.0 stopped throwing once NU7
  activated. Immediate migration continues. A scheduled run that is already committed keeps
  broadcasting what it has built, but rebuilding an expired transaction, and replanning after a
  restart, wait until NU8 activates.
- Between NU7 and NU8 the migration heights carry NU8's activation height, 3,685,000 on mainnet and
  4,726,000 on testnet, where they carried NU7's: `MigrationAvailability.activationHeight`,
  `MigrationAdvanceStep.pausedForNetworkUpgrade(activationHeight:)`,
  `MigrationRestartOutcome.cancelledUntilNetworkUpgrade(activationHeight:)` and
  `ZcashError.migrationPausedUntilNetworkUpgrade(_:)`. No type or signature changes. A host that
  shows or compares these heights needs no edit, but must no longer assume that they are NU7's.
- From NU8 activation a transaction may not add value to the Sapling pool (ZIP 219). Creating a
  transaction that pays a Sapling address from funds outside the Sapling pool fails while the
  transaction is created, before anything is broadcast.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3617500.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3677500.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4680000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4740000.json
````

# 8.2.0 - 2026-11-27

## Added

- `OHTTPEndpoints.isProxyAllowlisted(host:network:)` tells whether a host is passed through OHTTP
  on a network, according to the gateway's host list.
- `VotingRustBackend.deriveRoundId(createdAtHeight:snapshotBlockhash:proposalsHash:voteEndTime:nullifierImtRoot:ncRoot:)`
  recomputes a vote round id the way the vote chain derives it (Poseidon over the round's creation height,
  snapshot blockhash, proposals hash, vote end time and the two tree roots) and returns the 32-byte id. A wallet
  compares it with the round id a vote server reported, so a server cannot show different ballot content under a
  signed round id. Throws when an argument is not 32 bytes or a root is not a canonical Pallas field element.

## Changed

- The OHTTP core is `zodl-ohttp-client` 2.1.0 (see its changelog, sections "2.0.0" to
  "2.1.0"). Every outer OHTTP request now carries exactly the header list the core gives every
  client. The sealed POST:
  `Content-Type: message/ohttp-chunked-req`, `Accept: message/ohttp-chunked-res`,
  `Accept-Encoding: identity`, `Accept-Language: en`, `User-Agent: zodl-ohttp/1` (and, in a debug
  build with a trace prefix set, `X-Client-Trace-Id`). The key configuration fetch: `Accept:
  application/json` (was `application/ohttp-keys`), `Accept-Encoding: identity`, `Accept-Language:
  en`, `User-Agent: zodl-ohttp/1`, and no longer a trace id. The iOS client then sends the relay
  the same headers as the Android and Slipstream clients. The Slipstream engine comes from a revision
  on `zodl-ohttp-client` 2.1.0. Its relay requests carry `User-Agent: zodl-ohttp/1` (was
  `zodl-slipstream-ohttp/0.1`) and `Accept-Language: en` too.
- `OHTTPEndpoints.configure(_:)` refuses more relay URLs with `ohttpConfigurationInvalid`
  (`ZTSRV0009`): a relay on a gateway host, non-ASCII text (write a host in its `xn--` form), an
  encoded `/` or `\`, an empty path segment (`//`), a `%` not followed by two hex digits, and the
  same relay spelled two ways for both networks. A gateway host written as a numeric alias of an
  IPv4 address, and a relay whose host is an IPv6 literal embedding the gateway's IPv4 address, are
  refused too. Check the shipped configuration. Sealed requests
  go to the relay URL in its canonical form (one trailing `/` removed, the host in lower case, no
  `:443`, dot segments resolved).
- OHTTP error messages no longer quote what a relay or resolver sent: a signed key configuration
  for the wrong network or key is reported without its network or key id, JSON and DNS TXT parse
  errors give only their kind and position, and the detail of a relay refusal is at most 120
  characters of printable ASCII (it was the first 200 bytes). Code matching on those messages must
  be updated.
- The passthrough hosts an OHTTP gateway carries (vote and PIR servers reached under their own
  name) are taken from the gateway's own third-party host list (`zodl-ohttp-client` 2.1.0),
  starting from one compiled list. The list is fetched only through OHTTP, on the route of the
  request that needs it (over Tor in Tor mode), is kept in memory, and is forgotten when another
  configuration is installed. A failed fetch keeps the list held. A host that is not carried is
  refused with `ohttpUnsupportedHost`, after at most one refresh, and is never reached directly.
  `makeVotingRoundSession`, `httpRequestOverOHTTP` and `httpStreamOverOHTTP` may first wait for one
  host-list refresh.
  A voting session with Tor off leaves out the chain and PIR endpoints the gateway does not carry
  and is refused only when none of a kind is left. A voting server on a port other than 443, or
  with an `http://` URL, is refused through OHTTP. See MIGRATING.md.
- `SynchronizerState.syncStatus` on `SlipstreamSynchronizer`: the progress in
  `.syncing(progress, _)` now starts at 0 and climbs to 1 during a catch-up of more than 100
  blocks, where a wallet that was synced when it was last closed used to report 1.0 for the
  whole catch-up. The value can read 1.0 right after a start (a launch or a return from the
  background) and then drop once the engine knows how far behind the wallet is. It starts again
  from 0 for the work that is left when the SDK opens a new engine handle (a launch, a stall
  recovery, a server switch) or when a resume follows a stop during which more than 100 new
  blocks arrived (about two hours), and it is no longer monotonic from one catch-up to the
  next. A restore, an account import and a shorter catch-up report what they did before; a
  rewind above the recovery height counts as a catch-up. Code that assumes the value never
  drops must be updated. See MIGRATING.md.

## Removed

- `OHTTPEndpoints.proxyAllowedHosts` is removed. Ask
  `OHTTPEndpoints.isProxyAllowlisted(host:network:)` instead.

## Fixed

- Transaction resubmission no longer resends ZIP 318 migration transactions (preparations and
  transfers into the wallet's own account). Only the migration broadcaster sends them, over the
  migration's own Tor choice. Before, a migration transaction that stayed unmined could be resent
  over the app-wide Tor setting, so with migration Tor on and app-wide Tor off it went directly to
  the lightwalletd server, which could link the user's IP to that pool crossing. No caller changes
  are required.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3570000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3615000.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4620000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4670000.json
````

# 8.1.1 - 2026-11-19

## Fixed

- A send mined while the Slipstream engine was stopped no longer reads as `ZcashTransaction.Overview.State.expired`
  after the engine resumes. An unmined transaction is now `.expired` only once the wallet's fully
  scanned height has reached its expiry height; the chain tip alone never decides, and neither does
  the `expired_unmined` column (`isExpiredUmined`), which can be true while the block that mined the
  transaction is still unscanned. `getState(for:scannedHeight:)` takes the scanned height; the
  existing `getState(for:)` keeps judging against the height it is given. `SlipstreamSynchronizer`
  also publishes `foundTransactions` again when the fully scanned height advances while an unmined,
  unexpired transaction is stored, so a send whose mined height a scan just recorded, or one that
  just expired, is re-read without waiting for a transaction-set change. Call sites need no change.
- `SlipstreamSynchronizer.getLocalAccountBalances()` no longer starts a new read of the wallet
  database for each caller. A call made while another call's read is still running waits for that
  read and returns its result, or throws its error. The read takes seconds on a wallet with a long
  history, and several reads at once, as when the app returns to the foreground, blocked every Swift
  concurrency thread and stalled all other async work in the app, including Face ID prompts, for
  many seconds. A call made after a read has finished still starts a fresh one, and so does a call
  made after `wipe()`, `rewind(_:)`, `importAccount` or `deleteAccount(_:)` completes, even while a
  read that began before it is still running. No change is needed
  at call sites.
- `SlipstreamSynchronizer.getAccountsBalances()` no longer reads the local balances, which it never
  returned. Its result is unchanged, and it no longer pays for that read.
- Wallet-summary reads now run off the Swift concurrency thread pool. This covers
  `SlipstreamSynchronizer.getLocalAccountBalances()`, the local balances in
  `SlipstreamSynchronizer`'s state, and on `SDKSynchronizer` `getAccountsBalances()`,
  `getLocalAccountBalances()`, the balances in its state stream and the sync progress read. The
  caller suspends while the wallet database is read, instead of holding one of the pool's threads
  for the whole read, so other async work in the app keeps running. `SDKSynchronizer` does not
  share one read between concurrent callers; each call still reads the database. No change is
  needed at call sites.

# 8.1.0 - 2026-11-13

## Added

- `Zip317.marginalFee` is the ZIP 317 marginal fee (5,000 zatoshis), the fee per logical action
  and the value at or below which a note costs more to spend than it carries. It is read from the
  Rust core, so a wallet need not hardcode it, and needs no `Synchronizer`.
- `TransactionSizeBound` holds a proposal's transactions below what consensus allows: optional
  caps on the estimated size in bytes (`maxBytes`), on shielded actions in all pools together
  (`maxShieldedActions`) or per pool (`maxSaplingActions`, `maxOrchardActions`,
  `maxIronwoodActions`, where `0` forbids the pool), on transparent inputs and outputs, and on
  shielded payment outputs. `.consensus` caps nothing; `intersect(_:)` combines bounds, taking the
  tighter cap in every dimension; `forProvingMemory(availableBytes:)` caps shielded actions at what
  proving can afford in the given memory (550 MiB plus 20 MiB per action, at least
  `minProvingActions` = 16 and at most `maxProvingActions` = 75). Actions are those librustzcash's
  transaction builder produces, padding included: a Send Max of `n` Orchard notes to one Orchard
  recipient counts `n` actions. A later SDK that delegates the check to librustzcash will count
  as its size estimator does, two actions more per bundle, so treat an action cap as admitting
  about `cap - 2` notes. The byte size is librustzcash's conservative estimate, held against each
  transaction of the proposal on its own (a payment to a TEX address takes two), and `maxBytes`
  above a block counts as a block.
- `Synchronizer` takes a `sizeBound:` in new overloads of `proposeTransfer`, `proposeSendMax`,
  `proposefulfillingPaymentURI`, `createProposedTransactions(proposal:spendingKey:ovkPolicy:)` and
  `createPCZTFromProposal`, as do `ClosureSynchronizer` and `CombineSynchronizer` (their
  `createProposedTransactions` overload uses `OvkPolicy.sender`), and `Broadcaster` in a new
  overload of `createProposedTransactions(proposal:spendingKey:ovkPolicy:)`. A proposal exceeding
  the bound throws `ZcashError.rustProposalTransactionTooLarge` (`ZRUST0174`), the error a
  transaction too large for a block throws, from every one of them; any other failure of a bounded
  `createPCZTFromProposal` throws `rustCreatePCZTFromProposal` with a redacted message, while the
  overload without `sizeBound:` reports its failures exactly as before. The
  creation overloads check before anything is proven, stored or broadcast. A send-max is refused,
  never reduced to what fits. The overloads without `sizeBound:` behave as before (consensus only).
  The Orchard to Ironwood migration and shielding take no bound. The protocols provide defaults, so
  existing conformers compile unchanged; a conformer that does not override them throws for any
  bound other than `.consensus` rather than ignore it.
- `SubmitRejection` (`.tooLarge`, `.expired`, `.invalid`) names a server's refusal of a submitted
  transaction that retrying cannot get past, and `TransactionSubmitResult.rejection` and
  `TransactionSubmissionOutcome.rejection` report it (`nil` for anything else). The outcome of
  `Broadcaster.submit(transaction:to:timing:)` is the SDK's verdict: its `rejection` is non-`nil`
  exactly when the SDK recorded the transaction as rejected
  (`TransactionSubmissionStatus.rejected`) and stopped resubmitting it, and `.rejected(code:message:)`
  then carries a terminal refusal, whichever endpoint gave it. A terminal refusal from one endpoint
  beside a refusal from another that may be transient is not a rejection: the transaction stays
  pending, its outcome's `rejection` is `nil`, and it keeps being resubmitted. A transaction a server
  has accepted, in this submission or earlier (including by background resubmission), is
  `.accepted(by:)` whatever another refusal says, and a terminal refusal the SDK did not record,
  because another endpoint's submission failed at the transport level, is `.timedOut` (pending). Migration preparations
  keep reporting the first refusal, as before. A refusal is terminal only if the transaction can
  never become valid on a later attempt; each kind is recognized from an explicit list of zcashd
  and Zebra messages (the lists live in one place, `SubmitRefusal`, with each entry's source, and
  match the Android SDK's). Under error code `-25` or `-26`: `.tooLarge` names a size limit (a
  relay's `exceeding the configured mempool maximum`, Zebra's `ZIP 218` limit, zcashd's
  `bad-txns-oversize`); `.expired` names an expiry (`tx-overwinter-expired`, `tx-expiring-soon`,
  `expired`, Zebra's `greater than its expiry`); `.invalid` names only a signature, proof or
  structural failure (zcashd's `bad-txns-invalid-joinsplit-signature`, `bad-txns-joinsplit-`,
  `bad-txns-sapling-bundle-invalid`, `bad-sapling-bundle-authorization`,
  `bad-orchard-bundle-authorization`, `bad-txns-vout-`, `bad-txns-txouttotal-toolarge`,
  `bad-txns-txintotal-toolarge`, `mandatory-script-verify-flag-failed`, `bad-txns-no-`;
  Zebra's `MUST represent a valid signature`, `proof MUST be valid`,
  `proof is malformed`, `proof or signature verification failed`, `proof verification failed`,
  `proof has a non-canonical size`). A refusal saying the server already holds the transaction
  (`already-in`, `txn-already-known`, `already in block chain`, Zebra's
  `already exists in mempool`), under any code, counts as that server's acceptance. Every other
  failure is inconclusive and the transaction keeps being resubmitted: a transport error, a
  refusal that depends on the server's view of the chain or its mempool (`unknown-anchor`, as when
  the server has not reached the wallet's anchor yet, `duplicate-nullifier`, `inputs-spent`,
  `inputs-missingorspent`, `txn-mempool-conflict`, `Missing inputs`, `min relay fee`,
  `too-long-mempool-chain`, `non-final`, and zcashd's version and consensus-branch checks
  `bad-tx-` and `tx-version`, which a node lagging near a network upgrade can apply to a
  transaction that becomes valid once it catches up), and any unrecognized refusal. A transaction
  refused only inconclusively keeps its funds reserved until it expires. These lists are the SDK's
  reading of the node implementations and still need confirmation from the node teams.
- `GiftCardRedeemer.redeemProgress()` returns an `AsyncStream<RedeemProgress>` reporting each
  redemption round when its transactions are submitted and when they are mined, with the
  transactions' ids and the notes and value the card still holds (`remainingNotes`,
  `remainingValue`). A card redeemed in one transaction, the only kind this version creates,
  reports one submitted round with nothing remaining.
- `Synchronizer.rejectedTransactionIdsStream` (also on `ClosureSynchronizer` and
  `CombineSynchronizer`) publishes the raw ids
  (`ZcashTransaction.Overview.rawID`) of the transactions a server refused terminally while none accepted them,
  emitting the current set on subscription and on every change. A transaction leaves it when it
  expires or the wallet is wiped. The protocol provides a default (always empty), so existing
  conformers compile unchanged.
- `GiftCardRedeemer.redeem(to:memo:recordIn:sizeBound:)` holds the claim to a
  `TransactionSizeBound`, such as `TransactionSizeBound.forProvingMemory(availableBytes:)`.
  `redeem(to:memo:recordIn:)` is this call with `.consensus`.

## Changed

- Every outer OHTTP request (the sealed POST and the key configuration fetch) now carries the fixed
  `User-Agent: zodl-ohttp/1`, set on each request after the profile headers, so the OHTTP relays
  cannot tell clients apart by app version or OS. It was `zodl-ohttp/1.0`. The `user-agent` of the
  inner, encrypted gRPC request is now the same `zodl-ohttp/1` (was `zodl-ohttp-swift/1.0`), so it
  no longer differs per platform either. Other inner request headers are unchanged.
- The Slipstream engine behind `SlipstreamSynchronizer` and `SlipstreamEngine` now sends the same
  fixed `User-Agent: zodl-ohttp/1` on every request to an OHTTP relay (the encapsulated POST and the
  key configuration fetch, including its DNS-over-HTTPS lookups), where it sent
  `zodl-slipstream-ohttp/0.1`. The relays see the client's address, and a Slipstream-specific
  value let them tell its users apart from other Zodl clients. Encapsulated request headers are
  unchanged.
- `ZcashError` and `ZcashErrorCode` gain `rustProposalTransactionTooLarge` (`ZRUST0174`),
  `rustProposalTransparentMemo` (`ZRUST0175`) and `rustProposalUnsupportedAddress` (`ZRUST0176`).
  An exhaustive `switch` over either stops compiling until they are handled; see `MIGRATING.md`.
- A shortfall found while selecting change now throws `rustProposalInsufficientFunds` with both
  amounts from `proposeTransfer`, `proposefulfillingPaymentURI` and `proposeSendMax`, where it
  previously surfaced as the call site's own case with `RustErrorKind.changeSelectionFailed`.
- `RustErrorKind` gains `transactionTooLarge` and `transparentMemo`. An exhaustive `switch` over it
  stops compiling until they are handled.
- `proposeSendMax(accountUUID:recipient:memo:mode:)` (on `Synchronizer`, `ClosureSynchronizer` and
  `CombineSynchronizer`) types every failure a wallet is expected to explain. A balance spread over
  more notes than one transaction can spend within the block size limit is now refused when the
  proposal is made, throwing the new `ZcashError.rustProposalTransactionTooLarge` (`ZRUST0174`);
  before, the proposal succeeded and only creating its transaction failed. A memo for a transparent
  or TEX recipient throws the new `rustProposalTransparentMemo` (`ZRUST0175`), and a recipient with
  no receiver the wallet can pay throws the new `rustProposalUnsupportedAddress` (`ZRUST0176`).
  Each of these previously surfaced as `rustProposeSendMaxTransfer` (`ZRUST0129`), which now
  carries only the remaining, unclassified failures: a `catch` keyed on it no longer sees them.
  None of the new cases carries the recipient, the memo or an amount.
- `proposeTransfer(accountUUID:recipient:amount:memo:)` and
  `proposefulfillingPaymentURI(_:accountUUID:)` throw `rustProposalTransactionTooLarge`
  (`ZRUST0174`) for a payment whose transaction would not fit in a block, instead of
  `rustProposeTransfer` or `rustProposeTransferFromURI`.
- `TransactionSubmissionStatus` has a new case, `rejected(SubmitRejection)`: the nodes the
  transaction was submitted to explicitly refused it, every refusal terminal, and none accepted it. The SDK then stops
  resubmitting it in the background, where it previously retried until expiry; its inputs stay
  reserved until it expires. A transaction with a retry plan (the endpoints given to
  `Broadcaster.submit` or `releaseForResubmission`) is recorded as rejected once every endpoint
  gave an explicit server answer, none accepted it and every refusal was terminal, whether on
  submission or on a background retry; a refusal that may be transient (`min relay fee`,
  `too-long-mempool-chain`, `unknown-anchor`, `txn-mempool-conflict`, a local refusal, any
  unrecognized message) from any endpoint keeps it pending and resubmitted, even beside a terminal
  refusal from another endpoint. A transport failure (a lost connection, a timeout, any
  thrown error) is not an answer, because the server may have accepted the transaction and only
  its reply was lost: beside it the transaction stays pending, background resubmission keeps
  retrying, and a later acceptance clears it while a later explicit refusal completes the verdict.
  An endpoint still in flight at the response deadline
  keeps the transaction pending: `Broadcaster.submit` returns `.timedOut`, and once every
  endpoint's submission has ended the SDK records a late acceptance, or the rejection the complete
  answers make. Any acceptance, including a late one, clears the rejection. Transactions submitted by `createProposedTransactions` or
  `createTransactionFromPCZT`, which keep no retry plan, are never recorded as rejected, and
  neither are Orchard migration transactions, which are resubmitted until they expire, as before:
  preparations handed out by `takeMigrationPreparation(accountUUID:byTxid:)`, and the sweeps built
  from a `proposeOrchardToIronwoodMigration` or `proposeImmediateMigration` proposal, whether by
  `Broadcaster.createProposedTransactions` or from the PCZT `createPCZTFromProposal` returns. The
  SDK records the mark under the transaction id, which a PCZT commits to from its creation, so it
  holds through the PCZT's serialization, proving and signing and across a restart. An
  exhaustive `switch` over `TransactionSubmissionStatus` stops compiling until the new case is
  handled. See MIGRATING.md.
- `ZcashError` and `ZcashErrorCode` have new cases, starting with `giftCardTooManyNotes` (`ZGIFT0017`):
  `GiftCardRedeemer.redeem` throws it for a card holding more notes than one claim transaction may
  spend within its size bound or a block, before anything is created or broadcast, where it threw
  `rustProposalTransactionTooLarge`. Two more, `giftCardRoundFailed(_:_:)` (`ZGIFT0018`) and
  `giftCardRoundExpired(_:_:)` (`ZGIFT0019`), are thrown by a redemption of several rounds when a
  round after the first is not accepted, or a round is not mined before it expires; each carries
  the round and the ids of every claim transaction sent so far. This version redeems in one
  transaction and does not throw them yet. An exhaustive `switch` over either type stops compiling
  until the new cases are handled.

## Fixed

- The macOS slice of the released `libzcashlc.xcframework` is now a versioned framework bundle
  (`Versions/A` with `Versions/Current` and top-level symlinks). The release archive keeps those
  links. macOS apps that embed the binary SDK no longer fail Xcode's Validate step with "contains
  Info.plist, expected Versions/Current/Resources/Info.plist". The iOS slices are unchanged.

- Connections over Tor (`TorClient`, including `TorClient.connectToLightwalletd(endpoint:)`, and
  `SlipstreamSynchronizer`'s sync with Tor enabled) no longer fail outright while the Tor
  network's consensus omits its `bandwidth-weights` line, as it has intermittently since
  2026-11-15. Every guard relay then weighed zero, so the Tor client found no usable guard, built
  no circuit, and Tor startup timed out. The Rust core now uses Arti 0.44, which picks guards
  uniformly at random while the weights are missing; Tor can be slower than usual then, and
  selection returns to bandwidth weighting once the consensus carries the weights again. No
  caller changes are required.

- Coinholder voting on predefined servers with Tor off
  (`Synchronizer.makeVotingRoundSession(backend:inputs:binding:route:isCustomServer:epoch:)` with
  `.direct` and `isCustomServer: false`) no longer refuses to open a round session whose vote
  servers include `svote.zcashlabs.com`, `207-180-214-226.sslip.io`, `vote.atlasstaking.com`,
  `zvote.polkachu.com`, `zvote.cros-nest.net` or `vote.infra.cypherpunk.com`. Those hosts were
  missing from the OHTTP host list, so opening the session failed before anything was sent
  ("cannot reach predefined vote server … not supported by the OHTTP gateway") and the round
  could not be entered. They now ride OHTTP like the other predefined servers.
  `OHTTPEndpoints.proxyAllowedHosts` and `OHTTPEndpoints.isProxyAllowlisted(host:)` include them,
  `OHTTPEndpoints.proxyHost(for:)` returns their host unchanged instead of `nil`, and
  `httpRequestOverOHTTP(for:viaTor:)` and `httpStreamOverOHTTP(for:viaTor:)` accept requests to
  them instead of throwing `ZcashError.ohttpUnsupportedHost`. The OHTTP gateway of the
  installed configuration must forward these hosts as well; until it does, requests to them fail
  at the gateway. No caller changes are required.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3547500.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3567500.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4600000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4610000.json
````

# 8.0.0 - 2026-11-06

## Added

- `OHTTPNetworkConfiguration` (gateway host, relay URL, key DNS name and signing public key of one network),
  `OHTTPConfiguration` (mainnet and testnet) and `OHTTPEndpoints.configure(_:)` install the OHTTP configuration
  at runtime. Call it once at launch, before any other SDK use. `OHTTPEndpoints.configuration` returns the
  installed one. Passing `nil`, or never calling it, leaves OHTTP off. An invalid configuration throws the new
  `ZcashError.ohttpConfigurationInvalid` (`ZTSRV0009`), whose message names the field and the rule but never
  the value; descriptions and `dump` of the configuration types never show the values either. An exhaustive
  `switch` over `ZcashError` must handle the new case.

- `OHTTPEndpoints.gatewayHost(for:)` returns `String?`: the gateway host `configure` installed for the
  network, or `nil` until it does. Use it when constructing gateway endpoints instead of a fixed hostname.

- The binaries carry no OHTTP configuration, and a source build needs no OHTTP inputs. Whatever the app
  passes to `configure` is in the app and subject to its own protection.

- While OHTTP is off for a network, that network's gateway host is treated as a plain lightwalletd server,
  requests to the proxied third-party hosts (the CoinMarketCap, NEAR and Flexa aliases) fail, and the
  predefined voting servers are reached directly (Tor still applies). With a configuration for the
  wallet's network they ride OHTTP and fail closed.

- Public keys verified under one configuration are never reused under another; `configure` replaces the
  previous configuration completely.

- `Broadcaster.resubmitUnacceptedTransactions(through:timing:)`, and `resubmitUnacceptedTransactions(through:)`
  with the default timing, send every transaction that was submitted but that no server has accepted yet
  through the given server, once and right away, and add that server at the end of each transaction's retry
  plan; Public and Manual background resubmission keeps trying the recorded servers first. Meant for a wallet
  whose user moved to another server while sends were stuck, such as during a private relay outage. Each report says whether
  the server took the transaction. The server receives these transactions with the device's network address
  unless the route hides it (Tor). Custom `Broadcaster` conformers inherit a no-op and need no changes.
- `TorTransitionProviding` exposes retained `TorTransitionState` and updates on `SlipstreamSynchronizer`.
  `requestTorTransition(enabled:)` immediately fences new requests and cancels an opposite startup.
  Its `TorTransitionRequest.apply()` activates once after the host acquires its transaction guard;
  `wait()` only observes, and `cancelBeforeApplying()` cancels a dormant ticket.
  This Tor transition API adds no requirements to `Synchronizer`.

- `OHTTPHealthContext.complete(_:failed:allFailedAttempts:)` accepts the complete finite set of
  attempts whose failures determine an all-failed business result. Use distinct, finished attempts
  for every failed branch; mixed or unknown results, missing or invalid children, and groups beyond
  64 terminal request identities supply no qualifying evidence. Every child must have terminal
  transport failures for the same route and generation. Original request identities and global
  health observations are preserved; `failed: false` supplies no evidence and does not consume
  children. Publish the original business result and release transaction/wallet guards before awaiting
  completion, which retains existing backpressure and cancellation behavior. Existing call sites
  using `failedAttempt` need no changes.

- `OHTTPHealthContext.withBackground(operation:)` clears inherited user-operation attribution for
  automatic refreshes, retries and other background work. Wrap those awaits in this scope; real
  requests still update global connection health.

- Concrete synchronizers implement `OHTTPHealthProviding` to create a health session and run a
  fresh read-only diagnostic using their selected OHTTP endpoint and Tor runtime. Diagnostics use
  one 5-second direct or 20-second Tor budget across admission, keys, retries, and response collection;
  native resource cleanup can extend completion. Explicit relay pauses prevent dispatch.
- Real Swift OHTTP requests now contribute typed route and backend evidence without changing RPC
  results or retry behavior. Use `OHTTPHealthContext.withAttempt` with a distinct `OHTTPHealthAttempt`
  for each network alternative. Pass the explicitly failed token as `failedAttempt` to `complete`;
  omitting it reports business failure with no attributed final network evidence. Earlier optional
  failures must not be attributed to an unrelated local failure. Publish the business result before
  awaiting completion delivery. Attempt identities remain local and are never sent on the wire.

- `OHTTPHealthSession(route:generation:)` adds retained OHTTP health snapshots and operation completion
  updates without changing `Synchronizer`. Initialization throws when the native capability is unsupported.
  Use `OHTTPHealthContext.withOperation` to correlate child work locally, then publish the business result
  before awaiting `OHTTPHealthContext.complete(_:failed:)`. Completion includes its own bounded evidence;
  a stalled update consumer applies backpressure after 64 completions. Drain updates without waiting for
  UI interaction, and cancel the consumer or call `close()` when retiring the route. Compare evidence
  using `OHTTPHealthClock` and reject historical or older-generation observations as fresh traffic.

- `Synchronizer.httpStreamOverOHTTP(for:viaTor:)` sends an HTTP request through the OHTTP relay and
  gateway like `httpRequestOverOHTTP` and returns once the response head is in, with the body read
  as the gateway sends it (`OHTTPStreamedResponse`): a server-sent event stream arrives event by
  event, and a body that breaks off before the gateway's final chunk throws. In Tor mode the relay
  leg, read as it arrives too, rides Tor.

- `OHTTPURLProtocol` sends every request of the sessions it is registered in through
  `httpStreamOverOHTTP`, mapped to the host's gateway alias; a host with no alias fails and never
  goes out directly. `OHTTPURLProtocol.session(configuration:headers:delegate:delegateQueue:)` also
  passes header fields the session would set (`Last-Event-ID`), which a `URLProtocol` is not given.

- `api.flexa.co` maps to the mainnet gateway alias `flexa.zodl.com`, whose `Authorization` is the
  client's own and goes through (the gateway replaces only the placeholder publishable key).

## Changed

- OHTTP requests are padded to fixed size buckets (`zodl-ohttp-client` 1.0). A lightwalletd
  `SendTransaction` is padded to 16 KiB, or to 32 KiB and then multiples of 32 KiB when larger.
  Every other request is padded to the next multiple of 4 KiB. The relay and the network see a few
  request sizes only.
- The FFI XCFramework now supports ARM64 only on iOS devices, iOS simulators, and macOS.
  Intel Macs and x86_64 simulators are no longer supported. Use an Apple Silicon Mac and an
  ARM64 simulator; macOS 14 and iOS 16 remain the minimum versions.

- Custom `Synchronizer` conformers and test doubles must implement
  `httpRequestOverOHTTP(for:viaTor:)` and `httpStreamOverOHTTP(for:viaTor:)`;
  existing conformances without these
  members no longer compile. The SDK's concrete synchronizers already supply them.
  OHTTP HTTP calls require a supported gateway destination and fail without a direct fallback.
  The legacy `httpRequestOverTor(for:retryLimit:)` remains Tor-only, including for supported
  external services; it does not select OHTTP. See `MIGRATING.md` for exact signatures.

- `Synchronizer.makeVotingRoundSession(backend:inputs:binding:route:isCustomServer:epoch:)`
  requires `isCustomServer` before `epoch`; existing call sites must pass it explicitly.
  With `.direct`, pass `false` for predefined servers to use OHTTP (unsupported chain/PIR
  destinations fail closed), or `true` for voter-supplied servers to use direct HTTP(S) according to
  the endpoint URL, subject to existing network and endpoint validation.
  With `.tor`, both choices use Tor to reach the servers directly. PIR shares the session route.

- The default Sapling parameter mirror is
  `https://raw.githubusercontent.com/zodl-inc/zcash-sapling-params/main/`.
  In Private, Public and Manual modes, downloads use direct HTTPS with Tor off and Tor with
  Tor on. They do not use OHTTP. Existing parameter caching and SHA-256 verification remain;
  applications using `SaplingParamsSourceURL.default` need no call-site edits.

- OHTTP relay connections detect silent calls from received traffic and per-call stall limits
  without HTTP/2 keep-alive PINGs, so slow or Tor connections are not retired for a late PING
  response. A connection whose response body stays silent past its timeout is no longer reused.

- `SlipstreamEngine.open`, `setAlternates`, `notifyTxChange`, `close`, `reopen`, `snapshot` and
  `drainEvents` now have explicit `async` signatures. External actor calls already using `await`
  are unchanged; actor-isolated callers must add `await`.

- `TorClient.isolatedClient`, `httpRequest`, `getExchangeRateUSD`, `connectToLightwalletd`,
  `sleep` and `wake` are explicitly asynchronous so a cold client can await bounded Tor startup.
  Existing external actor calls using `await` need no edits; synchronous actor-isolated callers
  must now await them.

- Sapling parameter files are now verified with SHA-256 instead of SHA-1.

- OHTTP key-configuration response size limit (64 KiB) is now enforced incrementally while reading
  the body, not post-read. The per-request limit is carried through every HTTPSender implementation
  (clearnet URLSession and Tor) so that key-config GETs use the 64 KiB limit and relay POSTs use
  the 257 MiB limit. Addresses ZIP MUST requirement.

- OHTTP voting route now tracks whether the `on_dispatch` callback fired. Failures before dispatch
  (e.g., key-config fetch, relay connect) are classified as Transport (safely retriable); failures
  after dispatch are Ambiguous (no retry). Previously all failures were marked after-dispatch.

- An OHTTP relay's 429 is back-off, not a failure of the relay as a key source: a key-configuration
  fetch the relay answers 429, or one made while the relay's pause runs, fails with that 429 and never
  falls back to the DNS-over-HTTPS resolvers. A 429 that carries no usable `Retry-After` now starts a
  30 s pause (`OHTTPTransport.defaultRateLimitPause`, the ZIP's reference default); it started none.

- An OHTTP caller that is cancelled while the shared key-configuration fetch of its relay runs now
  stops waiting at once (`CancellationError`); the fetch runs on for the other callers and its key is
  still stored.

- A non-2xx answer of the OHTTP relay (an error page) is read up to 64 KiB
  (`OHTTPTransport.maxErrorBodyBytes`), a fixed guard whatever the call's own ceiling; the read stops
  there and the answer is reported by its HTTP status (`OHTTPError.httpStatusError`, a 429 with its
  `Retry-After` honoured) rather than as `responseTooLarge`. Over Tor the Rust connector applies the
  same fixed 64 KiB guard while reading (it takes the status from the retry filter, which
  `zcash_client_backend` calls before the body collector); an error page past it is reported by its
  status, with an empty body, instead of failing as too large.

- The transparent-address RPCs of an OHTTP gateway endpoint (`checkSingleUseTransparentAddresses`,
  `updateTransparentAddressTransactions`, `fetchUTXOsByAddress`) ride the OHTTP transport like every
  other call of that endpoint, on an isolated Tor circuit per call in Tor mode; the wallet half runs
  through the new `zcashlc_single_use_taddr_to_check`, `zcashlc_schedule_single_use_taddr_check` and
  `zcashlc_transparent_address_utxo_start_height` FFI. A gateway host is no longer dialled over Tor
  by the Rust connector at all: `zcashlc_tor_connect_to_lightwalletd` refuses it (see
  `rust/CHANGELOG.md`). A transaction height a block height cannot hold, other than lightwalletd's
  `u64::MAX` for an unmined transaction, is now an error on this path as on the Tor gRPC one.

- Sapling parameter Tor downloader now creates the destination directory before writing its temporary
  file, fixing ENOENT when the SDK caller supplies a new parameters directory.

- OHTTP relay posts over Tor (`httpRequestOverOHTTP`, the lightwalletd and migration OHTTP clients)
  are tried again on a new isolated circuit, twice at most, when they fail to reach the relay
  before any of the sealed request was sent (Tor stream or TLS); a sealed request is still never
  resent. They were not retried at all.

- OHTTP now routes `GET https://raw.githubusercontent.com/valargroup/token-holder-voting-config/*`
  through the mainnet gateway. The host is returned unchanged (passthrough by :authority header),
  so the inner request authority is `raw.githubusercontent.com` itself. Other paths on
  raw.githubusercontent.com remain rejected as unsupportedPrivateDestination.

- `TorClient.httpRequest(for:maxBytes:retryLimit:)` now has a default value for `maxBytes`
  (257 MiB), preserving compatibility with existing callers that do not specify it.

- A streamed answer read over Tor (`httpStreamOverOHTTP` in Tor mode, and `OHTTPURLProtocol`
  sessions in Tor mode) now fails with `URLError.timedOut` when no body bytes arrive for the
  request's `timeoutInterval`, instead of waiting forever.

- `SlipstreamSynchronizer.switchTo(endpoint:)` made after `wipe()` completes and before the next
  `prepare(with:walletBirthday:name:keySource:)` now only records the endpoint: that `prepare`
  fetches the new wallet's provisioning anchor (a restore's chain tip, a new wallet's tree state)
  from it and opens the engine there. The switch used to reopen the engine at once, recreating the
  wallet database the wipe had just deleted, so a host could move a reset wallet only after
  `prepare`, by which time its anchor had been fetched from the server in use before the wipe. A
  host that resets a wallet to leave a server should now switch after the wipe and before
  preparing; without that switch the next wallet stays on the server in use before the wipe, as
  before. A switch made while that `prepare` is opening the engine is applied once the engine is
  open, so the engine ends on the server of the last switch. `SDKSynchronizer` is unaffected.

- OHTTP transport upgraded to Chunked OHTTP (draft-ietf-ohai-chunked-ohttp-08). The Swift SDK now
  uses `encapsulate_chunked_request` and `ChunkedResponseDecoder` from `zodl-ohttp-client` to seal
  requests as `message/ohttp-chunked-req` and incrementally decode `message/ohttp-chunked-res`
  responses. Relay and gateway endpoints must support chunked OHTTP; single-shot RFC 9458 OHTTP is
  no longer used. See PR #4 in zodl-inc/ohttp.

## Fixed

- `make configure-local-ffi` gives the local FFI's macOS framework the versioned bundle layout
  required when embedding in macOS apps, as `Scripts/init-local-ffi.sh` already did. The release
  XCFramework keeps its existing layout. No caller changes are required.

- `SDKSynchronizer` background transaction retries use only the selected Private gateway,
  retaining recorded retry plans for later Public or Manual use. Awaiting transactions and
  unavailable consent records remain unsent. Legacy retries honor the selected endpoint's
  custom single-call timeout, including after server switches; failed validation retains the
  previous route and timeout. No caller changes are required.

- `SlipstreamSynchronizer.start`, `stop`, `stopAndWait`, `switchTo`, `restartSync`, `prepare`,
  `importAccount`, `deleteAccount`, `rewind`, stall recovery, Tor transitions and `wipe` now cancel
  pending background transaction retries before waiting for lifecycle work.
  Retries registering while a lifecycle request is still joining the queue remain cancelled.
  A route switch or completed stop still waits for an active sender to finish. Cancellation retains
  already-known acceptance and submission consent, stops later transactions/endpoints and does not
  advance the completed retry cadence. No call-site changes are needed.
- `SlipstreamSynchronizer` retries and per-endpoint submissions share one `LightWalletEndpoint.singleCallTimeoutInMillis`
  budget (30 seconds by default) across route admission, OHTTP key fetch, height check, send and
  known-transaction lookup, including native Tor requests. Expiry fails closed; resource cleanup
  finishes before lifecycle work proceeds and can extend completion beyond the network budget.

- Pending transaction retries use only the selected Private gateway after an endpoint switch,
  including transactions whose saved retry plans contain public servers. Switches wait for earlier
  retries to finish, and stopped or wiped wallets discard stale queued retries. Stopping or changing servers
  can wait for an already-running retry before the native engine is interrupted at its next block boundary. Submission consent,
  accepted history, the five-minute retry policy and Public/Manual retry behavior are preserved.

- `SlipstreamSynchronizer.restartSync(at:)` rejects gateways from the other wallet network before
  cancelling Tor transitions or stopping or reopening the engine. `TorClient.httpRequest` throws an
  ordinary error for negative response size limits before preparing Tor; zero and positive limits
  keep their existing behavior.

- OHTTP health reports preserve relay failures when DNS key fallback fails. Third-party backend
  rate limits no longer pause lightwalletd health probes; relay rate limits still do.

- OHTTP health probes that expire while waiting to dispatch or preparing a request report an inconclusive
  result instead of a network outage, including after a successful key fetch. No call-site changes are needed.

- `SlipstreamSynchronizer.wipe()` cancels an active background transaction retry before waiting for it
  to finish, so a retry awaiting cancellation cannot block cleanup. Wallet files remain protected until
  that retry finishes. No call-site changes are needed.

- OHTTP requests remain reliable when relay connections rotate during request setup; no call-site changes are needed.

- OHTTP DNS fallback honors each resolver’s rate-limit deadline independently, so one
  throttled resolver does not prevent another resolver from restoring connectivity.

- OHTTP requests lowercase ASCII letters in the wire authority while preserving its port and
  the method, path, query and body. Mixed-case gateway hosts now reach the configured backend.
  No call-site changes are required.

- OHTTP decoding rejects individual plaintext response chunks above 64 KiB and authenticated
  empty non-final chunks. Gateways must use chunks of at most 64 KiB; larger total responses
  remain supported when split into valid chunks. Public function signatures are unchanged.

- Native source-build wrappers reject malformed OHTTP gateway/DNS names and relay URL schemes
  before starting Cargo, without including configured values in validation errors. No call-site changes are required.

- `SlipstreamSynchronizer.prepare` throws the `Initializer`'s URL parsing error (`urlsParsingError`)
  before preparing, as `SDKSynchronizer.prepare` does.

- Gateway detection, relay selection, signed-key verification, DNS fallback and voting routes use
  the configured network hosts, including ASCII case-insensitive caller hosts. Unknown hosts and
  gateways from the other wallet network remain rejected. No call-site changes are required.

- `SlipstreamSynchronizer.start(retry:)` revalidates retained Tor intent after a stopped or failed startup.
  Failed required restarts after `switchTo(endpoint:)` or `restartSync(at:)` retain the prior endpoint
  and block new networking until restoration, including when Tor is turned off during the switch.
  A newer explicit server choice or wallet wipe retires that restoration target. No call-site changes are required.
- Cancelling a queued Tor preparation no longer waits for an unrelated wallet's native bootstrap.

- Expired or cancelled Tor acquisition now owns safe retirement of the old native sync loop,
  while admitted broadcasts retain their resources, route and result. Retirement cannot apply an
  expired replacement or stop a newer installed route, and observer failure stays immediate.
- Tor startup APIs now return the same typed failure shown by their state stream, including HTTP
  and native timeouts and later ordinary sync starts; cancellation remains `CancellationError`.

- `SlipstreamSynchronizer.tor(enabled:)` now stops the old pass and waits for both required Tor
  owners before resuming an intended-running wallet. Idle wallets remain idle. Failed enablement
  keeps Tor required, and new network work fails with `TorTransitionState.Failure.routeUnavailable`
  until a successful route choice. Already-admitted broadcasts retain their route and original
  result, including outcome recovery and multi-endpoint propagation after acceptance. The existing
  nonthrowing `Broadcaster.submit` reports a refused admission as `.unreachable` and retains the
  created transaction's intended retry endpoints without recreating plans after a wipe.
- An idle Tor enable keeps its completed ticket result while a later normal sync start publishes
  fresh pending, ready or failed state for the native owner it now requires.
- Wallet and account provisioning now retain their admitted route through native restore-anchor
  work, and new provisioning and server-selection probes cannot bypass a pending route fence.
- Explicit Tor choices have a 30-second acquisition budget, including host guard waiting, followed
  by a shared 60-second startup budget after safe stop. Stop, wipe, prepare and endpoint replacement
  invalidate pending choices. Superseded diagnostic sessions are cancelled; create a new health
  session after the replacement binding becomes ready.


- Cold `TorClient` startup now leaves the actor responsive and cancels native bootstrap when
  its final waiting caller cancels or the client closes. Standalone cold startup uses a 60-second
  deadline including worker waiting, and late results cannot restore a closed client. Prepared isolated clients
  remain usable after the base client closes.

- Migration OHTTP key preparation failures are included in `OHTTPHealthContext.complete`
  evidence for the selected failed attempt, for direct and Tor routes. Transaction results,
  key fallback and successful key preparation behavior are unchanged. No caller changes are needed.

- Buffered OHTTP health retains authenticated gRPC rejection status when later decoding fails.
  Policy rejections (7 and 16) and backend unavailability (14) keep their health classification
  through a missing final chunk. A zero status alone never establishes complete-body success,
  and original RPC errors and HTTP rejection precedence are unchanged.

- `OHTTPHealthSnapshot` preserves ordinary recovery evidence beside diagnostic observations
  and later completions from older requests. Ordinary route success keeps its greatest request
  start and original metadata; failure ordering is unchanged. No caller changes are needed.

- The source-built native dependency includes the rejected-response body-failure classification
  correction. All five configured architectures use the same pinned native revision.

- `probeOHTTPHealth(session:)` preserves authenticated inner HTTP and gRPC rejection outcomes,
  including the original Retry-After deadline. RPC errors and caller code are unchanged.

- Both synchronizers retire OHTTP health sessions before committed engine or service replacement
  and wallet wipes, including failed replacements. A retained binding reports when the selected
  route settles. Retired diagnostic probes cancel, drain admitted work, and cannot deliver evidence
  or late rate-limit replay to replacement sessions.
  An unexpired server pause accepted before retirement still prevents diagnostics on the same route after replacement.
  Consumers should retain `OHTTPHealthProviding.ohttpHealthBinding`, wait for its ready publication,
  and create a new session through that provider after resource replacement. Recheck
  `OHTTPHealthSession.bindingID` against the ready binding and `OHTTPHealthSession.isValid` before
  consuming evidence or probing. `OHTTPHealthError.bindingUnavailable` defers setup until the binding
  is ready. Provider probes cancel foreign, retired and directly constructed unbound sessions before
  dispatch; direct session construction does not establish provider ownership.

- `OHTTPHealthContext.complete` now attributes submission failures to the terminal failed request,
  including preflight, multi-endpoint submission, migration and gift-card redemption. Accepted
  fallback, known-on-server recovery, local creation failures and unresolved timeouts do not reuse
  earlier network failures. Transaction results and retries are unchanged. Keep `withAttempt` active
  while consuming a submission stream, then publish the business result and release transaction
  guards before calling `complete`. Attempts retain at most 64 terminal request identities; exceeding
  that limit leaves the completion without attributed evidence.

- OHTTP health preserves an authenticated rejection when response decoding or body collection fails.
  Diagnostic key fallback stops on a known rate limit, and Retry-After keeps its original head-time
  deadline through delayed bodies and cleanup. Public RPC errors and submission behavior are unchanged.

- `SlipstreamSynchronizer` preserves restore progress across retries and stop/start on the same
  engine instance, and limits rewind-related drops to reopened work. No caller changes are required.

- `SlipstreamSynchronizer` keeps work-based sync progress through a temporary fallback to block-based
  progress, so the reported progress no longer drops when the work estimate returns. No caller changes
  are required.

- `SlipstreamEngine.stop()` and `stopForWalletChange()` both request scan interruption between
  blocks; the interrupted scan batch is scanned again by the next session while earlier committed
  progress remains. Stopping can still wait for current work, queued computation and writes.
  Wallet-changing operations still use `stopForWalletChange()` to identify host intent and require a quiescent stop report before
  mutation. No caller changes are needed.

- Sapling parameter downloads over Tor preserve on-demand runtime preparation and use one
  30-minute total GET budget across preparation, admission, retries, and body collection. A slow
  valid body can complete after the backend's default 60-second body timeout. Downloads still
  validate before atomic installation, retain their response-size limits, and discard temporary
  files on failure or cancellation.

- `SlipstreamSynchronizer.switchTo(endpoint:)` and `restartSync(at:)` now move retained Swift
  RPC consumers to the selected endpoint along with the sync engine, including public server ↔ OHTTP
  gateway transitions. Selecting a server after a wipe also updates RPC routing while leaving the
  wallet database closed until `prepare`. Broadcasters keep their existing identity and no caller
  API changes are required.

- OHTTP gateway connections keep checking single-use transparent addresses exposed within the previous
  24 hours of target time across NU7, and recheck unfunded addresses using the next block's target
  spacing. After activation they previously checked only eight hours of exposure and delayed rechecks
  three times as long. Custom networks follow their registered activation heights. No caller changes
  are required.

- Voting rounds with NU7 snapshots are now supported. Public API signatures are unchanged.
  For custom regtest snapshots at height 11 or later, the registered activation schedule must
  select NU7; otherwise opening the voting session rejects the consensus-branch mismatch.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3540000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3545000.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4580000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4590000.json
````

# 7.0.1 - 2026-11-02

## Fixed

- The Rust core's HTTP/2 connections now run on `h2` 0.4.20: the gRPC connections to lightwalletd,
  which carry `SlipstreamSynchronizer`'s sync and every lightwalletd request sent over Tor
  (`TorClient.connectToLightwalletd(endpoint:)`), and the voting crate's HTTPS requests. It closes a
  connection whose server floods it with small HTTP/2 DATA frames, failing the calls on it, where
  the flood was previously processed without limit. lightwalletd's block streams, which send one
  small frame per compact block, stay within the limit. No caller changes are required.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3532500.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3537500.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4550000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4570000.json
````

# 7.0.0 - 2026-10-27

## Added

- `TargetBlockSpacing(network:)` describes a network's proof-of-work target spacing: 150 seconds a block
  before Blossom, 75 from Blossom and 25 from NU7, at the network's activation heights. `spacing(at:)`
  is a block's spacing, `seconds(from:to:)` the summed target time of the blocks after `from` through
  `to` (negative when `to` is lower), and `estimatedSeconds(from:to:secondsPerBlock:)` the wall-clock
  time they take at `secondsPerBlock`, the measured pace of the era of block `from + 1`, so a caller
  switches its rate at the activation block: exactly `Double(to - from) * secondsPerBlock` unless a
  spacing change lies between, past which blocks take their own spacing scaled by the rate's speed
  relative to the target. Use it instead of multiplying block counts by 75 seconds. It is `Sendable`
  and `Equatable` (equal for equal network types). A custom network used before its `Initializer`
  registered it fails an assertion in debug builds and follows the 75-second schedule in release builds.
- `ZcashSDK.nu7ConsensusBranchID` (`0x77190ad9`) is the consensus branch ID of NU7, next to `nu63ConsensusBranchID`.
- `Synchronizer.setMigrationNetworkUpgradeGateBypass(_:)` turns the NU7 network-upgrade gate's bypass on or
  off for the synchronizer's migrations. It is for internal builds only: a production build must never turn it
  on. It is off by default. With it on, `migrationAdvanceStep(accountUUID:)` never answers
  `pausedForNetworkUpgrade(activationHeight:)`, the calls that plan, build, sign, store or rebuild a scheduled
  run are not refused with `migrationPausedUntilNetworkUpgrade(_:)`, and `restartCurrentMigrationStep(accountUUID:)`
  plans at every height; it does not disable the detection of an interrupted run. A conformer that does not
  support migration gets a no-op default.
- `Synchronizer.migrationAvailability()` returns a `MigrationAvailability`: what the migration may start at
  the wallet's next height, so an app can decide which options to offer before anything is planned. It takes
  no account and makes no network request; it is judged at the wallet's own chain tip, plus one, by the same
  gate that refuses the calls that plan, build, sign, store or rebuild a scheduled run. `phase` is
  `.available` (both the scheduled and immediate migration may start) or `.pausedUntilNetworkUpgrade`
  (the next block is before NU7: new scheduled work is paused). `activationHeight` is the network's NU7
  activation height in both phases, `nil` for a network that has none. `isImmediateLaneAvailable` remains
  `true` at every height for compatibility. Valid committed transactions may still be proved and broadcast
  before activation. Every submission still checks consensus branch, expiry and the submission server's
  height; none of these validity checks is bypassed.
  With `setMigrationNetworkUpgradeGateBypass(_:)` on, the phase is `.available` at every height. It throws
  `ZcashError.rustMigrationAvailability(_:)` for a wallet that has no chain tip yet (sync first) on a network
  with an NU7 activation height. A conformer that does not support migration throws by default.
- `Synchronizer.cancelMigrationRun(accountUUID:)` cancels the account's pending run without planning a new
  one: the run is stored as cancelled and eligible advisory note reservations are released. Recorded spends
  remain subject to the wallet's expiry and scan rules, even if network submission failed or was never attempted.
  Transactions already broadcast are unaffected on-chain and may still be mined, and a plan proposed earlier
  can no longer be committed. It is how an app ends a run
  that `migrationAdvanceStep(accountUUID:)` reported as `interruptedByNetworkUpgrade`, before it offers the
  user a new migration; afterwards `migrationAdvanceStep(accountUUID:)` answers `complete` for the run.
  Unlike `restartCurrentMigrationStep(accountUUID:)`, which cancels the same way and then plans, it plans
  nothing, so the NU7 gate never refuses it. With no run pending it succeeds and changes no stored run. It
  throws `ZcashError.rustMigrationCancelRun(_:)` for a rust-layer failure. A conformer that does not support
  migration throws by default.
- `TransactionSubmissionRefusal` says why the SDK refused to submit a transaction: it cannot be valid in the
  next block, which is the one after the higher of the wallet's chain tip and the latest block height reported
  by the server the transaction is about to go to. `wrongConsensusBranch` means it is built for another
  consensus branch than the next block's, as a transaction created before a network upgrade and still unsent
  is when the chain reaches it. `expired` means its expiry height is below the next block's. `code` is
  the stable local code the refusal is reported under, `-9101` and `-9102` respectively, which no server
  sends, and `description` carries no transaction data. A migration transaction is refused with
  `ZcashError.migrationSubmissionRefused(_:)`; any other transaction with
  `TransactionSubmitResult.submitFailure(txId:code:description:)` or `TransactionSubmissionOutcome.rejected(code:message:)`.

## Changed

- On mainnet, NU7 activates at height 3,543,405, as it does on testnet at 4,465,026. From that height the
  target block spacing is 25 seconds and the default expiry of SDK-built transactions is 120 blocks, so
  everything the NU7 entries describe applies to mainnet from there.
- A migration schedule keeps ZIP 318's delays and expiry windows, which the ZIP states in 75-second blocks,
  the same length in time once NU7 shortens the block: from NU7 they are three times as many blocks. The
  `nextExecutableAfterHeight` and `expiryHeight` of a `MigrationTransferProposal`, and the broadcast heights of
  the preparation steps, of a schedule planned from NU7 lie accordingly further apart, and a wait that crosses
  the activation keeps its length in time. Below the activation a reference block is one block, so heights
  there are unchanged. Measure a span of heights with `TargetBlockSpacing`, not at 75 seconds a block. The
  migration also waits 10 reference blocks before it treats a step that a reorg displaced as permanent: 10
  blocks below the activation and 30 from it, the same 12.5 minutes.
- From NU7, a transaction whose expiry height the wallet does not know is assumed to expire 120 blocks after
  the height at which the wallet first observed it, not 40: the 50 minutes it was at 75-second blocks, where 40
  blocks are about 17 minutes of 25-second ones. While such an unmined transaction stays inside that window,
  the notes and transparent outputs it spends are left out of `PoolBalance.spendableValue` and
  `AccountBalance.unshielded` and out of new proposals, so one that never mines holds its inputs 80 blocks
  longer than before, and the SDK asks the server about it for as long. Nothing changes from Blossom until
  NU7, and no caller changes are required.
- Building `libzcashlc` from source now requires Rust 1.97 or newer (was 1.91).
- `ZcashError` and `ZcashErrorCode` gain `compactBlockProcessorServerBlockHeightOutOfRange`
  (`ZCBPEO0025`). `SDKSynchronizer`'s sync fails with it on mainnet and testnet when the connected
  lightwalletd reports a chain tip above `Int32.max`, something only a broken or malicious server
  does; `switchTo(endpoint:)` reports it as `synchronizerServerSwitch`, and `SlipstreamSynchronizer`
  never reports it. An exhaustive `switch` over either type stops compiling until the new case is
  handled; see `MIGRATING.md`.
- `MigrationAdvanceStep` has two new cases, `pausedForNetworkUpgrade(activationHeight:)` and
  `interruptedByNetworkUpgrade(activationHeight:)`, so an exhaustive `switch` over it stops compiling until
  both are handled; see `MIGRATING.md`. `migrationAdvanceStep(accountUUID:)` answers them from the wallet's own
  chain tip, in front of the engine's step, around the NU7 activation, whose height `activationHeight` is. Neither
  names a transaction or carries an outlook, and a network with no NU7 activation height is never gated.
  - `pausedForNetworkUpgrade`: the next block is before activation, so a rebuild or re-plan waits. Ask again
    as the chain advances. Valid committed work may still be proved and broadcast until activation.
  - `interruptedByNetworkUpgrade`: the run cannot complete, because a transaction of it that is not mined was
    built for the consensus branch before activation, while the next candidate block uses the new branch.
    Cancel the run with `cancelMigrationRun(accountUUID:)` and offer a new migration. Other transactions of the
    run may already have mined or may still mine; interruption does not make every input available at once.
  - `reevaluate` is also the answer, around the activation, while the wallet's scan has not reached the last
    block before it and every unmined transaction built for the old branch may already have been sent: sync and
    ask again, and the answer becomes `interruptedByNetworkUpgrade` once the scan has reached that block without
    finding them.
- `ZcashError` and `ZcashErrorCode` gain `migrationPausedUntilNetworkUpgrade(_:)` (`ZRUST0159`), whose payload is
  the NU7 activation height of the wallet's network. While the wallet's tip plus one is below activation, the calls
  that plan, build, sign, store or rebuild a scheduled migration run throw it: `prepareNoteSplit`, `submitNoteSplit`,
  `proposeMigrationTransfers`, `signAndStoreMigrationSchedule`, `refreshStaleMigrationTransfers`,
  `createUnsignedNoteSplitPCZTs`, `storeSignedNoteSplitPCZTs`, `createUnsignedMigrationTransferPCZTs` and
  `storeSignedMigrationSchedulePCZTs`. Nothing is planned, built, signed, stored or broadcast, and the reads, the
  proving and broadcast executors and the immediate lane are not affected. It is judged at the wallet's own chain
  tip, and a network with no NU7 activation height is never gated. The judgment needs that tip, so a wallet that
  has none yet fails these calls with their rust error instead (sync first). That includes
  `refreshStaleMigrationTransfers`, which used to answer the empty schedule for an account with no stored run, or
  a terminal one, whatever the wallet's tip, and still does with `setMigrationNetworkUpgradeGateBypass(_:)` on or
  on a network with no NU7 activation height. An exhaustive `switch` over either type stops compiling until the
  new case is handled; see `MIGRATING.md`.
- `Synchronizer.restartCurrentMigrationStep(accountUUID:)` returns a `MigrationRestartOutcome` in place of a
  `MigrationSchedule`, so a call site that used the schedule stops compiling, and any conformer or test double
  must return the new type; see `MIGRATING.md`. It still cancels the stored run.
  - `replanned(_:)` carries the fresh schedule to re-confirm, as the call returned before.
  - `cancelledUntilNetworkUpgrade(activationHeight:)` is the answer while the wallet's next block is before NU7:
    the run is cancelled and nothing is planned, and `activationHeight` is the height at which the upgrade
    activates. The call succeeds, and a plan proposed before it can no longer be committed. Offer the user a new
    migration once the wallet's tip plus one reaches `activationHeight`.
- `ZcashError` and `ZcashErrorCode` gain `rustMigrationAvailability(_:)` (`ZRUST0160`) and
  `rustMigrationCancelRun(_:)` (`ZRUST0161`), whose payload is the rust layer's message. An exhaustive `switch`
  over either type stops compiling until they are handled; see `MIGRATING.md`.
- `performMigrationBroadcast(accountUUID:_:options:)` and `submitNoteSplit(accountUUID:proposal:usk:options:)`
  connect to the submission server (`options.submissionEndpoint`, over the dedicated migration Tor runtime when
  `options.useTor` is set) and read its latest block height on that connection before they take the transaction
  from the wallet: connect, read the height, take, submit. The transaction is then checked against the next
  block, the one after the higher of that height and the wallet's chain tip. It must be built for that block's
  consensus branch and must not have expired by it. Valid committed work may be submitted before activation;
  `setMigrationNetworkUpgradeGateBypass(_:)` never bypasses branch, expiry or height checks. A transaction that
  fails is neither submitted nor recorded in the wallet, and the call throws
  `ZcashError.migrationSubmissionRefused(_:)` with the reason: sync, then crank `migrationAdvanceStep(accountUUID:)`
  again to learn what becomes of the run (for `submitNoteSplit` the run it committed stays). The crank judges the
  run at the wallet's own chain tip and the check at the higher of that and the server's height. A refusal of
  active proved work persists that observed tip, so the crank returns `.reevaluate` until scanning reaches it,
  then resumes interruption or rebuild handling. A failure to persist that state throws the store error instead.
  The wallet is now touched
  only once the connection is up and the height is read, so `ZcashError.migrationTorUnavailable`, which these
  calls threw after the transaction was taken, is thrown before it, and `submitNoteSplit` no longer commits and
  signs a run before it knows the server can be reached. That makes `submitNoteSplit` contact the submission
  server first, connecting and reading its height, even before the NU7 upgrade has activated, when it is then
  refused with `ZcashError.migrationPausedUntilNetworkUpgrade(_:)`; a server that cannot be reached is reported in
  place of that refusal, so ask `migrationAvailability()`, which makes no network request, before calling it.
  When the server's height cannot be read nothing is taken, submitted or recorded, and the call returns
  `MigrationTransferResult.networkError(retryable: true)` without a submit having been attempted. A stale
  instruction now costs a connection and a height read before the executor refuses it with
  `ZcashError.rustMigrationTakeBroadcastTransaction(_:)`. A call that finds the run already ended (cancelled,
  completed, failed or superseded) throws that same error; see Fixed.
- `takeMigrationPreparation(accountUUID:byTxid:)` keeps its signature but now makes one network request of its
  own: it reads the latest block height of the synchronizer's own lightwalletd server and checks the preparation
  against the next block as above before the wallet records it. With Tor enabled the request goes over a Tor
  group named after `txid`, never over the default circuit the sync uses, and shared with no other transaction,
  so it does not tie the preparation's submission to the wallet's sync; it is not necessarily the circuit the app
  submits the bytes over. Without Tor it is a direct request. It throws `ZcashError.migrationSubmissionRefused(_:)`
  for a preparation that cannot be valid there, and the error of the height read
  (`ZcashError.serviceLatestBlockHeightFailed(_:)`, for instance) when the server cannot be asked, in which case
  nothing is taken. An app that submits the bytes it gets to other servers than the synchronizer's should judge
  them against those servers' own heights as well.
- `ZcashError` and `ZcashErrorCode` gain `migrationSubmissionRefused(_:)` (`ZRUST0162`), whose payload is the
  `TransactionSubmissionRefusal` that says why. `performMigrationBroadcast`, `submitNoteSplit` and
  `takeMigrationPreparation` throw it. An exhaustive `switch` over either type stops compiling until it is
  handled; see `MIGRATING.md`.
- Every transaction the SDK submits is checked against the next block first, not only a migration's: the transactions
  of the streams `createProposedTransactions(proposal:spendingKey:)`, `createProposedTransactions(proposal:spendingKey:ovkPolicy:)`
  and `createTransactionFromPCZT(pcztWithProofs:pcztWithSigs:)` return, those of `Broadcaster.submit(transaction:to:)` and
  `Broadcaster.submit(transactions:to:)` (with or without `timing:`), and the background resubmission of a transaction that
  has not been mined. Before it submits a transaction, the SDK reads the latest block height of the server the
  transaction is about to go to, on the very connection it submits over (with Tor, the circuit of that submission), and
  refuses a transaction that cannot be valid in the next block, the one after the higher of that height and the wallet's chain
  tip: one built for another consensus branch than that block's, which a network upgrade does to a transaction created before it,
  or one that has expired by then. The branch is compared for a v5 or later transaction, the only kind that carries one.
  The check costs one extra request per submission, and one per endpoint when a transaction goes to several, each judged at its
  own endpoint's height. A transaction that can be valid is submitted exactly as before, including an immediate migration
  and a valid committed migration transaction before NU7 activates.
  - A refusal is reported as the failure of the call that submitted the transaction, under the local `code` and the stable
    `description` of its `TransactionSubmissionRefusal` (`-9101` for the wrong branch, `-9102` for expiry), and nothing is
    submitted. The streams report `TransactionSubmitResult.submitFailure(txId:code:description:)`, without asking the server
    whether it knows the transaction, and the transactions after it `.notAttempted`. `Broadcaster.submit(transaction:to:)` reports
    `TransactionSubmissionOutcome.rejected(code:message:)` when every endpoint has answered, none accepted the transaction and at
    least one refused or rejected it; an endpoint still pending when `responseTimeout` ends makes the outcome `.timedOut` instead.
    No block can include a refused transaction as it is: sync, then create it again. A wallet that is behind the server would
    build a transaction that is refused again, and the refused one, which the wallet stored when it created it, returns its inputs
    to the spendable balance only at its expiry height.
  - When the server's height cannot be read, nothing is submitted. The height is the first request of a submission, so this is
    reported like any other failure to reach the server: a stream reports `TransactionSubmitResult.grpcFailure(txId:error:)` for the
    transaction, with the ones after it `.notAttempted`, where `error` is the service error of the failed read. An endpoint of
    `Broadcaster.submit` whose height cannot be read counts as unreachable, like one that cannot be connected to. When the
    transaction cannot be judged at all, because it does not parse or the wallet database is missing, which no retry fixes,
    nothing is submitted either and a stream throws `ZcashError.rustCheckTransactionSubmittable(_:)`. Background resubmission
    skips either and tries again in a later pass.
- `ZcashError` and `ZcashErrorCode` gain `rustCheckTransactionSubmittable(_:)` (`ZRUST0163`), whose payload is the rust layer's
  message, and `TransactionEncoderError` gains `notSubmittable(_:)`, whose payload is the `TransactionSubmissionRefusal`. An
  exhaustive `switch` over any of the three types stops compiling until the new case is handled; see `MIGRATING.md`. The
  synchronizers and the broadcaster report a refusal as above, so `notSubmittable(_:)` is not one a consumer meets from them.

## Deprecated

- `ZcashSDK.expiryOffset` is deprecated. It is not the expiry delta of SDK-built transactions (40 blocks
  after the target height before NU7, 120 from NU7); read a transaction's own `expiryHeight`. The SDK no
  longer uses it.
- `ZcashSDK.syncedThresholdBlocks` is deprecated: the server-lag limit is six hours of target time, 288 blocks only at
  75-second blocks. Use `TargetBlockSpacing.seconds(from:to:)`. The SDK no longer uses it.

## Fixed

- Refused stale migration submissions now persist recovery state:
  `Synchronizer.migrationAdvanceStep(accountUUID:)` returns `.reevaluate` until scanning reaches the higher
  observed wallet/server tip, then resumes interruption or rebuild handling. No transaction is submitted or
  recorded in the wallet, and caller signatures are unchanged.
- `performMigrationBroadcast(accountUUID:_:options:)` and `takeMigrationPreparation(accountUUID:byTxid:)` no
  longer serve a transaction of a run that has ended. An instruction a crank issued before
  `cancelMigrationRun(accountUUID:)` (or before the run completed, failed or was superseded) could still be
  discharged after it, which recorded the transaction in the wallet and marked the notes the cancel had just
  released as spent again. They now throw `ZcashError.rustMigrationTakeBroadcastTransaction(_:)` and
  `ZcashError.rustMigrationTakePreparation(_:)` for it. No caller changes are required.
- Transactions created by `createProposedTransactions(proposal:spendingKey:)`,
  `createProposedTransactions(proposal:spendingKey:ovkPolicy:)` or `createPCZTFromProposal(accountUUID:proposal:)`
  at a target height with NU7 active (mainnet from 3,543,405, testnet from 4,465,026) expired after 40
  blocks, about 17 minutes of 25-second blocks; they now expire after 120, the 50 minutes they have
  before NU7. ZIP 318 canonical crossings keep their ZIP 318 expiry, and nothing changes from Blossom
  until NU7.
  From NU7 activation, a payment to a ZIP 316 revision 2 unified address whose expiry height falls
  before the new default expiry (target height + 120) but not before the old one (target height + 40),
  which used to succeed, is still proposed but fails at creation: `createProposedTransactions` throws
  `ZcashError.rustCreateToAddress` (`ZRUST0002`) with `RustErrorKind.unclassified`, and
  `createPCZTFromProposal` throws `ZcashError.rustCreatePCZTFromProposal` (`ZRUST0069`).
- `evaluateBestOf(endpoints:fetchThresholdSeconds:nBlocksToFetch:kServers:network:)` and
  `evaluateServerSwitch(current:candidates:fetchThresholdSeconds:nBlocksToFetch:network:)` rule out servers
  trailing their estimated tip by more than six hours of target time. The fixed 288 blocks were two hours
  at NU7's 25-second blocks, too strict for a check that must stay loose. Nothing changes before NU7 on mainnet
  and testnet.
- A `SlipstreamSynchronizer` stopped and restarted within 120 seconds kept spendable balances unmasked
  (`SynchronizerState.isSpendableMasked`) even where NU7's 25-second blocks let almost five blocks arrive.
  The window is now 1.6 target block intervals of the block after the last known tip: 120 s before NU7, 40 s from NU7.
- `estimateBirthdayHeight(for:)` returns the height of the newest bundled checkpoint whose time is strictly
  before the date. For a date at or after the newest checkpoint's time it returns that checkpoint, and when no
  checkpoint is before the date it returns Sapling activation, the floor. The answer does not depend on how
  fast blocks were mined, so NU7's 25-second blocks do not affect it. It used to return an older checkpoint,
  or Sapling activation, for some dates: those just after a checkpoint's time, those equal to one, and early
  dates near the start of either chain. Restores from such a date scanned more blocks than needed. No caller
  changes are required.
- `checkSingleUseTransparentAddresses(accountUUID:)` checks addresses exposed within the past day of target
  time and spaces rechecks by the target spacing of the block after the tip; after NU7 it looked back eight
  hours and rescheduled three times too far out. In wall-clock terms, an address that has received nothing is
  now rechecked roughly 2–3× as often after NU7 as before it, each recheck being one address over its own
  Tor circuit. Nothing changes before NU7 on mainnet and testnet.
- `estimatedMigrationChainTip()` and `estimatedMigrationSecondsPerBlock()` account for NU7's 25-second blocks.
  The rate is measured over up to 1,000 scanned blocks as the chain's speed relative to their target time, so the
  first blocks after NU7 activation do not swing it, and it is reported in the target spacing of the block after
  the projected tip. Its 5–150 s bounds scale with that spacing (5/3–50 s at 25 s), and when it cannot be measured it
  is that spacing. A projection that reaches NU7 activation counts the later blocks at their own spacing, at the
  measured speed. To convert wake-up heights across activation, pass the rate to
  `TargetBlockSpacing.estimatedSeconds(from:to:secondsPerBlock:)` with `estimatedMigrationChainTip()` as `from`.
  Nothing changes for a window and tip within the 75-second era, except that a tip right before NU7 activation
  has its rate reported at NU7's spacing, since its next block is an NU7 block. A window spanning Blossom, seen
  only early in a restore from a pre-Blossom birthday, now also measures speed against target time, and a latest
  scanned block below Blossom gets the 150-second era's bounds and fallback.
- `MigrationSchedule.estimatedDurationHours` counts blocks at their target spacing (25 s from NU7); after NU7
  it read up to three times too long. Nothing changes before NU7 on mainnet and testnet.
- `migrationProgress(accountUUID:)` reports an unconfirmed immediate migration with no known expiry as pending
  for 120 blocks after it was recorded once NU7 is active, not 40, which ended the report while it could still
  mine. Nothing changes before NU7.
- Server validation keeps checking for Ironwood tree state after NU7 activation (mainnet from 3,543,405,
  testnet from 4,465,026). It stopped when the server's tip reached NU7, so a lightwalletd that serves no
  Ironwood data passed validation there, and syncing against it detected nothing in the Ironwood pool. It now throws
  `ZcashError.compactBlockProcessorServerMissingIronwoodSupport` (`ZCBPEO0024`) as it did from NU6.3 activation
  until NU7. No caller changes are required.
- `estimateTimestamp(for:)` on `Synchronizer`, `SDKSynchronizer` and `SlipstreamSynchronizer` now
  returns `nil` instead of never returning when the checkpoint files in the SDK's resource bundle
  are missing or damaged. The result was already optional, so no caller changes are required.
- A server that reports a block height above `Int32.max` no longer crashes the app. That covers the
  tip in `getInfo`, the latest block, a compact block, a UTXO, a tree state and the height of a
  transaction; only a broken or malicious server sends one. The call that received such a height
  fails with its usual error (`serviceLatestBlockHeightFailed`, `serviceBlockRangeFailed`,
  `serviceBlockStreamFailed` or `serviceFetchUTXOsFailed`), and `SDKSynchronizer`'s sync fails with
  it (a UTXO's inside `unspentTransactionFetcherStream`). When the tip in `getInfo` is the problem,
  `SDKSynchronizer`'s sync fails with the new
  `ZcashError.compactBlockProcessorServerBlockHeightOutOfRange` on mainnet and testnet, and
  `switchTo(endpoint:)` reports the error as `synchronizerServerSwitch`; a regtest or other custom
  network does not check that tip during sync, and `SlipstreamSynchronizer` never reports it.
  `evaluateBestOf(...)` and `evaluateServerSwitch(...)` skip such a server on every network. A
  wallet or gift card wallet that is created while the server sends such a tree state keeps the
  bundled checkpoint. A restore while the server reports such a tip recovers until the same height
  as when the server cannot be reached, with `SDKSynchronizer` and `SlipstreamSynchronizer` alike,
  and `importAccount` does what it does then too: `SDKSynchronizer`'s throws
  `synchronizerNotPrepared`, and `SlipstreamSynchronizer`'s imports the account with the recovery
  height it gets when the server cannot be reached. With Tor enabled,
  `getTreeState(height:)` on `Synchronizer`, `SDKSynchronizer` and `SlipstreamSynchronizer` throws
  `ZcashError.rustTorLwdGetTreeState` for a height above `Int32.max` without contacting the server,
  where it used to crash above `UInt32.max`. A transaction that a server reports at such a height
  (from the mempool, by its id or for a transparent address) is treated as unmined, like one in the
  mempool or mined on a fork: it is stored without a mined height, and a mempool transaction at such
  a height produces no `foundTransactions` event. Apart from handling the new `ZcashError` case
  listed under Changed, no caller changes are required.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3527500.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3530000.json
````

Testnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4530000.json
...
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/testnet/4540000.json
````

# 6.0.0 - 2026-10-15

Changes are relative to `5.2.2`.

## Added

- `PaymentURIParser` and the typed `PaymentURIRequest` results provide Rust-backed parsing and
  validation for Bitcoin, Ethereum (EIP-681, native and ERC-20), Litecoin, and Solana payment
  request URIs, including Solana Pay interactive transaction-request links.
- `PaymentURIParserError` distinguishes a bad URI (`invalidURI`, `rejected(_:)`) from an
  SDK/Rust-core mismatch (`unsupportedEnvelope(version:)`, `invalidEnvelope`) and from a parser
  crash (`parserFailure(_:)`, carrying a redacted `RedactedRustError`). `PaymentURIRejection`
  reports which check the Rust parser failed, without carrying any fragment of the caller's input
  across the FFI.
- The payment-URI result types expose public initialisers, so consumers can build canned values
  for tests and dependency doubles.
- `PaymentURIParser` rejects Ethereum native recipients, ERC-20 recipients, and token contracts
  whose hexadecimal address is not exactly 40 digits. The pinned EIP-681 parser previously
  accepted over-length addresses as validated requests.
- `PaymentURIParser` accepts all-uppercase Bitcoin and Litecoin bech32 addresses used by QR
  encoders without changing Litecoin's case-sensitive BIP-21 query-key semantics.
- `PaymentURIParser` rejects overflowing explicit ERC-20 chain IDs and conflicting native
  Ethereum `value`, `gas`/`gasLimit`, or `gasPrice` parameters instead of reporting those fields
  as omitted.
- `PaymentURIParser` rejects SPL-token amounts that cannot fit the `u64` used by any SPL transfer,
  while leaving mint-specific decimal validation to the consumer that resolves the mint.
- `PaymentURIParserError.parserFailure(_:)` never exposes a raw Rust panic string. Its
  `RedactedRustError` payload is safe to include in support reports; raw detail remains only in
  device-local Rust diagnostics.
- `PaymentURIParser` reports missing, retyped, or unknown fields in the Rust result envelope as
  `invalidEnvelope` rather than `invalidURI`. Callers can distinguish an SDK/core mismatch from a
  bad scanned URI without asking the user to rescan.
- `DerivationTool.describeUnifiedFullViewingKey(_:)` reports which items a `UnifiedFullViewingKey`
  carries, as a `UnifiedFullViewingKeyComponents` with `hasP2pkh`, `hasP2sh`, `hasSapling`,
  `hasOrchard`, `hasUnknownItems` and `hasTransparent` (a P2PKH or a P2SH item). A wallet can use it
  to require an item, such as Orchard, before it imports a key. It returns `nil` when the key is not
  a unified full viewing key for the tool's network, for instance a key created for the other
  network, and throws `ZcashError.rustDescribeUnifiedFullViewingKey` (`ZRUST0172`) when the check
  itself fails. It reads no database, makes no network request, and puts no part of the key in an
  error.
- `Synchronizer.findAccountSharingKeyComponents(_:)` tells a wallet what importing a
  `UnifiedFullViewingKey` would do, before it imports the key. It returns `nil` when the import would
  add an account, and otherwise an `AccountKeyOverlap`: the `account` that already shares an Orchard,
  Sapling or transparent P2PKH viewing key component with the key, and the `kind` of the overlap. An
  `alreadyImported` or `conflicting` import fails, while a `wouldUpgrade` import adds no account and
  replaces that account's viewing key with the key; `importWouldFail` says which. It throws
  `ZcashError.accountKeyOverlapMultipleAccounts` (`ZRUST0171`) when several accounts share a
  component, which makes the import fail too, and `ZcashError.rustFindAccountKeyOverlap`
  (`ZRUST0170`) when the lookup itself fails. The answer is a snapshot, because the lookup and an
  import run in separate transactions. It reads the wallet database without changing it, does not
  stop synchronization, and puts no part of the key in an error. A protocol-extension default keeps
  other `Synchronizer` conformers compiling; it throws, so a conformer that offers the lookup must
  implement it.
- `Account.viewOnlyKeySource` (`"view_only"`) is the `keySource` to pass to
  `Synchronizer.importAccount(ufvk:seedFingerprint:zip32AccountIndex:purpose:name:keySource:birthday:)`
  when a wallet imports a unified full viewing key as a view-only account (`AccountPurpose.viewOnly`).
  It is a tag for the wallet to read back from `Account.keySource`; the SDK does not act on it.
- `Synchronizer.renameAccount(_:name:)` stores a new name for an account in the wallet database,
  replacing any name it had. The account's keys and all other state are unchanged, and
  `listAccounts()` returns the new name afterwards. It throws the new `ZcashError.rustSetAccountName`
  (`ZRUST0173`) when the name cannot be stored, for example when no account has the given UUID, or
  the name is empty or contains a null character. It does not stop synchronization. A
  protocol-extension default keeps other `Synchronizer` conformers compiling; it throws, so a
  conformer that offers renaming must implement it.
- `SlipstreamStopReport`, what a stop of the Slipstream engine found: whether every sync pass the
  engine had aborted finished unwinding within its ten-second budget (`settled`), whether no engine
  wallet write was still running within its own (`drained`), how long each wait took (`settleWait`,
  `drainWait`, as `Duration`), and `isQuiescent`, which is true only when both waits finished.
  `refusalReason` says which wait ran out and after how long, for instance `a sync pass was still
  running after 10.0 s`, and is `nil` for a quiescent report. Its public initializer lets a
  consumer build one for a test double.
- `SlipstreamEngine.stopForWalletChange()`, the stop to make right before changing the wallet. It
  asks the running sync pass to end its scan at the next block, then stops exactly as `stop()` does
  and returns the same `SlipstreamStopReport`; `stop()` lets a scan call in progress finish its
  chunk first. The next pass scans the interrupted blocks again.

## Changed

- The Swift package is renamed from `ZcashLightClientKit` to `zodl-swift-wallet-sdk`, and
  its single library product and module from `ZcashLightClientKit` to `ZODLSwiftWalletSDK`.
  Every `import ZcashLightClientKit` — including the `@testable` and `@_spi(Testing)` forms —
  and every module-qualified name such as `ZcashLightClientKit.BlockHeight` stops compiling
  until it says `ZODLSwiftWalletSDK`. In `Package.swift`, `.product(name: "ZcashLightClientKit", …)`
  becomes `.product(name: "ZODLSwiftWalletSDK", …)`. The repository is now
  `https://github.com/zodl-inc/zodl-swift-wallet-sdk`: update `.package(url:)` to it and, because
  SwiftPM derives the `package:` argument from the URL's last path component, set
  `package: "zodl-swift-wallet-sdk"` in the same edit (GitHub redirects the old URL, and a
  manifest that keeps it keeps `package: "zcash-swift-wallet-sdk"`). A dependency declared with
  the explicit `.package(name: "ZcashLightClientKit", url: …)` form must drop that `name:` or
  set it to `"zodl-swift-wallet-sdk"`. There is no compatibility product under the old name.
  Two runtime strings follow the module: a `ZcashError` bridged to `NSError` now reports the
  domain `ZODLSwiftWalletSDK.ZcashError` instead of `ZcashLightClientKit.ZcashError`, and the
  SPM resource bundle is `zodl-swift-wallet-sdk_ZODLSwiftWalletSDK.bundle` instead of
  `ZcashLightClientKit_ZcashLightClientKit.bundle`; code that matched either literal must be
  updated. See MIGRATING.md.
- The package's minimum platforms are now iOS 16 and macOS 14, up from iOS 13 and macOS 12, and the
  `libzcashlc` XCFramework is built for the same minimums. An app or package whose deployment target is
  lower no longer builds against the SDK: raise it to at least iOS 16 / macOS 14; see `MIGRATING.md`.
- `RustErrorKind` has a new case, `anchorNotFound`: creating transactions from a proposal failed
  because the wallet has not scanned to a height it can anchor them on. Such failures were reported
  as `proposalInvalid`, and a wallet could only tell them apart by the upstream error text, which
  redaction now removes; the new case lets it say "scan further and retry". An exhaustive `switch`
  over `RustErrorKind` stops compiling until the new case is handled.
- `migrationProgress(accountUUID:)` and `recordImmediateMigration(accountUUID:txid:)` use a record
  that `prepare()` now creates, so on a wallet upgraded from an earlier SDK version they throw until
  the synchronizer has been prepared with this version.
- `ZcashError` and `ZcashErrorCode` gain `rustDescribeUnifiedFullViewingKey` (`ZRUST0172`), which
  only `DerivationTool.describeUnifiedFullViewingKey(_:)` throws, `rustFindAccountKeyOverlap`
  (`ZRUST0170`) and `accountKeyOverlapMultipleAccounts` (`ZRUST0171`), which only
  `Synchronizer.findAccountSharingKeyComponents(_:)` throws, and `rustSetAccountName` (`ZRUST0173`),
  which only `Synchronizer.renameAccount(_:name:)` throws. An exhaustive `switch` over either stops
  compiling until they are handled; see `MIGRATING.md`.
- `Synchronizer.listAccounts()`, and every other API that returns an `Account`, now sets `ufvk` and
  `uivk` for an account imported without derivation data, such as a hardware-wallet or view-only
  account; they were `nil`. Code that recognises such an account by `ufvk == nil` no longer finds
  it: test `hdAccountIndex == nil` instead, which stays `nil` for it, as `seedFingerprint` does.
  Whatever a wallet derives from `account.ufvk` changes for these accounts. Given `account.ufvk`,
  `AccountMetadataKey.derivePrivateUseMetadataKey(ufvk:privateUseSubject:)` now derives different
  keys for them, so metadata written under the keys that `ufvk: nil` gave becomes unreachable; to
  keep it, go on passing `ufvk: nil` for an imported account that already has metadata. Such an
  `Account` no longer equals, or hashes like, the value an earlier version returned, so match
  accounts by `id`. Its `Codable` encoding now includes both keys, so an `Account` a wallet stores
  or sends carries the account's viewing key. See `MIGRATING.md`.
- `SlipstreamEngine.stop()` returns a `SlipstreamStopReport` instead of a `Bool`. The old `Bool` is
  the report's `isQuiescent`: code that tested the result stops compiling until it reads that
  property. A call that discards the result needs no change. See `MIGRATING.md`.
- `ZcashError.slipstreamEngineNotQuiescent` (`ZRUST0155`) now carries the `SlipstreamStopReport` of
  the stop that refused the operation, and its `errorDescription`, so its `localizedDescription`,
  ends with the report's `refusalReason` in parentheses, for instance `ZRUST0155: … the mutation
  was refused. (a sync pass was still running after 10.0 s)`. `ZcashError.detail` returns the same
  text. It is built from the report's two verdicts and two waits alone and names no account, key or
  address. Code that constructs the case, or compares an error with `==` against it, stops
  compiling until it passes a report or compares `code`; `case .slipstreamEngineNotQuiescent:` and
  `catch ZcashError.slipstreamEngineNotQuiescent` keep compiling. See `MIGRATING.md`.

## Removed

- `ZcashEip681Backend` and the `zcashlc_eip681_*` FFI are gone. `PaymentURIParser` now handles
  every `ethereum:` URI, so the two parse paths no longer disagree about a request's
  `schemaPrefix`. This matches the Android SDK, which retired its EIP-681 path in the same way.
  One behaviour is lost with it: non-`ethereum:` EIP-681 scheme prefixes such as `celo:` are no
  longer accepted, and a URI's own scheme text is normalised to `"ethereum"`.

## Fixed

- Transaction submission through `Broadcaster` now treats a server rejection as accepted when that
  same server confirms it already knows the transaction. No caller changes are required.
- The migration APIs no longer create a wallet database, or any table in one, when called for a
  wallet whose database does not exist or was never initialized; they throw instead. Such a call
  used to leave behind a database file holding a single table, which a wallet could mistake for
  an existing one.
- The `libzcashlc` XCFramework's C objects claimed the Xcode SDK version they were built with as their
  minimum OS, above the package's platforms, so linking it could warn that objects were "built for
  newer version". They now claim iOS 16 / macOS 14. No caller changes are required.
- Errors from importing or decoding a unified viewing key no longer contain the key. The `rustError`
  of `ZcashError.rustImportAccountUfvk`, `rustDeriveAddressFromUfvk` and `rustSlipstreamStart` used
  to repeat the value that failed to decode, followed by the decoder's description of it; it is now
  a fixed sentence.
- `SlipstreamSynchronizer.importAccount`, `deleteAccount`, `rewind(_:)`, `wipe()`,
  `switchTo(endpoint:)` and `restartSync(at:)`, and the synchronizer's own stall recovery, now stop
  the engine with `stopForWalletChange()`, which ends the scan at its next block. Importing several
  accounts in quick succession no longer fails with `ZcashError.slipstreamEngineNotQuiescent`
  (`ZRUST0155`) because a scan finishing its whole chunk outlasted the ten-second stop budget. The
  next pass scans the interrupted blocks again. `stop()` and `stopAndWait()` still let a scan call
  finish its chunk.
- With the Slipstream engine, a sync pass that was stopped, a chain reorg, or an account import
  could leave the wallet's note commitment tree with leaves at the wrong positions, or keep part of
  it out of the tree, so a later spend could fail to find its anchor or witness. The engine now
  resumes, checks and rewinds the tree data it buffers by position, and rescans what it cannot
  check. A wallet an earlier version already left in that state is not repaired by this change.
  Nothing changes at the call site.

## Checkpoints

Mainnet

````
Sources/ZODLSwiftWalletSDK/Resources/checkpoints/mainnet/3525000.json
````

# 5.2.2 - 2026-10-20

## Fixed

- TLS connections that the SDK's Rust core opens, such as those to lightwalletd servers and HTTP
  endpoints over Tor, no longer trust the "emSign ECC Root CA - G3" root, and reject certificate
  chains through a small set of intermediate keys that are now distrusted over specific security
  concerns (`webpki-roots` 1.0.10, `rustls-webpki` 0.103.16). A server whose certificate chains to
  either now fails the TLS handshake. No caller changes are required.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3517500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3522500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4510000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4520000.json
````

# 5.2.1 - 2026-10-14

## Changed

- The Rust core enables `pasta_curves`' `asm` feature, so the Pallas and Vesta field arithmetic
  behind Orchard sends, sync and coinholder voting runs on assembly on arm64: iOS devices, the
  arm64 iOS simulator and Apple silicon Macs. The x86_64 iOS simulator and Intel Macs keep the
  portable arithmetic, because `pasta_curves` has no assembly backend for Apple's x86-64 targets.
  Every result is the same as before; only the speed changes. No call site needs editing.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3512500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3515000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4490000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4500000.json
````

# 5.2.0 - 2026-10-09

## Added

### Ledger hardware wallets over Bluetooth

- Pairing accounts on, and signing PCZTs with, a Ledger device running the Zcash app (3.6.0 or newer;
  3.9.0 or newer for a transaction with Ironwood outputs) over Bluetooth LE. `docs/LEDGER.md` walks
  through the whole flow.
- `LedgerBluetoothScanner(logger:)` finds Ledger devices. `devices()` is an `AsyncThrowingStream` of
  `[LedgerBluetoothDevice]` that yields every device found so far each time the list changes,
  devices the system is already connected to included. A `LedgerBluetoothDevice` carries the
  device's `id`, advertised `name`, `model` (a `LedgerDeviceModel`, with its `productName`) and
  `rssi`. The stream ends with `ZcashError.ledgerBluetoothUnsupported`,
  `ledgerBluetoothUnauthorized` or `ledgerBluetoothPoweredOff` when Bluetooth is unavailable, or
  with `ledgerBluetoothDisconnected` when Bluetooth resets while it is the active scan. One scan
  runs at a time: a new one ends the previous stream, and scanning stops when the iteration ends.
  The app must declare `NSBluetoothAlwaysUsageDescription`, and a sandboxed macOS app the
  `com.apple.security.device.bluetooth` entitlement.
- `LedgerBluetoothScanner.connect(to:timeout:)` opens a `LedgerBluetoothTransport` (`device`,
  `exchange(_:timeout:)`, `close()`). The first connection to a device brings up Bluetooth pairing,
  and `timeout` (60 seconds by default) covers it: the user confirms the pairing code on the device
  within it. A device that was reset, or unpaired on the phone, fails with
  `ZcashError.ledgerBluetoothPairingRefused`, and the user removes it from the system Bluetooth
  settings and pairs again; one that is merely slow to answer times out with `ledgerTimeout`. A
  `connect(to:timeout:)` cancelled while it still waits for Bluetooth to come up throws
  `CancellationError` at once and never goes on to connect, or to displace a connection another
  caller has made since. Connecting again to a device that already has a live connection replaces
  it: the displaced connection fails with the non-restartable `ZcashError.ledgerTransportReplaced`
  instead, since the restartable `ledgerTransportClosed` would invite it to reconnect and displace
  the new connection in turn. A Bluetooth reset fails every open connection, and a connect still in
  progress, with the restartable `ledgerBluetoothDisconnected`.
- A `LedgerBluetoothTransport` closes itself once an exchange fails after its first frame went out
  (a timeout, a disconnect, a reply that does not reassemble, or a cancelled task), whoever the
  caller is; every later call then throws the error that closed it, or
  `ZcashError.ledgerTransportClosed` after a cancellation or `close()`. Open a new connection then.
- `LedgerAPDUTransport`, the protocol the pairing and signing code depends on
  (`exchange(_:timeout:)`, `close()`), for custom transports and test doubles. A conformer is a
  class or an actor: the SDK identifies a transport by instance to hold it for a whole ceremony.
- `LedgerExchangeNotStarted`, the error a transport's `exchange(_:timeout:)` throws to report that
  this exchange never sent anything, such as a caller cancelled while queued behind another exchange
  on the same transport; the SDK's own commands normalize it to `CancellationError`.
- Every pairing, signing ceremony and app query or switch holds its transport for all of its
  commands: two of them over one transport run one after the other, whichever `LedgerDevice`,
  `Synchronizer.signPCZTWithLedger` or `LedgerZcashApp` call started them, so neither can put a
  command between two of the other's and corrupt the device's ceremony. A call cancelled while it
  waits for its turn throws `CancellationError`, sends nothing and closes nothing. A pairing that
  reconnects partway through holds the replacement transport the same way for the rest of the call,
  so a second device or ceremony on it waits too.
- `LedgerDevice`'s commands and signing close the transport on any exchange that fails, except one
  that throws `LedgerExchangeNotStarted`: the device never received that command, so the connection
  of whoever is using it is not closed out from under them. A `LedgerDevice` call or a signing
  ceremony that is cancelled once it holds the device closes the transport, whatever step it was
  at; a call cancelled while it waits for its turn, before it reaches the device, closes nothing.
  `LedgerZcashApp.ensureZcashAppOpen` closes the caller's transport only when its link fails, and
  closes a transport its `reconnect` opened whenever the call fails; `LedgerZcashApp.currentApp`
  never closes the transport it is given.
- `LedgerDevice(transport:networkType:)`: `appVersion()` (a `LedgerAppVersion`: `major`, `minor`,
  `patch`, and `supportsPczt`, whether that version can sign for this SDK), `deviceIdentity()` (a
  `LedgerDeviceIdentity`), `pairAccount(zip32AccountIndex:readTimeout:reconnect:)` (a
  `LedgerAccountPairing` carrying the account's `UnifiedFullViewingKey`, the `LedgerAccountBinding`
  to store with the imported account, and the app version) and
  `displayUnifiedAddress(ufvk:zip32AccountIndex:transparentAddressIndex:)`.
  `pairAccount` asks the user to approve the export on the device, refuses an app that cannot sign,
  and reads the device's identity once, before the export (the Zcash app leaves a status screen up
  after the export and drops the next command, so a second probe never gets its reply). For ZIP 32
  account 0, `pairAccount` derives the identity from the transparent item of the exported key and
  refuses the pairing with `ZcashError.ledgerDeviceMismatch` when it is not the identity the device
  gave, or with `ledgerMalformedReply` when the key has no transparent item. The key of any other
  account does not derive the identity, so `pairAccount` does not check it for those accounts;
  `displayUnifiedAddress` checks their keys. Every account's exported key, account 0 included, is
  also refused with `ledgerMalformedReply` when it has no Orchard item, since the signing session
  needs one. The app-version and identity reads before the export take `readTimeout`
  (`LedgerDevice.defaultReadTimeout`, the engine's normal timeout, by default;
  `LedgerDevice.defaultPairingReadTimeout`, 10 seconds, detects a stalled device early). When one of
  those reads fails on the connection and `reconnect` is given, the failed transport (already
  closed) is replaced with one from `reconnect` and both reads are asked again from the start; a
  second such failure, or a refusal, is not retried, and nothing is retried once the export command
  has been sent. `LedgerDevice.transport` names the transport the device currently talks over; the
  caller owns every transport, the reconnected ones included, and closes each one it opened.
- `LedgerDevice.expectedUnifiedAddress(ufvk:networkType:)` derives, with no device, the unified
  address a Ledger device displays for an account: the account's Orchard receiver at diversifier
  index 0, external scope, alone. The account's default unified address also carries a transparent
  receiver and never matches the device screen. `displayUnifiedAddress` shows the device's address,
  throws `ZcashError.ledgerDeviceMismatch` when the device replies with an address that `ufvk` does
  not derive, and otherwise returns the address derived from `ufvk`, never the device's reply. Show
  `expectedUnifiedAddress` to the user while the device waits for confirmation, for the user to
  compare with the device screen.
- `LedgerDeviceIdentity` is validated on construction (`init(encoding:)`, and when decoded), and
  `LedgerAccountBinding` (`init(deviceIdentity:zip32AccountIndex:)`) is `Codable`. The identity
  names the device's seed on one network; it is linkable to the device's first transparent address
  once that address has spent on chain, so a wallet stores it and never logs it. Its `description`
  prints a placeholder.
- `Synchronizer.signPCZTWithLedger(pczt:accountUUID:binding:transport:progress:)` signs the PCZT
  `createPCZTFromProposal` returned, reporting `LedgerSigningProgress` (`.identifyingDevice`,
  `.streaming(sent:total:)`, `.awaitingReviewOnDevice`, `.signing`, `.complete`); pass its result,
  with the result of `addProofsToPCZT` on the same PCZT, to `createTransactionFromPCZT`. Before
  anything is sent it checks that the device runs a Zcash app that can sign and is the device in the
  binding, and that the transaction breaks none of the device's rules; the user then reviews the
  transaction on the device, with no timeout. The method has a default implementation that reports
  the capability as unavailable, so custom `Synchronizer` conformers and test doubles keep compiling
  unchanged; `SDKSynchronizer` and `SlipstreamSynchronizer` implement it.
- `Account.ledgerKeySource` (`"ledger"`, compared case-insensitively), the `keySource` to import a
  Ledger account with. `proposeTransfer`, `proposefulfillingPaymentURI` and `proposeShielding` read
  it to keep a Ledger-tagged account's proposals to at most one change output, matching the Ledger
  Zcash app's one-change-output limit; migration run sizing is unaffected and stays the default.
- `LedgerZcashApp`, which drives the device's dashboard commands. `currentApp(transport:)` returns
  the `LedgerRunningApp` (`name`, `version`, `isDashboard`, `isZcash`) the device is running.
  `ensureZcashAppOpen(transport:reconnect:)` opens the Zcash app when the device is elsewhere — on
  its dashboard, as it is after a first Bluetooth pairing, or in another app, which it closes first
  — once the user confirms on the device, and returns the transport to keep using: the Bluetooth
  link may drop while the device switches apps, and a dropped link is replaced through `reconnect`.
  It throws `ZcashError.ledgerAppNotInstalled` when the device has no Zcash app to open, and
  `ledgerAppOpenRejected` when the user declines opening it on the device. A device that does not
  reach the Zcash app in time, that reports its dashboard or another running app, or that reports
  any other unrecognized command, fails with `ledgerWrongApp`.
- `LedgerZcashApp.ensureZcashAppOpen` waits up to 10 seconds for the Zcash app after the user's
  confirmation, each poll waiting up to 3 seconds for its answer; a poll that loses the link or gets
  no answer is always followed by a reconnect before those 10 seconds can end the wait, and the time
  a reconnect that succeeds takes does not count towards them. Each reconnect during that wait has
  10 seconds of its own, enforced for a `reconnect` that honors cancellation; one that ignores it is
  waited for, and any transport it then produces is closed, unless another ceremony is already
  running on it, rather than used. A failed one restarts the 10-second wait, since the device may
  still be rebooting into the app, and is tried again after 500 milliseconds, then after twice the
  previous wait, at most 2 seconds. It keeps trying for 10 seconds from the first of the reconnects
  that failed in a row, and the first one that fails once they have passed propagates its own
  failure instead of the generic timeout; a reconnect that succeeds ends the row, so a later failure
  starts again from 500 milliseconds. The first app query waits up to 10 seconds; if it stalls or
  the link fails, it is asked once more on a fresh connection, which `reconnect` has 10 seconds to
  open, before anything else is sent, and the open command is never sent twice.
- `ZcashError.ledgerIsRestartable` says whether a fresh attempt at the same Ledger operation could
  succeed, and is `nil` for an error that did not come from the Ledger integration. It is `true`
  after the user declined on the device (`ledgerUserRejected`, `ledgerAppOpenRejected`); after
  `ledgerWrongApp` and `ledgerDerivationBudgetExhausted`, since opening or reopening the Zcash app
  on the device lets a fresh attempt succeed; after a `ledgerDeviceRefused` whose condition can
  clear, such as a locked device; and after a Bluetooth or transport failure, where a new
  connection may succeed (`ledgerBluetoothPoweredOff`, `ledgerDeviceNotFound`,
  `ledgerBluetoothConnectionFailed`, `ledgerBluetoothDisconnected`, `ledgerTimeout`,
  `ledgerTransportClosed`, `ledgerTransportFailed`). It is `false` for every other Ledger case. It
  never means "resend the last command": a fresh attempt starts over.
- `LedgerAccountBinding`, `LedgerAccountPairing`, `UnifiedFullViewingKey`, `UnifiedAddress`,
  `Zip32AccountIndex` and `NetworkType` are `Sendable`, so everything `LedgerDevice`'s methods take
  and return crosses its actor boundary under Swift 6 strict concurrency without `@preconcurrency`.

## Changed

- `ZcashError` and `ZcashErrorCode` gain twenty-four Ledger cases, `ZLEDG0001` to `ZLEDG0024`, one
  per Ledger failure the wallet handles differently (user rejection, wrong app, app too old, device
  mismatch, derivation budget spent, device refusal with its status word, transaction not
  signable, and the Bluetooth and transport failures). Only the Ledger API throws them, and no
  error reason carries command or reply bytes, a PCZT, a viewing key, an address, a device identity
  or a signature. An exhaustive `switch` over either stops compiling until they are handled; see
  `MIGRATING.md`.
- The Rust logging the SDK installs at load caps the network stack under the sync engine (`h2`,
  `hyper`, `hyper_util`, `rustls`, `tonic`, `tower`) at `warn`, never above the level the host asks
  for. A host at `off`, `error` or `warn` sees no change; a host at `info` or more verbose no longer
  sees those six crates' `info`, `debug` and `trace` lines. The SDK's own targets, and
  `zcash_client_backend` (already capped the same way), are unchanged. No call site needs editing.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3510000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4480000.json
````

# 5.1.0 - 2026-10-07

## Added

- `GiftCard` reads a gift card link with `GiftCard(link:)`: any `https` URL whose fragment carries
  a `v=1` card (`#v=1&key=…&height=…`, as `https://gift.zodl.com/` issues) or the legacy JSON
  payment-link encoding at `/payment-links/open#vN=`; `GiftCard.Origin` names the encoding read
  (`.zodl`, `.legacyV1`, `.legacyV2`, `.legacyV3`). It exposes the card's `origin`, `network`,
  `birthdayHeight`, the unverified `statedAmount` and `message` the link carries, and the card
  wallet's Orchard-only `fundingAddress`. Parsing is offline. `message` is sanitized: line breaks
  and other control whitespace become a space, and control and invisible formatting characters
  (bidi overrides and isolates, zero-width spaces and the like) are removed; a message that is
  blank afterwards is `nil`. A link whose birthday is below the network's NU5 activation height is
  refused, since cards hold Orchard funds only. An unreadable link throws one error per reason:
  `giftCardLinkNotAGiftCard` (`ZGIFT0006`), `giftCardLinkUnsupportedVersion` (`ZGIFT0007`),
  `giftCardLinkUnsupportedNetwork` (`ZGIFT0008`), `giftCardLinkInvalidBirthday` (`ZGIFT0009`) or
  `giftCardLinkInvalid` (`ZGIFT0010`); none carries any part of the link. The card's seed is not
  exposed, takes no part in `==`, and is wiped from memory when the card is released;
  `description`, `debugDescription` and reflection of a `GiftCard` are redacted.
- `GiftCardRedeemer` sweeps a card into the user's wallet through a temporary card wallet that runs
  beside the app's synchronizer; `docs/GIFT_CARDS.md` describes the flow.
  `init(card:network:endpoint:isTorEnabled:storageDirectory:loggingPolicy:)` touches neither the
  disk nor the network; `check()`, `redeem(to:memo:)` or `redeem(to:memo:recordIn:)`, and
  `cleanup()` follow, each described below. `card` is the card being redeemed, and `alias` is the
  card wallet's synchronizer alias, which identifies the card but not its key and is safe to log.
  The card wallet is a `SlipstreamSynchronizer` with its own alias and its own directory under
  `storageDirectory` (`GiftCardRedeemer.defaultStorageDirectory` by default). It never touches the
  main wallet's data, but the two share CPU and I/O, so checking a card can slow the main wallet's
  sync. Only one redeemer per card may be alive in the process, including while an earlier one's
  cleanup is still running: creating another throws `giftCardRedeemerAlreadyActive` (`ZGIFT0002`),
  and a card for another network throws `giftCardNetworkMismatch` (`ZGIFT0001`). Calls on one
  redeemer run one at a time in the order they are made, and a call cancelled while it waits
  throws `CancellationError` without running. `isTorEnabled` sends the card wallet's identifying
  requests (birthday and restore metadata, sync metadata and claim submission) over Tor, with no
  direct fallback; Slipstream's bulk block requests remain direct. Pass the main wallet's setting:
  with `false`, identifying requests expose the device's IP address together with the card and its
  claim. `loggingPolicy` defaults to `.noLogging`, which keeps the transaction linking the card to
  the user's address out of shared logs.
- `GiftCardRedeemer.check()` creates and syncs the card wallet on first use and returns a
  `GiftCardStatus`: `.ready`, `.pending` while the card's funds wait for their 10 confirmations,
  `.dust` when the fee would take all of its spendable funds, or `.empty`, with `total`,
  `spendable` and `pending` amounts. A `.ready` status also carries `fee`, the ZIP 317 fee a
  redemption pays for the card's actual notes, and `redeemable`, what it sends to the recipient
  after that fee, both from the same send-max preview proposal for an Orchard-capable recipient, so
  show `redeemable` rather than `spendable` minus a guessed fee. The preview reflects current notes
  and chain height; later note or chain changes can change the actual redemption's amount and fee.
  `fee` is `nil` and `redeemable` is `.zero` in every other state. The card wallet starts from the
  server's tree state for the block before the card's birthday, or from the bundled checkpoint
  below it when the server does not provide that state, so the first check downloads and scans the
  blocks since the card was funded. `check()` never reuses a wallet an earlier redeemer left
  behind, and the card wallet keeps syncing after a check, so a later check reports the latest
  balance without a new sync.
  A balance counts only when the chain tip is known, scanning has covered it and the card account
  exists: a funded balance returns at once, and an empty one must hold for 15 seconds direct or
  30 seconds with Tor, restarting whenever readiness or the tip changes. A disconnected wallet may
  recover for 60 seconds direct or 120 seconds with Tor before `giftCardCheckDisconnected`
  (`ZGIFT0015`); a sync stall the wallet cannot recover from throws `giftCardCheckSyncStalled`
  (`ZGIFT0016`), and the next check starts a fresh pass. Each caller waits at most 600 seconds
  from the call, including queued time and wallet preparation, before `giftCardCheckTimedOut`
  (`ZGIFT0014`); cancellation returns `CancellationError` without waiting for preparation to
  finish. None of these outcomes means the card is empty or that cleanup has happened: the balance
  is unknown, the wallet's unfinished work stays owned until it drains, and a later check reuses a
  wallet whose preparation finished in the meantime. Sync errors are rethrown, and a cleaned-up
  redeemer throws `giftCardRedeemerCleanedUp` (`ZGIFT0005`).
- `GiftCardRedeemer.redeem(to:memo:)` sends the card's whole spendable balance, minus the ZIP 317
  fee and with an optional memo, to a `UnifiedAddress` that has an Orchard receiver (other
  receivers may be present), and returns the `TransactionSubmitResult`s. Value still waiting for
  confirmations stays on the card. An address without an Orchard receiver throws
  `giftCardRecipientRequiresOrchard` (`ZGIFT0013`) and one on another network
  `giftCardNetworkMismatch`; a call before `check()` has prepared the wallet throws
  `giftCardRedeemerNotReady` (`ZGIFT0003`), a card with nothing to sweep, `.dust` included,
  `giftCardNothingToRedeem` (`ZGIFT0004`), and a claim that completes without any submission
  result `giftCardRedemptionIncomplete` (`ZGIFT0012`). The claim discards the outgoing viewing
  key, so the card's key, which the card's issuer can rederive, reveals neither the recipient nor
  the amount. Sapling parameters are needed only when the actual proposal has Sapling inputs or
  outputs; an Orchard recipient alone does not rule that out. A redemption can be cancelled until
  native transaction creation begins; from then on it finishes creation, submission and recording
  even if the caller cancels, and `cleanup()` waits for it. Creation already underway cannot be
  rolled back, so check the card again before retrying after a cancellation that raced it. After a
  submission fails, the card wallet treats the notes as spent until the transaction expires: clean
  up and create a new redeemer to retry.
- `GiftCardRedeemer.redeem(to:memo:recordIn:)` takes the user's own `Synchronizer` and, after the
  sweep is accepted, stores the claim transaction in it as a trusted receive (ZIP 315): the main
  wallet shows the incoming gift at once and can spend it after the default 3 confirmations. This
  works while the destination is stopped, and only with the SDK's own synchronizers
  (`SDKSynchronizer`, `SlipstreamSynchronizer`). It returns a `GiftCardRedeemer.Redemption` with
  the submission `results`, the `fee` paid, the `amount` sent to the recipient, and
  `recordedInDestination`, which is `false` (never an error) when the destination could not record
  the claim, including when the claim does not involve the destination's wallet and so was not
  stored there; the funds are on chain once mined. Recording is attempted for every accepted
  transaction, even after a later submission error or a failure to record another. When trust was
  never recorded and the claim pays the destination wallet, normal sync can discover it as an
  ordinary untrusted receive; an unrelated `recordIn:` wallet does not receive the claim. A failure
  to record is logged with `ZcashError.synchronizerTrustedTransactionIdMismatch` (`ZSYNCO0010`) or
  `ZcashError.rustSetTransactionTrust` (`ZRUST0158`). Anyone holding the card link, including
  whoever minted the card, can sign a competing spend of its notes: a reorg after three to nine
  claim confirmations could replace a claim already spent from, a residual risk the shorter wait
  accepts for faster spendability. Externally funded card notes still need ten confirmations.
  `redeem(to:memo:)` records nothing.
- `GiftCardRedeemer.cleanup()` stops the card wallet, waits for its unfinished work, wipes it,
  closes its service connections and Tor runtime, and deletes all of its files; a new redeemer can
  then claim the card. Unredeemed funds stay on the card, since its key is in the link. Each caller
  waits at most 30 seconds, including queued work, before `giftCardCleanupTimedOut` (`ZGIFT0011`),
  and cancellation returns `CancellationError`. Neither stops the cleanup, which keeps the card
  claimed until it succeeds, so keep the UI in a cleanup state rather than creating a replacement.
  Wipe and storage failures reach the caller and are retried with capped exponential delay.
  Releasing a redeemer that was checked, or whose cleanup was requested, finishes the teardown in
  the background.
- `GiftCardRedeemer.removeLeftoverWallets(in:)` deletes the card wallets that a crash or a killed
  app left in a storage directory, and returns how many it deleted. Such a wallet holds the card's
  keys and the claim's recipient, so call it at launch. It never touches a wallet whose redeemer or
  teardown is alive in the process, nor anything that is not a card wallet.
  `GiftCardRedeemer.defaultStorageDirectory` is the directory both use by default.
- `AwaitableStopSynchronizer.stopAndWait()` lets clients of `SDKSynchronizer` and
  `SlipstreamSynchronizer` wait until the synchronizer's stop operation finishes, including
  earlier queued lifecycle work in Slipstream. Idle and unprepared calls complete without waiting
  for a new state-stream event. Existing `Synchronizer` conformers need no new requirement, and
  `stop()` still returns immediately. The classic synchronizer joins processor-owned sync,
  mempool, rewind, polling and action work and supersedes queued automatic restarts. Slipstream can still
  report a non-quiescent stop. Coordinate subsequent starts when pausing the main wallet for a gift claim.
- `OvkPolicy` (`.sender`, `.discard`) and
  `Synchronizer.createProposedTransactions(proposal:spendingKey:ovkPolicy:)` /
  `Broadcaster.createProposedTransactions(proposal:spendingKey:ovkPolicy:)`. With `.discard` the
  transactions' recipients, amounts and memos cannot be recovered from the chain by anyone holding
  the spending account's keys, including this wallet after a restore from seed (its local record
  of the transaction is unaffected). The existing two-argument calls keep `.sender`. Both new
  requirements have default implementations, so custom conformers still compile; those defaults
  throw for `.discard` rather than create recoverable outputs.
- `createProposedTransactions` (on `Synchronizer` and `Broadcaster`) no longer downloads the Sapling
  parameters, nor throws `walletTransEncoderCreateTransactionMissingSaplingParams`, for a proposal
  with no Sapling input, payment, change or dummy output; only Sapling proposals need them. A new
  wallet that only spends Orchard or Ironwood funds never downloads the 50 MB of parameter files.
  A proposal that cannot be inspected throws `ZcashError.rustProposalRequiresSaplingParams`
  (`ZRUST0157`).
- `NetworkActivationHeights.nu7` sets the NU7 activation height of a custom or regtest network.
  A `nil` height means "not activated".

## Changed

- `ZcashError` and `ZcashErrorCode` gain the sixteen gift-card cases named above (`ZGIFT0001` to
  `ZGIFT0016`), `synchronizerTrustedTransactionIdMismatch` (`ZSYNCO0010`),
  `rustProposalRequiresSaplingParams` (`ZRUST0157`) and `rustSetTransactionTrust` (`ZRUST0158`).
  An exhaustive `switch` over either stops compiling until they are handled; see `MIGRATING.md`.
- `TxId.init(_ id: [UInt8])` now throws `ZcashError.txIdNot32Bytes` (`ZMODEL0001`) unless `id` is
  exactly 32 bytes, so call sites need `try`. `TxId.id` is now a `let`: assigning to it no longer
  compiles; create a new `TxId` instead.
- `ZcashTransaction.Overview.getState(for:)` (and the `state` it fills in on the transactions the
  synchronizer returns) reports a trusted receive (`isTrusted`, ZIP 315) as `.confirmed` once it
  is 3 blocks deep, the depth at which its funds become spendable, instead of 10. Untrusted
  receives, sent, self-send and shielding transactions are unchanged. No call site needs editing.

### NU7 pre-release crates

- The SDK now builds on the NU7 pre-release generation of the underlying Zcash Rust crates and the
  `zodl-slipstream` 0.4.0-pre.1 engine.
- Every unified address, unified full viewing key and unified incoming viewing key string the SDK
  returns is ZIP 316 revision 0, with every receiver or item it carries. Revision 2 is used only
  for a value revision 0 cannot represent (one with expiry metadata, a P2SH viewing-key item, or
  only transparent items). Decoding still accepts both revisions.
- Coinholder voting is built on `zcash_voting` 5.1.1-rc.3 as it stands at the head of
  valargroup/zcash_voting#373, the pull request that moves its librustzcash backend to the NU7
  pre-release crates. No release carries that change yet, so the Rust core takes the crate, and
  the crates under it that the change also needs, from git revisions; they are replaced by the
  releases once those exist. The voting API is unchanged.

## Fixed

- Explicit starts requested from rewind completion wait for retained rewind callbacks to finish,
  preserve retry intent and coalesce into one sync run. A later stop or wipe cancels that request.
- `SDKSynchronizer.rewind(_:)` keeps stopped and never-started wallets stopped after success or failure.
  A stop requested during rewind also prevents automatic polling from restarting. Call `start()` explicitly to resume syncing.
- Block download shutdown now waits for in-flight storage writes even when its caller is
  cancelled. Cancellation during the final write no longer starts an extended download range,
  and `SDKSynchronizer.wipe()` waits for a block download that a cancelled sync action started
  before it deletes anything. No call-site changes are required.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3485000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3507500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4360000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4470000.json
````

# 5.0.0 - 2026-09-23

## Added

- `TorClient.httpGet(for:retryLimit:timeoutMilliseconds:)` provides isolated GET requests with a positive timeout covering queue wait, retries, and response body collection. It requires a prepared Tor client.

### Coinholder voting on zcash_voting 5.1

- The voting API is now a round session. `VotingRoundSession` — opened through
  `Synchronizer.makeVotingRoundSession(backend:inputs:binding:route:epoch:)` — plans a round,
  records the ballot, lays out bundles, precomputes, proves, signs, submits, delivers helper shares
  and confirms them, and answers with a `VotingRoundRunReport` saying where it stopped and why. The
  step-by-step `VotingRustBackend` calls a host used to sequence itself are gone, so a voting host
  is rewritten around the session rather than adjusted; `MIGRATING.md` carries the call sequence and
  the replacement for each removed call. `VotingRustBackend` keeps only the sidecar: opening it,
  binding it to a wallet, the reads a round list is rendered from, and the maintenance calls made
  outside a round.
- A session holds one service configuration — the helper fleet, the vote-tree nodes and the round's
  timing — over the inputs it was opened with, and both drivers read it on every dispatch rather
  than capturing it when a run starts. `VotingRoundSession.updateHostConfiguration(_:)` replaces it
  at any time, including while `run(signer:policy:overrides:events:)` or
  `trackShares(policy:overrides:events:)` is in flight: a run can take minutes, and this is how a
  host whose service configuration has moved on gets it to a round already under way. It returns as
  soon as the merge is recorded, whatever else the session is doing, and throws
  `VotingRustBackendError.sessionClosed` on a closed session.
  Every writer merges into that configuration field by field: a `VotingHostOverrides` field that is
  named replaces the current value, one left absent keeps whatever is in place. The `overrides` a
  run or a tracking call passes are merged once that call has been admitted — a `sessionBusy` or
  `sessionClosed` refusal merges nothing — and before its signer is built, so they hold for the
  session rather than for the one call even when the call goes on to fail, as
  `run(signer:policy:overrides:events:)` does on a seed it cannot build a signer from. Nothing rolls
  that merge back, so a host that wants a later call driven against the values the session was
  opened with names those values on that call.
- New on the surviving `VotingRustBackend` surface, alongside the session:
  `roundPlan(roundId:proposalIds:)` and `pendingShareRounds()` (the reads a round list and a
  share-tracking schedule are built from), `resetVoteTree(roundId:)`,
  `deleteRound(roundId:discardingRecovery:)`, `clearBallotIntents(roundId:proposalIds:)`,
  `keystoneSignatures(roundId:)`, `configureProving(_:)`, and
  `validateRoundId(_:)`, which reports whether a string is a canonical round id without needing a
  database or a session. `retryBlockedCombinedCast(roundId:bundleIndex:)` forgets a bundle's
  combined-cast rejection streak and answers whether there was one: the wallet stops re-proving a
  delegation the chain keeps refusing, and this is the voter's explicit "the cause is fixed", so it
  belongs behind a deliberate retry rather than an automatic one. `VotingRoundSession.eligibility()`
  answers a `VotingEligibilityReport` — distinct note count, eligible weight, whether this account
  can vote at all, and the value a privacy trim would drop — without persisting anything, so a
  screen can say "you cannot vote in this round" before a round row exists.
- `Synchronizer` gained `makeVotingRoundSession(backend:inputs:binding:route:epoch:)`, with the
  matching `ClosureSynchronizer` and `CombineSynchronizer` counterparts. `VotingTransportRoute`
  names the route the session's traffic takes for its whole life: `.tor` fails
  closed, throwing `ZcashError.torNotEnabled` when Tor is off and `ZcashError.torClientUnavailable`
  when the conformer has no Tor client at all, and never falls back to a direct connection. All
  three protocols carry a default implementation that opens `.direct` sessions and refuses `.tor`,
  so existing conformers and test doubles keep compiling unchanged. Every service the session
  touches takes that route — chain and helper traffic, PIR queries and vote-tree sync — because a
  PIR query hides which rows are fetched, not who fetches them.
  That route owns the vote-tree client, which costs bandwidth and memory a host should budget for:
  a session's first sync of a round's tree starts from scratch rather than continuing the previous
  session's, so reopening an already-synced round pays for the whole tree again, and a route change
  — always a new session — resyncs over the new route. This is not only the cost of calling
  `VotingRoundSession.syncVoteTree(nodeUrl:)`: `run(signer:policy:overrides:events:)` syncs the same
  tree, on the same session route, whenever it casts a vote, so a host that never calls
  `syncVoteTree(nodeUrl:)` itself pays it too.
  The tree also stays in memory after `close()`, for as long as its client holds any round's state
  — and the client owns the session's transport, which on a `.tor` session is that session's
  isolated Tor client. It therefore outlives both the session and the voter switching Tor off.
  `VotingRustBackend.resetVoteTree(roundId:)` releases it, as does closing the sidecar once nothing
  holds it open. Reset when the voter leaves the round rather than on every `close()`: the reset
  forgets that round on every tree client of the wallet, a concurrent session's included.
  The reset is scoped to the sidecar and the wallet id currently bound, so on an account switch call
  it **before** `VotingRustBackend.setWalletId(_:)` — after the switch it resets the new wallet's
  clients and leaves the old wallet's tree, and its Tor client, in memory.
- A run's live events are a best-effort narration and may be dropped under load: the
  `VotingRoundRunReport` a call returns, not the `VotingRoundDriveEvent` stream, is the authoritative
  account of what a run did. Events are delivered one at a time on a serial queue per session, and
  every event of a call arrives before that call returns. The closure must not block that queue, and
  must not wait on the call that is emitting into it.
- `VotingBundleLayout` carries `privacyTrimDroppedBundles`, `privacyTrimDroppedNotes`,
  `privacyTrimDroppedValueZatoshi`, `skippedSuffixBundles`, `skippedSuffixNotes` and
  `skippedSuffixValueZatoshi`; `VotingEligibilityReport` carries `privacyTrimDroppedValueZatoshi`,
  `skippedSuffixBundles`, `skippedSuffixNotes` and `skippedSuffixValueZatoshi` — the raw note value a
  privacy trim withheld and the trailing bundles a host removed with
  `deleteSkippedBundles(roundId:keepCount:)`, so a screen can show what a round no longer counts.
  Both report raw note value, not the bundle-quantized voting weight the round counts.
- The reports carry the round's durable evidence: `VotingRoundRunReport` has `shareDeliveries` and
  `delegations`, `VotingRoundStepFailure` has `strongestChainState`, `chainOutcome`, `plan`,
  `shareDeliveries` and `delegation`, `VotingRoundStepProgress` has `step`, `voteCommitStage`,
  `voteKeys`, `chainOutcome`, `shareDelivery` and `share`, and `VotingShareTrackingRunReport` has
  `resubmitted` and `ambiguous`. `VotingChainSubmissionOutcome` carries
  `diagnosticKind: VotingChainDiagnosticKind?` beside `diagnosticMessage`: branch on the kind, never
  on the message text. The supporting types are `VotingChainDiagnosticKind`, `VotingVoteKey`,
  `VotingShareDeliveryOutcome`, `VotingShareBatchDeliveryReport`, `VotingSignedDelegation` (a signed
  bundle is not proof its transaction was submitted or confirmed), `VotingChainSubmissionState`,
  `VotingChainSubmissionStateEvidence`, `VotingChainSubmissionFailureState`, `VotingVoteCommitStage`
  and `VotingResubmittedShare`. Every one of these fields decodes leniently, defaulting to empty or
  absent when a payload omits it, so a report an older core produced still decodes — including a
  diagnostic that carries a message without a classification, which reads as a `nil`
  `diagnosticKind` beside an intact `diagnosticMessage` rather than failing the whole outcome.
  `VotingDelegationStatus` carries the same `diagnosticKind: VotingChainDiagnosticKind?` and
  `diagnosticMessage: String?` for the diagnostic a sidecar persisted, so a host can show what a
  delegation drew from the chain even after a restart, when no live chain outcome exists any more.
  It is always recorded on a `terminal` row; it is also recorded for a bundle whose combined
  delegate-and-cast batch the chain keeps refusing, which reads `terminal == false` because the
  bundle is retired to a state it can be cast from again, and it may be recorded while a submission
  the lifecycle still manages recovers from an ambiguous dispatch. Read the diagnostic from whichever
  rows carry one rather than from the terminal ones alone.
- `VotingRoundPlan.hasLegacyInFlightSubmission` reports a round holding a delegation or a vote this
  wallet built that an older SDK dispatched and never saw confirmed. Upgrading keeps every row of
  the voting database, but the chain lifecycle this SDK drives owns only the submissions it reserved
  itself, so such a transaction is not adopted and resuming it is unsupported: running the round
  plans an advance step and re-dispatches the same transaction — rebuilt from its persisted inputs
  and re-signed over the stored sighash, so the bytes need not be identical — with no guarantee
  about the outcome. Check it before bundle setup, precompute or `run(signer:policy:overrides:events:)`, and
  treat such a round as display-only. `VotingRoundSession.plan()`,
  `VotingRoundSession.setBallotIntents(_:)` and `VotingRustBackend.roundPlan(roundId:proposalIds:)`
  answer it; the plans embedded in run reports and events do not carry it and read as `false`. Share
  tracking is unaffected, and rounds the older build only set up or saw through to confirmation
  report `false`. A delegation imported from a capability package also reports `false` and is driven
  normally: its transaction was broadcast elsewhere and the lifecycle adopts the hash rather than
  dispatching anything again. See `MIGRATING.md`.
- `VotingRoundPlan.nextSteps` lists every step a plan still owes, in the planner's deterministic
  order, so a host can see which bundles still owe vote work, for example to measure how far a
  submission has got across bundles. A step kind this SDK does not name decodes as `.unknown` with
  its bundle and proposal intact, and a plan without the list reads it as empty.
- `VotingRoundPlan.recoveredVoteWork` lists the vote work a plan recovered from durable state: chain
  submissions to follow up and helper shares to submit, per bundle and proposal. It is not redundant
  with `nextSteps`: a vote whose blocking helper share is being recovered appears here as share
  submission work while its next step is a share confirmation, so a host measuring which bundles
  still owe vote work reads both. Unknown kinds decode as `.unknown`, and a plan without the list
  reads it as empty.

## Fixed

- A bounded Tor GET cancelled or expired before runtime ownership now completes without waiting for a busy
  Tor or synchronizer actor. Later actor admission observes the original deadline and starts no HTTP work.
  Once native resources are owned, cancellation still waits for the bounded operation and safe cleanup;
  final-owner runtime shutdown can extend completion beyond the HTTP timer. This hardening adds no further
  public signature changes, and the existing GET/POST routes remain unchanged.
- `SDKSynchronizer.tor(enabled: true)` and `exchangeRateOverTor(enabled: true)` now ensure the shared Tor client is prepared even when the other feature is already enabled. Existing prepared runtimes are reused, and preparation failures propagate to the caller before the enabled flag is updated. This makes successful enablement sufficient for the bounded GET API's readiness prerequisite.
- `SlipstreamSynchronizer.tor(enabled: false)` preserves the shared Tor client while exchange-rate routing remains enabled, so bounded GET stays available until both features are disabled. Repeated disable calls preserve the same ownership rule.

## Changed

- Custom `Synchronizer`, `ClosureSynchronizer`, and `CombineSynchronizer` conformers and test doubles must implement `httpGetOverTor(for:retryLimit:timeoutMilliseconds:)`; see MIGRATING.md for the async, closure, and publisher signatures. Both shipped engines and adapters provide this bounded GET API. One original budget covers actor admission, executor waiting, retries, and body collection. At most two bounded requests own executor slots across the process, with slots held through disposal. Cancellation or expiry before runtime ownership starts no native work; after ownership begins, cancellation waits for the bounded operation and cleanup. Cleanup, including final-owner runtime shutdown, can extend completion beyond the HTTP timer. Tor must already be enabled successfully; an unprepared runtime throws `torClientUnavailable`. Existing GET/POST APIs are unchanged.

### Coinholder voting on zcash_voting 5.1

- Voting runs on `zcash_voting` 5.1.0 (pinned exactly) with its `lrz` backend. The delegation
  circuit (voting-circuits 0.12) is unchanged from the 4.0.x line this SDK already shipped, so it
  does not gate this upgrade. What does: a vote chain must serve the `delegate-and-cast-vote-batch`
  and `cast-vote-batch` routes. The former has no fallback, and an HTTP 404 or 405 from either route
  is not proof that a mutation was never dispatched — a host sees it as
  `VotingChainDiagnosticKind.endpointUnsupported` when the answer carries the gateway's own error
  envelope, and as `.routeAnswerReplaced` when it does not. See `MIGRATING.md`'s rollout note before
  shipping against a chain that has not been upgraded.
- The host's existing sidecar file is migrated in place, from schema 13 to 24, the
  first time `VotingRustBackend.open(path:networkId:)` opens it. Nothing changes at the call site,
  and rounds already stored survive; an SDK build older than this one can no longer open the
  migrated file, so a downgrade leaves the voting sidecar unusable.
- Voting backends opened on one sidecar path share one connection to it. A second
  `VotingRustBackend.open(path:networkId:)` on a path already open — through another backend or
  through a `VotingRoundSession` still holding it — reuses that connection instead of opening a
  second one, so writers serialize on it rather than contending for the file lock, and only the
  first open migrates the file. A path whose file has been deleted or replaced since it was opened
  is not reused: the open creates a fresh database there, while whatever still holds the old
  connection keeps writing into a database no path names any more. Close every session, then the
  backend, before deleting a sidecar; see `MIGRATING.md`.
- Every failing voting call now throws the crate's own `VotingError`, which carries `kind`
  (`VotingErrorKind`: `invalidInput`, `keystoneSignatureConflict`, `proofFailed`, `busy`, `storage`,
  `internal`, `insufficientEligibility`, `noSpendableNotes`, `setupAlreadyPersisted`,
  `delegationPcztUnavailable`, `dbBusy`, `pirUnavailable`, `delegationTargetMismatch`,
  `delegationAlreadyBroadcast`, `other`), `retryable`, `message`, and `bundleIndex`, `httpStatus`
  and `endpoint` for the kinds that have them. `VotingRustBackendError.rustError(_:)` and
  `.invalidData(_:)` are removed with it: a `catch` that bound their `String` stops compiling, and
  the replacement is `catch let error as VotingError` with a `switch` on `error.kind` — the kinds a
  screen shows rather than reports (`noSpendableNotes`, `insufficientEligibility`) are states, not
  faults. `VotingRustBackendError` keeps `databaseAlreadyOpen` and `databaseNotOpen` and gains
  `sessionClosed` and `sessionBusy`, which are the wrapper's own refusals before any call is made;
  an exhaustive `switch` over it stops compiling until those two are handled.
- Members that kept their name and changed: `listRounds()` answers the new `VotingRoundSummary`,
  whose `phase` is a `String` rather than the removed `VotingRoundPhase` enum and which gained
  `walletId` and `network` — a `switch` over the old enum is replaced by a comparison against the
  crate's phase strings, or better by `VotingRoundPlan.primaryAction`.
  `syncVoteTree(roundId:nodeUrl:)` is `VotingRoundSession.syncVoteTree(nodeUrl:)`, `async` and
  taking no round id — the session is already bound to one — so the sync takes the session's
  route instead of reaching the node directly.
  `deleteSkippedBundles(roundId:keepCount:)` returns `UInt64` instead of `UInt32`.
  `setupBundles(roundId:notes:)` is `VotingRoundSession.setupBundles()`, `async` and returning
  `VotingBundleLayout` instead of `VotingBundleSetupResult`. `resetSessionState(roundId:)` and the
  new `resetVoteTree(roundId:)` refuse an empty round id rather than resetting every round's cached
  tree state. `VotingKeystoneSignatureRecord`'s `sig`, `sighash` and `randomizedKey` are `Data`
  instead of `[UInt8]`.
- `warmProvingCaches()` returns at once and warms in the background instead of warming on the
  calling thread, and the new `configureProving(_:)` must run **before** it: warming starts the
  proving pool, and starting it fixes the policy, after which `configureProving(_:)` returns `false`
  for any policy that disagrees with the one already in force and leaves the running pool alone. A
  host that cares which policy is live must treat `false` as "mine was not applied".
- `VotingRustBackend.withInteractiveProvingBoost` (public since 4.5.0) survives the rewrite. It now
  wraps `VotingRoundSession.run(signer:policy:overrides:events:)` and
  `precomputeDelegationProof(bundleIndex:progress:)` rather than the removed
  `buildAndProveDelegation(intent:)`, so every delegation proof pays the interactive boost, whether it
  runs ahead of time through precompute or during a run; the `.speculative`, non-boosted intent that
  call took has no replacement.
- Voting hotkey generation (`generateHotkey(networkId:)`, `hotkey(fromStoredSecret:networkId:)`),
  the software signer, and `open(path:networkId:)` now accept the regtest network id and resolve
  their voting identity through the registered custom network's base network — a modified-mainnet
  chain votes with mainnet hotkeys and address HRPs. An unconfigured custom network is rejected at
  the call.
- Voting on a custom network is supported only where its consensus branch at the round's snapshot
  height is the same one the base network selects there. Note selection honours the registered
  activation heights, but delegation does not and cannot: the voting crate derives the delegation
  branch from the base network alone and rejects any other. Voting runs on NU6.3 on both sides, so
  where the two differ at least one has not reached NU6.3 at that height, and at least one half
  refuses the round on its own.
  `Synchronizer.makeVotingRoundSession(backend:inputs:binding:route:epoch:)` compares them and
  throws `VotingError` with `kind == .invalidInput` when they disagree, naming both branches and the
  snapshot height, as the first thing it does once its inputs decode. A host on a custom chain picks
  the rounds whose snapshot falls where the schedules agree, and keeps the registered heights
  mirroring the node's own `nuparams`, which is what sync and spending resolve against. Mainnet and
  testnet are unaffected — a standard network is its own schedule and agrees at every height. A
  regtest base is the one stock configuration this turns away:
  `ZcashNetworkBuilder.network(for: .regtest)` activates NU6.3 at height 1 while the voting crate's
  own regtest schedule activates it at height 10, so a round whose snapshot height is below 10 is
  refused there.
- New rounds use the crate's default bundle policy, privacy trim included: trailing low-value
  bundles are dropped until at most two remain, as long as what is dropped stays within 1% of the
  selected value and 1,000 ZEC. Any number of bundles can go that way, so a wallet with a long dust
  tail loses the whole tail rather than two of it; `VotingBundleLayout` reports what was dropped.

## Removed

### Coinholder voting on zcash_voting 5.1

- Removed from `VotingRustBackend` (45 methods): `addSentServers`, `buildAndProveDelegation`,
  `buildPczt`, `clearKeystoneSignature`, `clearRecoveryState`, `clearRound`, `commitVote`,
  `computeShareNullifier`, `confirmVoteSubmission`, `extractPcztSighash`, `extractSpendAuthSig`,
  `generateDelegationInputs`, `generateNoteWitnesses`, `generateVanWitness`, `getBundleCount`,
  `getCommitmentBundle`, `getDelegationSubmission`, `getDelegationTxHash`, `getKeystoneSignatures`,
  `getRoundState`, `getShareDelegations`, `getStoredPcztSighash`, `getUnconfirmedDelegations`,
  `getVoteTxHash`, `getVotes`, `getWalletNotes`, `initRound`, `markShareConfirmed`,
  `markVoteSubmitted`, `precomputeDelegationPir`, `recordShareDelegation`, `recordVcPosition`,
  `recoverWireJson`, `recoverableShareIndices`, `resetTreeClient`, `restoreRecoveredDelegation`,
  `signDelegationRequest`, `storeDelegationTxHash`, `storeKeystoneSignature`, `storeTreeState`,
  `storeVanPosition`, `storeVoteTxHash`, `validatePirProof`, `vanCommitment` and `verifyWitness`.
  What to call instead:
  - Proving, signing, submitting, casting, delivering shares and confirming them are
    `VotingRoundSession.run(signer:policy:overrides:events:)`, with
    `VotingDelegationSigner.software(seed:)` or `.keystoneStored` naming the signing material. The
    seed reaches only the Rust signer, for that call, and is zeroized there: sighashes, PCZTs and
    spend-auth signatures no longer cross into Swift for a software wallet at all.
  - Preparing one bundle ahead of a run is `VotingRoundSession.precomputePir(bundleIndex:)` and
    `precomputeDelegationProof(bundleIndex:progress:)`.
  - Keystone signing is `VotingRoundSession.keystoneSigningRequests(bundleIndices:)` and
    `storeKeystoneSignatures(_:)`, with `VotingRustBackend.keystoneSignatures(roundId:)` for what is
    stored. Signatures are stored one batch at a time, idempotently; there is no single-signature
    store or clear. Each response is read and then checked against the request it answers first: one
    that is not a signed PCZT carrying a spend-authorization signature, and one whose signature does
    not sign its bundle's current signing request, both throw `VotingErrorKind.invalidInput` and
    store nothing of the batch. `VotingError.bundleIndex` names the bundle whose response was
    refused, so a host offers a rescan of that bundle rather than restarting the round; a response
    from before the round's bundles were rebuilt needs a fresh
    `keystoneSigningRequests(bundleIndices:)` first, because a request is built from the bundle's
    stored PCZT, sighash and randomized key. Those checks are why there is nothing to undo — the
    first signature stored for a bundle is the one it keeps.
  - Reading what a round owes is `VotingRoundSession.plan()` or
    `VotingRustBackend.roundPlan(roundId:proposalIds:)`, both answering `VotingRoundPlan`, plus
    `listRounds()` and `pendingShareRounds()`. A plan is made against the proposal roster the host
    authenticated, so a proposal the host cannot vouch for is never planned for.
  - Chasing unconfirmed helper shares is `VotingRoundSession.trackShares(policy:overrides:events:)`.
  - `restoreRecoveredDelegation` and `clearRecoveryState` have no replacement: a round recovers from
    its own persisted state when a session runs it again, and the only deliberate discard is
    `deleteRound(roundId:discardingRecovery: true)`.
  - Three of the removed names are moves rather than lost capability: `clearRound(roundId:)` is now
    `deleteRound(roundId:discardingRecovery:)`, `getKeystoneSignatures(roundId:)` is
    `keystoneSignatures(roundId:)`, and `precomputeDelegationPir(roundId:bundleIndex:notes:…)` is
    `VotingRoundSession.precomputePir(bundleIndex:)`, which takes neither notes nor endpoints
    because the session already holds them.
- Removed public types (31): `HTTPPirSnapshotProbe`, `PirSnapshotProbeOutcome`,
  `PirSnapshotProbing`, `PirSnapshotResolver`, `PirSnapshotResolverError`,
  `RecoveredDelegationBundle`, `RecoveredDelegationRestoreRequest`,
  `RecoveredDelegationRestoreResult`, `VotingBuildPcztParams`, `VotingBundleSetupResult`,
  `VotingDelegationInputs`, `VotingDelegationKeyInputs`, `VotingDelegationPirPrecomputeResult`,
  `VotingDelegationProofParams`, `VotingDelegationProofResult`, `VotingDelegationSignature`,
  `VotingDelegationSubmission`, `VotingNoteInfo`, `VotingPczt`, `VotingPirProof`,
  `VotingProvingIntent`, `VotingRoundPhase`, `VotingRoundState`, `VotingShareDelegation`,
  `VotingStoredCommitmentBundle`, `VotingVanWitness`, `VotingVoteCommit`, `VotingVoteConfirmation`,
  `VotingVoteRecord`, `VotingWireEncryptedShare` and `VotingWitnessData`. The wire and witness types
  are gone because those payloads no longer cross the boundary; `VotingNoteInfo` is gone because the
  session selects notes from the wallet itself, so a host no longer assembles a note list to vote
  with; `VotingProvingIntent` is gone with `buildAndProveDelegation(intent:)`, the only call that
  took one — see the Changed section for what its boost behavior folds into.
- The five `PirSnapshot*` types went with `precomputeDelegationPir`, the only call that used them:
  `VotingSessionInputs.pirEndpoints` now goes straight to the crate's PIR fleet, which normalizes
  and dedupes the list but does not probe it for the round's snapshot. A server serving a different
  snapshot is caught where it matters — the circuit root is compared against the round's stored
  `nullifier_imt_root` and a mismatch fails the call — but it fails as `VotingErrorKind.invalidInput`
  rather than as a transport failure, so the fleet does **not** fail over to the next endpoint. A
  host is therefore responsible for supplying endpoints that serve the round's snapshot: filter them
  before opening the session if the fleet may hold servers that are behind or ahead.

# 4.5.0 - 2026-09-15

## Added

### Transaction outputs in one read

- `Synchronizer.getTransactionOutputs(for transactions:)` returns the outputs of many transactions
  at once, keyed by `rawID`, in one `v_tx_outputs` query per 500 transactions. The
  single-transaction `getTransactionOutputs(for:)` runs one query per call, and every such query
  first materialises the wallet's whole notes union, so a client that mapped a long history one
  row at a time paid transactions × notes for it — 1,256 queries and 25 seconds for a
  1,255-transaction wallet on an iPhone 15, before any contention. The same rows come back in
  milliseconds through this call. Output order within a transaction is by pool and then output
  index, for this call and for the single-transaction one alike; a transaction without outputs has
  no entry. The protocol requirement ships with a default implementation that falls back to one
  single-transaction read per transaction, so custom `Synchronizer` conformers and test doubles
  keep compiling unchanged; both shipped synchronizers override it with the batched read.

### Coinholder polling

- `VotingRustBackend.buildAndProveDelegation` takes a `VotingProvingIntent`. `.interactive`
  (default) behaves as before; `.speculative` runs the proof at utility priority without the
  pool-wide boost, for a proof a host prepares before the user asks for it.
  `withInteractiveProvingBoost` and `interactiveProvingBoostCount` are public so a host can raise
  the pool while it waits on a speculative proof.

## Changed

### Coinholder polling

- Voting runs on `zcash_voting` 4.0.0-rc.1. The 4.0 line keeps the 3.0 API and adopts the
  voting-circuits 0.12.0 delegation circuit, so rounds may carry proposal ids 1 to 50 (was 1 to 15)
  and a wallet built on it votes only on chains upgraded to that circuit. No existing voting
  signature changed (the one addition is under Added); the crate now also accepts `vote_protocol`
  v1 configs alongside v0 and writes its sidecar under immediate SQLite transactions. Building the
  Rust core from source now requires Rust 1.91.
- The PIR client is connected once per voting database handle and reused across the bundles and
  phases of a round (delegation PIR precompute and delegation proof), instead of once per call. The
  connection is keyed by endpoint, layout, and the round's persisted snapshot root, so a server,
  geometry, or snapshot change reconnects. A connected client's actual circuit root must match the
  stored round before the SDK caches or reuses it.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3480000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3482500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4340000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4350000.json
````

# 4.4.0 - 2026-09-10

## Added

### Spendable balance masking

- `SynchronizerState.isSpendableMasked` reports whether the spendable balance in `accountsBalances`
  is currently masked because the engine has not yet confirmed a fresh chain tip — the only signal
  that separates "the wallet cannot spend this" from "the SDK is not willing to say yet," which a
  zero balance alone cannot express (an empty wallet, funds still confirming, and a masked balance
  all read as zero). It clears once the refreshed tip's chain-tip range has been scanned (or the
  pass completes), so the value it uncovers is one the wallet database can already vouch for and a
  client can safely drive a "working it out" affordance from it. The property is additive: the
  memberwise initializer defaults it to `false`, so existing call sites and test doubles are
  unaffected. Always `false` on the legacy `SDKSynchronizer` path, which applies its own masking
  without reporting it here.

### Submissions

- `Synchronizer.transactionSubmissionStatus(for:)` reports how far a transaction this wallet sent
  has got with the servers, so a sent transaction can be shown as handed over instead of as still
  sending for the minutes it waits to be mined. It returns the new `TransactionSubmissionStatus`:
  `.awaiting` (created, not sent yet), `.submitted` (sent, no server has acknowledged it), or
  `.accepted(host:)`, whose `host` is the `host:port` of the server that took it into its mempool.
  `nil` means the SDK has nothing to say — a transaction it never recorded, or a moment when its
  record cannot be read. The method has a default implementation returning `nil`, so custom
  `Synchronizer` conformers and test doubles keep compiling unchanged; the same method, and the
  same default, is on `ClosureSynchronizer` and `CombineSynchronizer`. Acceptance describes
  submission only, never mining: the SDK keeps resubmitting an accepted transaction until it is
  mined or expires, exactly as before. The SDK's submit-plan database gained one nullable column
  to record this; the change is additive and the file stays readable and writable by older SDK
  builds on the same device.

### Recovery

- `Synchronizer.restartSync(at:)` rebuilds the sync engine at the given endpoint — the same server
  or a different one — and starts a pass regardless of whether one was running. Call it when the
  SDK's own stall recovery has given up (`SynchronizerEvent.syncStalled(attempt:gaveUp: true)`): a
  plain `start()` cannot rebuild a handle a failed reopen left behind, and the Slipstream
  `switchTo(endpoint:)` only restarts a pass that was already running and no-ops on the current
  server. Throws what `start(retry:)` throws (`synchronizerNotPrepared`, `migrationSyncBlocked`,
  engine start errors), plus whatever the engine rebuild itself throws. The method has a default
  implementation that reports the capability as unavailable, so custom `Synchronizer` conformers
  and test doubles keep compiling unchanged; the same method, with the same default, is on
  `ClosureSynchronizer` (`restartSync(at:completion:)`) and `CombineSynchronizer` (`restartSync(at:)
  -> CompletablePublisher<Error>`).

### Resubmission

- `Broadcaster.releaseForResubmission(transactions:to:)` records a submit plan for transactions
  the app created but could not hand to a server itself, so the SDK's background resubmission
  broadcasts them on its normal cadence with the same transaction ids. Makes no network attempt
  of its own; an empty endpoint list records nothing and the transactions stay awaiting. The
  method has a default implementation that does nothing, so custom `Broadcaster` conformers
  without submit-plan bookkeeping keep compiling unchanged.


## Changed

- `SlipstreamSynchronizer.importAccount`, `deleteAccount`, `switchTo(endpoint:)` and
  `restartSync(at:)` now throw `ZcashError.slipstreamEngineNotQuiescent` (`ZRUST0155`), and
  `rewind(_:)` and `wipe()` now fail their publisher with it, leaving the wallet untouched, when
  the engine could not confirm within its bounded stop budget that its previous pass and wallet
  writer had stopped; previously the mutation proceeded on the assumption that they had. The pass
  and its writer are each given their own budget, and a refused call that had stopped a running
  pass restarts it before reporting the failure, so the wait can be noticeably longer than a
  single budget. The refusal
  persists across repeated stops: an aborted pass that outlived one stop's budget keeps every
  later stop refusing until that pass has actually finished, not only the most recent one. The
  SDK's own stall recovery meets the same refusal when it reopens the engine and reports it as
  `.error(ZcashError.slipstreamEngineNotQuiescent)` on the state stream together with
  `SynchronizerEvent.syncStalled(attempt:gaveUp: true)`. `SlipstreamEngine.stop()` now returns
  whether the stop was quiescent. `SDKSynchronizer` is unaffected.
- `SlipstreamSynchronizer.restartSync(at:)` now throws `CancellationError` and leaves the engine
  untouched when the calling task was cancelled before the restart began executing (a restart
  already under way completes). Hosts that cancel a restart, for example when the app enters the
  background, no longer get a pass started behind their own stop. `SDKSynchronizer` is unaffected.
  The call still returns only once its queued lifecycle operation is reached, so a cancelled call
  is not necessarily prompt to return.
- `SlipstreamSynchronizer` now bounds each candidate's `getInfo` probe to 5 s instead of the
  endpoint's much longer gRPC single-call default, so a slow or unreachable server can no longer
  make a call take an unbounded amount of time. `evaluateServerSwitch` and `evaluateBestOf` share
  that benchmark, and a server that does not answer within the bound is now dropped from it rather
  than ranked late: `evaluateBestOf` can return FEWER endpoints than the `kServers` it was asked
  for, and an empty array when nothing answers in time, where it previously ranked the slow server
  and returned a full list. A caller that indexes into the result, or that assumes it is
  non-empty, must handle the shorter list — an empty result means "no server qualified", not "stay
  where you are". `evaluateServerSwitch` keeps its shape: a benchmark nothing survives leaves it
  returning `nil`, as it already did whenever no candidate was worth a switch. On both
  `SlipstreamSynchronizer` and `SDKSynchronizer`, the confirming re-probe of the current server is now skipped when the first
  benchmark round produced no results at all — nothing answered, so a second call could not have
  fared any better; the outcome is unchanged.
- `SynchronizerEvent` gained the case `syncStalled(attempt:gaveUp:)`. An exhaustive `switch` over
  `SynchronizerEvent` stops compiling until the new case is handled; matching with `if case`, or a
  `switch` with a `default`, needs no change — see `MIGRATING.md`. The event reports a sync pass
  that made no progress for the stall window. The Slipstream synchronizer no longer merely logs
  such a pass — it restarts it, up to 3 times per engine handle, and reopens the endpoint already
  in use rather than moving the user to another server. Three restarts have two waits between
  them: the SDK waits at least 60 seconds before the second and at least 120 before the third. In
  practice the observed gap is about 120 seconds throughout, because a restarted pass cannot be
  seen to stall again until the 120-second stall window of the new pass has elapsed. The event is
  emitted before each restart begins (`gaveUp == false`, `attempt` 1-based), and once more when
  the SDK stops trying (`gaveUp == true`) — because the cap is reached, or because a restart could
  not bring the pass back up at all; only that second case additionally moves the sync status to
  `.error`. The budget belongs to the handle, so `start()`, `switchTo(endpoint:)` and `wipe()` each
  hand the next handle a fresh one. An app that surfaces connection trouble can treat `attempt: 1`
  as the SDK reconnecting by itself and react only from attempt 2, or when `gaveUp` is true.


## Fixed

- Slipstream lifecycle operations (start, stop, server switch, account import and delete, rewind,
  wipe, and the stall recovery restart) now run one at a time on a single lifecycle queue, and a
  poll tick that was suspended while one of them ran no longer emits events or schedules a recovery
  for a pass that is gone. Previously a stale tick could resurrect a deliberately stopped
  synchronizer, and a recovery restart could tear down a newer pass or start the engine inside an
  account mutation's stopped interval.
- `SynchronizerState.isSpendableMasked` now always describes the balances carried in the same
  emission: a poll that falls back to the previous balances carries their mask flag, and a
  standalone `getAccountsBalances()` read no longer changes the flag the next emission reports.
- A server acceptance that arrives for a submission started before `wipe()` no longer recreates
  the deleted submit-plan store; the store tracks its lifecycle and ignores writes from a previous
  one.
- Cancelling a delegation proof while the PIR servers are still being probed no longer lets the
  proof start afterwards: the resolver and the proving call now check for cancellation before
  entering the FFI.
- A transaction created through `Broadcaster` while a `wipe()` lands mid-creation no longer has
  its "awaiting submission" mark recreate the deleted submit-plan store; like the existing
  acceptance guard, the mark is dropped when it belongs to a lifecycle the store has since wiped.
- `Synchronizer.deleteAccount(_:)` now restarts sync after a failed deletion too, the same way a
  failed account import or rewind already do. Previously a deletion that failed before reaching
  the engine left the synchronizer stopped, with no automatic recovery.
- A restart that fails after a successful account import, delete, or rewind is now reported on
  `SynchronizerState.internalSyncStatus` as `.error`, the same way a failed stall-recovery restart
  already is. Previously the failure was silent: the mutation itself had already succeeded, so
  nothing was thrown, and the synchronizer was left reporting `.syncing` with no pass running.
- A submit-plan release that arrives after `wipe()` no longer recreates the wiped store: reads
  never create the store file, and only a transaction created in the current wallet lifecycle can
  be released to background resubmission.
- Background resubmission treats a submit-plan store whose creation failed as unavailable again and
  skips the transaction, instead of reading the missing file as a never-written store and
  broadcasting through the default endpoint. `transactionSubmissionStatus(for:)` is unaffected: it
  already reported no status for that case.
- The state `start()` publishes before its first pass and the `.stopped` state `stop()` publishes
  now carry `fullyScannedHeight`, like every in-pass state. Previously they omitted it, so it read
  as 0 next to a real chain tip, and a client sizing "blocks remaining" as
  `latestBlockHeight − fullyScannedHeight` saw the whole chain as unsynced for the moment before
  the first in-pass state arrived.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3392500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3477500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4100000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4330000.json
````

# 4.3.0 - 2026-09-08

## Added

### Voting

- `VotingRustBackend.restoreRecoveredDelegation(_:)`, `RecoveredDelegationRestoreRequest`,
  `RecoveredDelegationBundle` and `RecoveredDelegationRestoreResult` restore a delegation from
  recovered `(bundle_index, total_note_value, van_comm_rand, delegation_tx_hash)` tuples. The
  call refuses to clear a round that holds votes, shares, Keystone signatures, or any bundle
  the package does not restore, and reports `.alreadyRestored` without writing when the round
  already holds the package. The package must be contiguous from bundle zero and cover every
  bundle the round holds; it may extend a prefix restored earlier. Each
  bundle carries `van`, the commitment the recovered row held; the call refuses a bundle whose
  blinding and weight do not open it before clearing anything. The request takes a
  `VotingHotkey`; its secret is unwrapped only at the FFI boundary, and the recovered blinding
  factors are `Undescribable`.
- `VotingRustBackend.vanCommitment(hotkey:networkId:roundId:totalNoteValue:vanCommRand:)` returns
  the VAN commitment those inputs open, the value the restore recomputes per bundle.
- `VotingRustBackend.hotkey(fromStoredSecret:networkId:)` returns the `VotingHotkey` a persisted
  stored secret describes, so applications no longer need to pass bare secret bytes to SDK calls
  that want the semantic type.

## Changed

- `ZcashTransaction.Overview.ZIP318Kind` (the type of `zip318Kind`) gained the case
  `canonicalCrossingPayment`: a canonical pool crossing that pays a third party — the same
  on-chain shape as a migration `transfer`, but not a migration this account made. Such
  transactions were previously reported as `notClassified`. An exhaustive `switch` over
  `ZIP318Kind` stops compiling until the new case is handled.

# 4.2.0 - 2026-09-03

## Added

### Balances

- `Synchronizer.getLocalAccountBalances()` and `SynchronizerState.localAccountsBalances` expose
  the last account balances stored in the wallet database without chain-tip freshness masking.
  Wallet apps can keep a stale balance visible while they replace networking. Synchronizers that
  do not support durable snapshots return `nil`. Existing balance APIs keep their masking behavior.

## Changed

- `Synchronizer` gained a new requirement:
  `evaluateServerSwitch(current:candidates:fetchThresholdSeconds:nBlocksToFetch:network:)`. Any
  custom `Synchronizer` conformer or test double stops compiling until it implements it — see
  `MIGRATING.md` for a drop-in stub. The method benchmarks the candidates (always including the
  current endpoint, appending it when the caller's list omits it) and returns the endpoint worth
  switching to, or `nil` to stay. A switch requires beating the current server's score on both an
  absolute and a relative gate; the gates are bypassed only when the current server fails the
  benchmark twice in a row. On `SDKSynchronizer` the block-fetch phase is bounded to the three
  fastest candidates by latency plus the current server — never the whole list — so network cost
  does not grow with the number of candidates. A call whose surrounding task is cancelled returns
  `nil`.
- Proposal and transaction-creation failures now report WHY they failed, and from WHERE
  (MOB-1201). Previously every such failure surfaced as `ZcashError.rustCreateToAddress`, whose
  `errorDescription` printed only the static sentence "Error from rust layer when calling
  ZcashRustBackend.createToAddress" — the rust error string was carried in the associated value and
  never rendered, so a user's error report named no cause and did not even say whether the failure
  happened while BUILDING a proposal or while signing an already-confirmed one.

  The rust layer now classifies these failures instead of flattening them into a string, and each
  call site throws its own code: `rustProposeTransfer` (`ZRUST0151`), `rustProposeTransferFromURI`
  (`ZRUST0057`), `rustProposeSendMaxTransfer` (`ZRUST0129`),
  `rustProposeOrchardToIronwoodMigration` (`ZRUST0152`), and `rustCreateToAddress` (`ZRUST0002`),
  which now covers only the signing step. Two conditions a wallet should render itself rather than
  show as an error get dedicated cases: `rustProposalScanRequired` (`ZRUST0153`) and
  `rustProposalInsufficientFunds(available:required:)` (`ZRUST0154`), the latter carrying both
  amounts as `Zatoshi`.

  BREAKING: the associated value of `rustCreateToAddress`, `rustProposeTransferFromURI`, and
  `rustProposeSendMaxTransfer` changes from `String` to the new `RedactedRustError`, which carries
  a `RustErrorKind` to switch on alongside the message. `ZcashError` also gains a `detail` property,
  and `errorDescription` appends it when present. See MIGRATING.md.

  The rendered detail is redacted at the rust boundary: it never contains an amount, address, note
  identifier or txid, so it is safe to submit in a support ticket. `RedactedRustError` is the
  certificate of that — `detail` renders a payload only when it has that type, so the raw strings
  still carried by other `rust*` cases cannot reach a report. The unredacted text is logged on the
  device at `debug!` level.

## Fixed

- `SyncStatus.==` now reports `.stopped` equal to `.stopped`. Previously two `.stopped` values
  compared unequal, so any `Equatable` type that embeds a `SyncStatus`, such as `SynchronizerState`,
  could never equal itself while the synchronizer was stopped, and code diffing consecutive states
  saw a change on every stopped tick. No call-site edit is needed.
- The server benchmark behind `evaluateBestOf` and `evaluateServerSwitch` no longer ranks
  endpoints whose block stream delivers fewer blocks than requested — an empty or truncated
  stream previously recorded a near-zero time and won the ranking outright.
- The server benchmark closes its per-endpoint gRPC connections when evaluation finishes instead
  of leaving teardown to object lifetime, and stops opening new connections once its surrounding
  task is cancelled.
- Server-benchmark timings use a monotonic clock, so a wall-clock adjustment mid-measurement can
  no longer produce negative or nonsense scores.
- `SlipstreamSynchronizer`'s server benchmark (`evaluateBestOf`, `evaluateServerSwitch`) now
  applies the same health checks as `SDKSynchronizer`: a consensus-branch-id check and a
  synced-height check rule out servers on the wrong fork or far behind the chain tip, and
  regtest chain names are accepted on the regtest network. Previously a stalled server that
  answered `getInfo` quickly could rank first.

# 4.1.0 - 2026-09-01

## Added

- Voting proving now runs at interactive priority while a user is waiting on it.
  `VotingRustBackend.commitVote` and `buildAndProveDelegation` raise the shared rayon
  proving pool's workers from their resting UTILITY QoS to USER_INITIATED for the duration
  of the proving call itself (refcounted; released on every exit path) and detach the
  proving work at `.userInitiated`. The boost is pool-wide while it is held, so background
  proving that overlaps an interactive proving call is temporarily raised with it; outside
  those windows — including during `warmProvingCaches()`, which deliberately stays at the
  pool's resting priority — background proving keeps the existing utility demotion.
- `VotingRustBackend.resetSessionState(roundId:)` — clears a round's cached vote tree and
  locally prepared UNSIGNED delegation setup fields so an interrupted Keystone signing
  request can be rebuilt, while preserving bundles that already have a Keystone signature,
  a stored delegation tx hash, or a recorded VAN position. This is the safe per-round
  cleanup for resuming an interrupted voting session: unlike `clearRound(roundId:)`, it
  never destroys delegation material that an on-chain registration may already depend on.
  Throws `VotingRustBackendError.invalidData` if `roundId` is empty, since the underlying
  call treats an empty round ID as an account-wide reset of every round's cached tree
  client rather than this round's alone.
- `VotingRustBackend.getStoredPcztSighash(roundId:bundleIndex:)` — returns the stored
  ZIP-244 sighash of the bundle's persisted delegation PCZT as `[UInt8]`, matching the rest
  of the voting API surface (`VotingDelegationSignature.sighash`,
  `getDelegationSubmission(...sighash:)`), so a wallet can verify that a persisted Keystone
  signature still matches the bundle's delegation data before trusting it. Takes only the
  round ID and bundle index, scoped to the already-open wallet database — the previous
  keys-taking form never shipped and has been removed. Throws when delegation setup is
  incomplete (e.g. after an interrupted build).
- `VotingRustBackend.clearKeystoneSignature(roundId:bundleIndex:)` — deletes one bundle's
  persisted Keystone signature, so a wallet that discards a stale signature can clear and
  rebuild that bundle's setup via `resetSessionState(roundId:)`, which otherwise leaves
  bundles with a stored Keystone signature untouched. Deleting a missing row succeeds.

## Changed

- Migration runs are now sized PER ACCOUNT, by how the account signs. The contract is the
  `keySource` an account was created or imported with (`prepare(with:walletBirthday:name:keySource:)`,
  `importAccount(ufvk:seedFingerprint:zip32AccountIndex:purpose:name:keySource:birthday:)`), until
  now a free-form client tag the SDK never read:
  - An account whose `keySource` is the new `Account.keystoneKeySource` (`"keystone"`, compared
    case-insensitively) has every migration run it plans from now on sized to what a Keystone signs
    in ONE QR-scanned round (96 Orchard-family actions: 16 per note-preparation transaction, 3 per
    transfer) instead of to a fixed note count. A run's action count follows the wallet's
    fragmentation, so the previous flat 50-notes-per-run cap could still need several signing
    ceremonies inside what the UI presents as one run. `proposeMigrationTransfers`,
    `estimateMigrationRuns`, `isNoteSplitNeeded`, `prepareNoteSplit`, `residualAfterMigration` and
    `restartCurrentMigrationStep` all plan and preview under this sizing: expect MORE runs on a
    large or fragmented wallet, each with `MigrationRunEstimate.Run.keystoneSigningSessions == 1` (a
    run exceeds one round only when even a one-note run would, which no smaller run can fix).
    Because each smaller run re-consolidates its own funding notes, the whole balance migrates
    through more preparation transactions in total than under the old flat cap, so the total ZIP 317
    fees paid over all runs are somewhat higher — and because runs are sequential and each carries
    its own ZIP 318 broadcast spread, the wall-clock time to migrate the whole balance grows with
    the run count (`MigrationSchedule.estimatedDurationHours` describes one run). A run committed
    before this change keeps the shape it was planned with until it completes;
    `restartCurrentMigrationStep` cancels it and re-plans under the new sizing.
  - Every other account (including a `nil` `keySource`) is signed in process, where a signing round
    has no per-interaction cost to bound, and keeps the 50-note-per-run cap sizing it had before:
    runs, schedules and fees are unchanged for these accounts. `Run.keystoneSigningSessions` is
    still reported for their runs, as what a Keystone would need for a run of that shape, for
    comparison only. Tagging a seed-derived account created through `prepare(...)` with
    `Account.keystoneKeySource` is accepted but buys nothing: it signs in process regardless and
    only gets the smaller, costlier runs.

  No call-site edit is needed, but stamp `Account.keystoneKeySource` rather than a display string:
  a host that imports a Keystone account under any other `keySource` gets the in-process sizing
  with no error, and must re-import the account under the constant to get one-round runs — there is
  no API to re-tag an existing account. `estimateMigrationRuns` and `residualAfterMigration` walk
  the runs with the real planners, so they cost one planning pass per run (plus a per-run sizing
  search for a Keystone account) and are not per-frame reads on a large or fragmented balance.
- `residualAfterMigration(accountUUID:)` now reports what the WHOLE migration leaves in Orchard —
  the remainder after the last run, the same value as
  `estimateMigrationRuns(accountUUID:).finalResidual` (`nil` when it is zero) — instead of what the
  NEXT run alone would leave. It is read fresh from the live spendable balance on every call and no
  longer from the stored run. What changes, moment by moment:
  - On a balance that takes more than one run, the old figure was mostly the balance the later
    runs migrate; the new one is the remainder after all of them.
  - On a single-run balance the value is unchanged before and during the run.
  - After a run completes, the call now reports the dust that remains (the live spendable balance
    once nothing more can migrate) where it previously reported `nil` — a `Complete` screen that
    showed a residual card or a "Lock balance" offer only for a non-`nil` value now has one.
  - A balance whose canonical split the wallet's notes cannot fund now reports the whole spendable
    balance as the remainder, where the old read threw.
  - While a run is in flight it previews what stays after the runs that follow the current one
    (the run's reserved notes and unmined preparation change are outside the spendable balance)
    and settles once that run completes.
  It is computed from the same multi-run estimate as `estimateMigrationRuns`, so it costs one
  planning pass per remaining run instead of one; a host that already holds an estimate should read
  its `finalResidual` rather than pay for a second one. A "Lock balance" offer built from it belongs
  only after `proposeMigrationTransfers` returns the empty schedule: `lockMigrationResidual` locks
  every spendable Orchard note, not just the residual. No call-site edit is needed.

# 4.0.0 - 2026-08-19

## Added
- The shielded voting surface (`VotingRustBackend`, the public `Voting*` types,
  `PirSnapshotResolver`/`PirSnapshotProbing`/`HTTPPirSnapshotProbe`, and the
  `zcashlc_voting_*` FFI) is restored on the Ironwood (NU6.3) stack, having been
  absent from 2.7.0-rc.1. The earlier removal recorded that `zcash_voting` could
  not resolve against the Ironwood `orchard` release; that was true of
  `zcash_voting 1.0.0`, which pins the pre-Ironwood librustzcash family, but not
  of `zcash_voting 2.0.0-rc.3`, which the SDK now builds against.

  The API differs from the one that shipped before 2.7.0-rc.1, because
  `zcash_voting` absorbed orchestration the SDK previously drove step by step.
  Wallet developers upgrading from a pre-2.7.0-rc.1 version must read
  MIGRATING.md; the most consequential change is that voting hotkeys are now
  app-owned random values rather than wallet-seed derivations, so the
  application must persist the hotkey's stored secret and cannot recover it from
  the seed phrase. Types carrying key material or note secrets (`VotingHotkey`,
  `VotingNoteInfo`, `VotingPczt`, `VotingDelegationKeyInputs`) now conform to
  `Undescribable` so their contents cannot leak through logging or reflection.

  The voting network is chosen once, when the database is opened, and every
  database-bound call takes it from there:
  `VotingRustBackend.open(path:networkId:)` gains the network, while
  `initRound(...)`, `commitVote(...)` and `precomputeDelegationPir(...)` no
  longer accept one and `VotingDelegationKeyInputs` no longer carries one. An
  unknown network id is rejected by `open` rather than by each later call, and a
  custom (regtest) network takes its voting identity from the registered base
  network — a modified-mainnet chain votes with mainnet hotkeys and address
  HRPs — so `open` fails if that network has not been configured yet.
- `MaxSpendMode`: describes how a "spend max" request should be evaluated,
  either targeting only currently-spendable funds (`maxSpendable`) or all
  non-dust funds in the wallet (`everything`, which excludes dust notes valued
  at or below the ZIP-317 marginal fee from selection and fails only if non-dust
  funds are unspendable or the wallet is unsynced).
- `Proposal.totalSpendValue()`: the total value a proposal spends across all
  of its steps, before its fee is deducted — each step's inputs minus its
  non-ephemeral proposed change. Ephemeral (ZIP-320) change is spent by a
  later step of the same proposal rather than retained by the wallet, so it
  is not deducted. Combined with the existing `totalFeeRequired()`, callers
  can derive the maximum amount a "spend max" proposal sends to its
  recipient as `totalSpendValue() - totalFeeRequired()`.

- Two thin passthroughs to `zcash_voting` operations the SDK previously made callers assemble by
  hand. `VotingRustBackend.confirmVoteSubmission(roundId:bundleIndex:proposalId:txHash:eventsJson:)`
  hands the chain's confirmation events to the crate, which parses them, records the transaction
  hash, advances the vote-authority-note position and records the vote-commitment tree position in
  one database transaction, returning both as `VotingVoteConfirmation` — replacing a caller-side
  `leaf_index` string split and a two-write window in which a crash could leave the two positions
  disagreeing. `VotingRustBackend.recoverWireJson(commitmentBundleJson:proposalId:shareIndex:voteCommitmentTreePosition:submitAt:)`
  rebuilds one helper-server payload from the persisted recovery bundle with the confirmed position
  late-bound into it, without re-proving or committing again; the returned string is the helper
  request body verbatim.

- `ZcashSDK.nu63ConsensusBranchID` publishes the NU6.3 ("Ironwood") consensus branch ID,
  `0x37a5_165b`. It was already used internally by the server-validation path; it is public now so
  hosts that must name the era — voting delegations are rejected outright when built for the wrong
  branch — take it from the SDK rather than copying the literal.

- `VotingRustBackend.signDelegationRequest(roundId:bundleIndex:keys:seed:)` lets a software
  wallet produce the SpendAuth signature a delegation submission needs. `zcash_voting 2.0` no
  longer derives account keys or signs for its callers, which left
  `getDelegationSubmission(roundId:bundleIndex:signature:sighash:)` reachable only by hardware
  signers; this is the crate's own prescribed software path — it loads the bundle's signing
  request, derives the account Orchard SpendAuth key from the wallet seed, randomizes it with
  the request's spend-auth randomizer and signs the stored ZIP-244 sighash, returning the
  detached signature and that sighash as `VotingDelegationSignature`. The seed is borrowed for
  the call and never persisted, logged or handed to `zcash_voting`; the signature is checked
  against the seed fingerprint the bundle was built for, so signing with the wrong seed fails
  instead of producing a rejected transaction. Software and hardware delegation now converge on
  the same submission entry point.

- `VotingRustBackend.recoverableShareIndices(commitmentBundleJson:)` lists the share indices a
  persisted vote recovery bundle can actually rebuild, via `zcash_voting::share::recover_payloads`'s
  own single-share slicing. Crash recovery previously guessed a share count from `singleShare`
  alone (`singleShare ? 1 : numOptions`), which under-delivers whenever the built share count
  differs from the option count — four of sixteen built shares on a four-option proposal, in the
  case that found this. The crate's recovered payloads are now the source of truth for which
  indices to resubmit.

## Changed

- Voting is pinned to `zcash_voting = "=3.0.0"` (exactly; a non-`=` requirement resolves to
  1.0.0). The 2.0 family made the PIR layout an explicit client/server handshake, so
  `VotingRustBackend.precomputeDelegationPir(...)` and `buildAndProveDelegation(...)` take a
  `pirLayout: VotingPirLayout` — the `pir_depth`/`tier0_layers`/`tier1_layers` triple from the
  round's resolved dynamic voting config. It defaults to `VotingPirLayout.unknown`, the crate's own
  `PirLayout::UNKNOWN` sentinel, which `zcash_voting` rejects: a caller that does not pass a
  resolved layout fails closed before any private query rather than querying with a guessed
  geometry.

  3.0 extends the handshake with the YPIR RLWE polynomial degree: `VotingPirLayout` gains a
  required `polyLen` (2048 or 4096), sourced from the dynamic config's `pir_layout.poly_len` and
  threaded through both wrappers, so PIR queries are built for the degree the server actually
  serves. The 2.0 family hardcoded 2048 and fails against 4096 datasets with opaque tier-1 query
  errors; 3.0 additionally verifies the advertised degree at connect and fails loudly on mismatch.
  `VotingPirLayout.unknown` (`polyLen` 0) still fails closed. Separately, `VoteShareWire` now
  carries `vote_round_id` (32 bytes, lowercase hex), so helper payloads from
  `recoverWireJson(...)` include it — wallets that injected the field into the request body can
  delete the injection.

- The voting FFI no longer maintains its own copies of `zcash_voting`'s wire formats. Payloads bound
  for the vote chain and the helper servers are serialized by the crate and handed across the
  boundary verbatim, which makes two rc.4 wire corrections automatic rather than hand-written:
  `VotingDelegationSubmission` gains `tx1Effects` (and loses the wire-level `sighash`), and helper
  payloads no longer carry every helper's share. Concretely: `VotingDelegationSubmission`'s byte
  fields are now base64 `String`s matching the crate's encoding; `VotingWireEncryptedShare`'s
  `ciphertext1`/`ciphertext2` are base64 `String`s; `VotingSharePayload` is removed; and
  `VotingVoteCommit` no longer carries `sharePayloads`, because payloads built before the vote's
  tree position is confirmed are provisional and must not be submitted.
- `Synchronizer` gained the required method `proposeSendMax(accountUUID:recipient:memo:mode:)` —
  plus matching `ClosureSynchronizer` and `CombineSynchronizer` entries — with no default
  implementation: any external conformer or test double of these protocols must now implement it.
  It proposes a transaction that spends the maximum amount available in the account to a single
  recipient, using `MaxSpendMode` to control how much of the balance is targeted; no `amount` is
  passed, since the fee is already accounted for by the returned proposal. The proposal draws on
  shielded funds only (Sapling, Orchard, Ironwood) — transparent balance is never selected and must
  be shielded first (see `proposeShielding`). Sending a memo to a transparent recipient still throws
  `ZcashError.synchronizerSendMemoToTransparentAddress`, same as `proposeTransfer`. Failures surface
  as the existing `ZcashError.rustProposeSendMaxTransfer` (`ZRUST0129`).

## Fixed

- Voting delegation reads the **Ironwood** note-commitment tree, not the Orchard one. Voting notes
  live in the Ironwood pool and a round's `nc_root` is the Ironwood tree's root at the snapshot
  height, but `zcashlc_voting_generate_note_witnesses` decoded the Orchard tree out of the cached
  `TreeState`, validated that Orchard root against the round's Ironwood `nc_root`, and generated
  witnesses from the wallet's Orchard commitment tree; `VotingRustBackend.extractNcRoot(treeState:)`
  computed the Orchard root too. The two pools are tracked separately and their roots never
  coincide, so every delegation failed with `cached TreeState orchard root does not match round
  nc_root` — on every chain, against every server, for every round. Witness generation now goes
  through `zcash_voting`'s own Ironwood-aware path, which additionally rejects a wallet database
  whose network differs from the round's and a snapshot height that is not NU6.3, and `extractNcRoot`
  returns the Ironwood root. Two regression tests seed a `TreeState` carrying *both* pools and
  assert the Ironwood one wins, so the wrong-pool read cannot return unnoticed.
- `proposeTransfer` and `proposeSendMax` now throw
  `ZcashError.synchronizerSendMemoToTransparentAddress` when a memo accompanies a
  TEX recipient, matching the existing behavior for transparent recipients.
  Previously a memo aimed at a TEX address reached the rust backend and failed
  with a generic `ZcashError.rust*` error instead.

# 3.0.0 - 2026-08-19

## Added

### Custom (regtest-style) networks

- `NetworkActivationHeights` (per-upgrade heights `sapling` through `nu6_3`, plus
  `.allActiveFromGenesis`), `ZcashNetworkBuilder.regtest(activationHeights:)`,
  `ZcashNetworkBuilder.custom(base:activationHeights:)`, and `ZcashSDKRegtestConstants`.
- `ZcashNetwork.saplingActivationHeight`, `.customActivationHeights`, and `.customNetworkBase`.
  Default implementations keep existing `ZcashNetwork` conformers source-compatible.
- A custom network skips the chain-name and consensus-branch-id server checks, in sync validation and
  in `evaluateBestOf(endpoints:)`; the Sapling-activation-height check still applies. Registration is
  process-global and ordering-sensitive — see `MIGRATING.md`.

### Transaction submission

- `timing`-less overloads of `Broadcaster.submit(transaction:to:)` and
  `Broadcaster.submit(transactions:to:)`, defaulting to `SubmissionTiming.default`.

### Balances

- `PoolBalance.lockedValue`: value held by an output lock, excluded from `spendableValue` but still
  owned by the account.
- `AccountBalance.shieldedSpendableValue`, `.shieldedTotal()`, `.shieldedChangePendingConfirmation`,
  and `.shieldedValuePendingSpendability`: sums over every shielded pool, so call sites need not
  hand-sum pools and pick up future pools automatically.

### Ironwood pool

- `ZcashTransaction.Output.Pool.ironwood`: Ironwood outputs decode to their own case instead of
  `.other(4)`. A `switch` over `Pool` with no `default` stops compiling until the case is handled.
- `ZcashNetwork.ironwoodActivationHeight`.
- `ZcashTransaction.Overview.zip318Kind` reports how a transaction classifies against ZIP 318:
  `nonconforming`, `preparation`, `transfer`, or `notClassified`. It is a
  conformance class, not a provenance — only `preparation` and `transfer` name a migration this
  account made. `notClassified` is the absence of a decision rather than a negative one: the
  transaction predates the underlying column, has not been decrypted yet, or carries an encoding this
  SDK does not know. Rescan before reading anything into it.

### Orchard → Ironwood migration

`MIGRATING.md` carries the driver shape, before/after code, and the case-by-case replacement mapping.

- A migration group on the `Synchronizer` protocol, account-scoped by `AccountUUID`. Two accounts
  (for example one software and one hardware-wallet account) can migrate concurrently. Its members
  work without `prepare()`, so a background session can deliver a transfer without starting sync, and
  on custom networks without a prior `Initializer`. `ClosureSynchronizer` and `CombineSynchronizer` do
  not mirror the group.
- Value types: `MigrationAdvance`, `MigrationAdvanceStep`, `MigrationNextWork`, `MigrationStepKind`,
  `MigrationBroadcastInstruction`, `MigrationProveTarget`, `MigrationProveOutcome`,
  `MigrationProgress`, `MigrationSchedule`, `MigrationTransferProposal`, `MigrationTransferResult`,
  `MigrationRunEstimate` (with `MigrationRunEstimate.Run`), `MigrationSyncWakeup`,
  `MigrationPreparationStep`, `MigrationSigningBudget`, `NoteSplitProposal`,
  `PreparedMigrationTransfer`, `MigrationUnsignedTransferPczt`, `MigrationSignedTransferPczt`,
  `MigrationTransactionStatus`, `KeystoneBatchDecodeResult`, and `KeystoneFirmwareVersion`. Migration
  transaction ids are `UInt32`.
- `migrationAdvanceStep(accountUUID:)` is the drive: `nil` when no run is stored, otherwise a
  `MigrationAdvance` whose `.step` is `.prove(transactions:)`, `.broadcast(_:)`, `.rebuild(id:)`,
  `.replan`, `.reevaluate`, `.waiting`, or the terminal `.complete`. `.replan` and `.reevaluate` name
  no transaction: the first asks for a new plan, the second only for a sync. `.complete` is terminal
  per run, including a cancelled one — ask `proposeMigrationTransfers(accountUUID:)` whether anything
  remains to migrate.
- `MigrationAdvance.next` carries the advisory outlook: a `MigrationNextWork` naming the kind of the
  migration's next serviceable work and the earliest height it becomes serviceable at, or `nil` when
  nothing is height-schedulable. A `.broadcast` outlook needs no sync session; a `.prove` one is
  sync-bound. It is a floor, not an appointment, and the next crank supersedes it.
- A `.prove` step carries the whole provable set (`[MigrationProveTarget]`, earliest-ready first,
  never empty), and that batch is the instruction the prove executor takes. Each `MigrationProveTarget`
  carries `isScheduleDue`: `true` means the schedule has already reached that transaction's broadcast
  window, so its missing proof is what blocks delivery now.
- Hand each actionable arm's own payload to its executor: `.prove` to
  `proveMigrationTransactions(accountUUID:_:maxProofs:)`, `.broadcast` to
  `performMigrationBroadcast(accountUUID:_:options:)`, `.rebuild` to
  `refreshStaleMigrationTransfers(accountUUID:usk:)`. `maxProofs` (at least `1`; skips do not spend it)
  bounds a background session's proving CPU. `performMigrationBroadcast` returns the recorded
  `MigrationTransferResult` directly. A stale instruction throws
  `rustMigrationTakeBroadcastTransaction` — discharge it by cranking again, not by retrying the
  executor.
- `MigrationBroadcastInstruction` and `MigrationProveTarget` have no public initializers, so
  un-instructed proving or broadcasting does not compile. Both initializers are
  `@_spi(Testing) public`, so a suite that writes `@_spi(Testing) import ZcashLightClientKit` can
  construct genuine instructions to exercise its driver. This is a Swift-surface property, not a
  security boundary.
- A proved preparation is submitted by the app through its ordinary raw-transaction path.
  `proveMigrationTransactions` returns a `MigrationProveOutcome` — the total proved plus the txids of
  the preparations it proved — and `takeMigrationPreparation(accountUUID:byTxid:)` hands each back as
  a `PreparedMigrationTransfer`. Retrieve at submission time: the wallet's record binds at retrieval,
  and a consumer that crashed before submitting re-retrieves the same bytes over the same record.
  Close the loop on acceptance with `recordMigrationPreparationBroadcast(accountUUID:_:result:)`; a
  non-acceptance needs no call. Both members are preparation-gated — a transfer's txid is refused,
  because transfers are served by the broadcast instruction alone.
- `nextMigrationWake(accountUUID:)`: the outlook retained from the most recent
  `migrationAdvanceStep(accountUUID:)` crank by any caller, so a host can arm OS wake-ups without
  re-cranking. Same advisory-floor contract as `MigrationAdvance.next`, superseded unconditionally by
  the next crank — including to `nil`, which also means no crank has run yet this session. It
  complements `migrationSyncWakeups(accountUUID:)` rather than replacing it: one height against the
  schedule's many, so min-fold the two when arming wake-ups.
- `migrationSyncWakeups(accountUUID:)`: the stored run's minimal sync/proving wake-up schedule — the
  heights to wake, sync and crank at, plus the transfer ids each wake-up covers.
- `estimatedMigrationChainTip()` and `estimatedMigrationSecondsPerBlock()`: a measured-block-rate
  wall-clock chain-tip projection. Both are wallet-scoped and take no account.
  `hasOverdueMigrationTransfers(accountUUID:)` gains a `useEstimatedTip: Bool` parameter (a
  one-argument convenience overload defaults it to `false`) that lets the estimated tip only
  accelerate scheduled-height due-ness; expiry always evaluates against the scanned tip, and an
  estimator failure degrades to scanned-tip behavior. `migrationAdvanceStep` applies the same rule
  with no parameter at all — it always projects the estimate.
- Planning and delivery: a randomized-cadence schedule from `proposeMigrationTransfers(accountUUID:)`,
  committed by `signAndStoreMigrationSchedule`, proved opportunistically during sync by
  `proveMigrationTransactions` at the wake-ups above, then delivered by `performMigrationBroadcast` in
  a session that does not sync. Proving a batch can unblock rows it did not name, so a driver draining
  a run cranks again after each pass. Broadcast never proves: a due row still awaiting its proof
  appears in the `.prove` batch with `isScheduleDue` set rather than as a delivery outcome. A submit
  rejection identifying the transaction as already known is recorded as success, so a retried
  broadcast whose first attempt landed completes the transfer. There is no repair member — every
  repair happens inside `migrationAdvanceStep`, and mined-ness is derived at the wallet's
  fully-scanned height, never reported.
- Recovery: `restartCurrentMigrationStep` cancels and re-plans;
  `refreshStaleMigrationTransfers(accountUUID:usk:)` rebuilds every expired transfer of the stored run,
  all-or-nothing, with `usk` selecting in-process signing or the external-signer lane. A funding note
  spent outside the migration throws, naming `restartCurrentMigrationStep` as the remedy.
- Note split: `submitNoteSplit(accountUUID:proposal:usk:options:)` signs the run, serves the first
  note-split transaction back through the same atomic broadcast seam the delivery step uses, and
  submits it — what it broadcasts is a finalized consensus transaction, with no extract step in
  between.
- External signer: `createUnsignedNoteSplitPCZTs` / `storeSignedNoteSplitPCZTs` and
  `createUnsignedMigrationTransferPCZTs` / `storeSignedMigrationSchedulePCZTs`. All are plural: a run
  has N preparation transactions, and one signing ceremony covers them together.
- Keystone batch signing: `buildKeystoneSignBatchQRParts(requestId:pczts:maxFragmentLen:)`,
  `resetKeystoneSignBatchDecoder()`, `decodeKeystoneSignBatchPart(_:expectedRequestId:)`, and
  `applyKeystoneBatchSignatures(pczts:batchSignResponse:)`. Retain your own unredacted PCZTs and pass
  them back in the same order — signatures align by position. A completed scan is the only place the
  device's `KeystoneFirmwareVersion` is reported; a request-id mismatch throws.
  `batchMigrationPcztsForSigning(_:maxActionsPerSession:)` splits an ordered unsigned-PCZT batch into
  signer sessions bounded by an action budget (`MigrationSigningBudget.keystone` is 96, `.default`
  512), preserving order, for dispatching each session through the QR ceremony on its own.
- Residual and estimation: `lockMigrationResidual(accountUUID:)` locks every spendable legacy-Orchard
  note until explicit unlock and returns the total locked; `unlockMigrationResidual(accountUUID:)`
  returns the number of locks cleared; and `estimateMigrationRuns(accountUUID:)` returns the
  `MigrationRunEstimate` behind a multi-round UI. Locked notes are excluded from selection, so
  migrating a locked residual anyway means `unlockMigrationResidual` then `proposeImmediateMigration`,
  in that order. Each `MigrationRunEstimate.Run` carries `actions` (the signing workload in
  Orchard-family actions) and `keystoneSigningSessions`, summed across runs as `totalActions` and
  `totalKeystoneSigningSessions`.
- `migrationTransactionStatuses(accountUUID:)`: the live per-transaction rows behind
  `migrationProgress`'s summary — kind, lifecycle state, scheduled and expiry heights, readiness, next
  action/blocker, `dependsOn` (the ids of the same run's transactions that must mine first), and
  `anchorBoundaryHeight` (the boundary a transfer's anchor was drawn against; always `nil` for a
  preparation), keyed by a stable id. Input-spend and inherited marks project onto
  `.invalid(reason: .fundingSpent)`, other unsatisfiable causes and an awaiting reevaluation onto
  `.rejectedInvalid`; new expiry decisions use `Blocker.expired`, with `.rejectedExpired` kept
  source-compatible. Chain inclusion outranks both. An empty array means no stored run, not an error.
  `Array<MigrationTransactionStatus>.isPreparationPhaseComplete` is `true` iff every preparation-kind
  row is mined (vacuously `true` when the run needs no preparations).
- Privacy and cost contract to build confirmation UI around: broadcasts go over a dedicated Tor
  runtime, independent of the global `tor(enabled:)` toggle, and fail closed — Tor requested but
  unavailable throws `ZcashError.migrationTorUnavailable`, never a silent clearnet fallback.
  `MigrationNetworkPrivacyOptions.submissionEndpoint` is required: exactly one server per attempt,
  chosen by the host, and confirmation comes from block scanning rather than txid polling. The
  broadcasting members throw `ZcashError.migrationBroadcastDuringSync` while a sync runs, and a record
  failure after a successful broadcast throws the distinguishable
  `ZcashError.migrationRecordFailedAfterBroadcast`, which a later execution window heals.
- Persisting the committed schedule is the host's responsibility; the SDK keeps no copy.
  `MigrationSchedule` gains `preparations: [MigrationPreparationStep]` — the note-preparation
  transactions of the same plan the transfer rows alone do not surface — decoded as an empty array
  from a copy persisted before the field existed. Its `encode(to:)` omits `proposalHandle`, so every
  decoded copy carries handle `0`: re-propose instead of committing a persisted schedule.
- New `ZcashError` cases: `ZRUST0099`–`ZRUST0106`, `ZRUST0108`, `ZRUST0111`–`ZRUST0113`,
  `ZRUST0115`–`ZRUST0122`, `ZRUST0124`–`ZRUST0138`, `ZRUST0140`–`ZRUST0147`, and `ZRUST0149`. Every
  gap in those ranges is a code retired before release with the member it served, and none is reused.

### Slipstream sync engine

- `SlipstreamSynchronizer`, an alternative `Synchronizer` implementation with non-linear
  Spend-before-Sync scheduling, concurrent density-adaptive fetch, per-call Tor policy with server
  failover, and a stall watchdog. Hosts opt in by constructing it; `SDKSynchronizer` remains the
  default. It implements the migration group above with the same session separation. Error codes
  `ZRUST0093`–`ZRUST0097`.
- `SynchronizerState.isRecovering`.
- `Proposal.spendsLegacyOrchardFunds` — whether the proposal spends notes from the legacy Orchard
  pool, so wallets can warn before a turnstile-crossing send.
  `Proposal.testOnlyFakeProposal(totalFee:spendsLegacyOrchardFunds:)` gained a defaulted parameter for
  building test fixtures.

## Changed

- The SDK is licensed under the GNU Affero General Public License, version 3 only (AGPL-3.0-only)
  instead of the MIT License. An application that incorporates it must make the complete corresponding
  source of that application available under the AGPL to its users, including users who interact with
  it over a network, and no permission is granted to distribute such an application through the Apple
  App Store or any other channel whose terms are incompatible with the AGPL. A commercial license is
  available for applications that cannot meet those conditions; see `COMMERCIAL-LICENSE.md`, and
  `LICENSE-EXCEPTIONS.md` for App Store distribution and trademark use.
- `Synchronizer.allTransactions()` is now a protocol requirement, and
  `TransactionRepository.unreconciledTxids()` exposes the read-side reconciliation view, defaulting to
  empty where the engine's view is absent. Any conformer or test double must provide them.
- `Synchronizer.migrationPrivacySyncBufferDuration` is removed, along with its protocol-extension
  default: any reference stops compiling, and there is nothing to replace it with. The migration sync
  gate is now behavior-based and imposes exactly one hold — `start(retry:)` throws
  `ZcashError.migrationSyncBlocked` only while a migration submission is in flight, the seconds
  between the transaction reaching the network and its outcome being recorded. Nothing else holds
  sync, and user intent that requires sync must never be deferred for this. A host that scheduled work
  around the buffer should stop. See `isMigrationSyncBlocked()` and `migrationSyncBlockedStream`. Gate
  files persisted by an earlier build load unchanged.
- `restartCurrentMigrationStep` records the abandoned run with the terminal `Cancelled` status
  (previously `Failed`, which left a deliberate abandonment indistinguishable from a broken run) and
  releases every note reservation its never-broadcast transactions held, so the fresh plan the restart
  previews sees the full balance immediately.
- `migrationTransactionStatuses`, `migrationProgress`, `hasOverdueMigrationTransfers`,
  `hasInvalidMigrationTransfers` and `migrationSyncWakeups` no longer take the database write actor,
  so they answer in milliseconds even while a proof is being generated. A just-mined broadcast can
  trail in these answers by at most one write-lane pass — typically the next sync edge or UI refresh.
  Checkmark and "done" rendering is unaffected, deriving from the wallet's own mined transactions.
- Read-only calls — wallet getters, balances, memos, the `propose*` family — no longer queue behind
  writes, so they answer while a proof is being generated. Write-bearing calls, including each proof
  chunk, remain serialized against one another.
- Updated the librustzcash crates to `zcash_client_backend 0.24.0-rc.7`,
  `zcash_client_sqlite 0.22.0-rc.7`, `zcash_protocol 0.10.4` and `pczt 0.9.2`, which are the source of
  `ZcashTransaction.Overview.zip318Kind` and of the `createTransactionFromPCZT` Ironwood-output fix.
  The family rides an interim git revision until the migration-engine work it depends on is published.

## Fixed

- `getAllTransactions` no longer fails on wallets whose `trust_status` column is NULL — which is every
  wallet today, since transaction trust (`set_tx_trust`) is an opt-in marker with no default and no
  backfill. The strict `Overview` decode threw on the first row, rendering an empty transaction list
  over a fully-populated wallet. A NULL now decodes as untrusted.
- `SimpleConnectionProvider`'s lazy connection init is lock-guarded: two concurrent first-touch reads
  could construct two SQLite connections, silently dropping one and its serial queue with it.
- The Slipstream stall watchdog no longer fires on a restarted engine's inherited history. The
  evaluated span is clamped to the current handle's own lifetime, so time accumulated before — and
  across — a deliberate stop no longer trips the hung-engine log at the moment recovery is working.
- The migration sync gate's blocked stream now wakes at the in-flight marker's own expiry rather than
  only on a flat 15-second ticker, closing a gap of up to a whole interval between a cleared gate and
  resumed sync. With no boundary pending it keeps the flat cadence.
- Proved migration transactions are recorded in the wallet's own transaction tables at proving time,
  so their inputs are marked spent from the moment the proof exists and the wallet's own sends can no
  longer double-spend a scheduled transfer's inputs during the window between proving and broadcast.
- Anchor-retention marks are persisted into the wallet database at wallet open. Retained only in
  memory, they left the database's retained-checkpoint tables empty, so its open-time deep-history
  heal eventually pruned migration boundary anchors once they aged past its margin — permanently
  stalling any migration whose privacy schedule runs longer than that (~3.5 days on testnet, ~8.7 on
  mainnet). Every policy-retained height from NU6.3 activation to the chain tip is now marked durable
  in all three pools before the first session of the app-open.
- A migration transfer whose funding preparation mined later than the anchor boundary drawn for it at
  commit time no longer stalls the migration forever, reported ready to prove, blocked on nothing, and
  proving nothing. The boundary is re-validated against the funding preparations' real mined heights at
  proving time and re-drawn from the note's actual creation height when it postdates the drawn one. A
  wedged run needs no restore: the next sweep re-draws, proves, and the run completes.
- The migration prove sweep no longer freezes interactive reads for its whole duration: proofs are
  produced one per database-actor turn, so screens that read the wallet database wait at most one
  proof instead of the entire sweep. Proving worker threads run at utility QoS on Apple platforms.
- `createTransactionFromPCZT(pcztWithProofs:pcztWithSigs:)` now records the transaction's Ironwood
  outputs. Every Ironwood output was previously omitted, so for a post-NU6.3 PCZT that delivers its
  payment through the Ironwood pool the recipient address and the memo the wallet sent were never
  persisted — and are not recoverable afterwards — while wallet-internal Ironwood outputs stayed
  absent from `getTransactionOutputs(for:)` until the transaction was mined and scanned. Shielded
  outputs stored by this path are now tagged with their note commitment tree, as the ordinary send
  path already did.
- Transactions created from both ordinary proposals and finalized PCZTs are now returned for
  broadcast from the wallet store instead of being reconstructed from `v_transactions`. If that
  history view has not projected the stored row yet, sends and transparent-fund shielding continue
  to submission instead of failing with `ZTREE0001 transactionRepositoryEntityNotFound`.
  Creation-time history events contain every overview currently available and omit only the missing
  entries; failure to read required wallet-store bytes reports `ZRUST0150 rustGetTransaction` with
  the affected transaction id and any ids already read.
- `SlipstreamSynchronizer.wipe()` now deletes the submit-plan database file, as
  `SDKSynchronizer.wipe()` already did. A wallet wiped through the Slipstream synchronizer left
  `submit_plans_<networkId>.db` behind, along with the retry plans it held for transactions the
  wipe had just erased.
- Background transaction resubmission now runs under `SlipstreamSynchronizer` too, matching
  `SDKSynchronizer`: unmined, unexpired transactions are periodically re-broadcast through their
  recorded submit plans, and plans whose transactions have expired are pruned. A transaction that
  never reached the network — submitted while the server was unreachable, or dropped from every
  mempool it was sent to — previously got no second chance on this synchronizer. The check runs at
  most once a minute while the engine is syncing or synced, and the re-broadcast itself is
  throttled as before.

# 2.7.0 - 2026-08-28

## Added
- Ironwood (NU6.3) receive, sync, and send support. Once NU6.3 activates,
  payments to Orchard receivers are delivered through Ironwood bundles in
  version 6 transactions. `AccountBalance.ironwoodBalance` reports the
  Ironwood balance, `ZcashTransaction.Output.Pool.ironwood` identifies Ironwood
  outputs, and `Proposal` reports Ironwood payments and change.
- `Synchronizer.proposeOrchardToIronwoodMigration(accountUUID:)` and its closure
  and Combine adapters propose moving an account's entire Orchard balance to
  its internal Ironwood receiver after NU6.3 activation. The proposal spends
  every Orchard note, deducts the ZIP 317 fee from the transferred value, and
  leaves Sapling and transparent funds untouched. The method throws before
  NU6.3 activation.
- Server validation throws
  `ZcashError.compactBlockProcessorServerMissingIronwoodSupport` (`ZCBPEO0024`)
  when NU6.3 is active but the connected lightwalletd does not provide Ironwood
  tree state. Ironwood sync requires lightwalletd v0.4.18 or newer.
- `ZcashTransaction.Overview.zip318Kind` reports whether a transaction is
  `nonconforming`, `preparation`, `transfer`, `canonicalCrossingPayment`, or
  `notClassified` under ZIP 318. The value describes conformance, not
  provenance; only `preparation` and `transfer` identify this account's own
  migration. `notClassified` means the transaction predates the classification
  data, has not been decrypted, or uses an encoding unknown to this SDK; rescan
  eligible transactions before relying on the value.
- `ZcashTransaction.Overview.spentNoteCount` reports how many of the account's
  notes the transaction spent. `poolCrossingValue` reports the amount moved by
  a wallet-internal shielded-pool transfer, for which `value` contains only the
  negated fee. `isTrusted` reports whether the transaction's outputs become
  spendable at the trusted rather than untrusted confirmation count.

## Changed
- `proposeTransfer` and `proposefulfillingPaymentURI` now propose a ZIP 318
  canonical crossing after NU6.3 for a single canonical-denomination payment
  (`{1, 2, 5} * 10^k` from 0.01 ZEC through 10,000 ZEC) when one Orchard note
  can fund the payment and fee. The transaction uses one unpadded Ironwood
  action, reducing its ZIP 317 marginal fee by one action, but its inputs may
  require confirmations up to two ZIP 318 bucket intervals beyond the supplied
  `ConfirmationsPolicy`. Otherwise, an ordinary transaction is proposed.
- A canonical ZIP 318 crossing uses the oldest single Orchard note that covers
  the payment and fee. Ordinary note selection also now uses the oldest
  eligible notes in chain order instead of scan-discovery order.
- ZIP 318 migrations use shorter transfer and preparation delays and limit
  anchor age to four bucket boundaries instead of sixteen.
- After NU6.3, fee and change calculation charges Orchard spends and outputs as
  separate ZIP 317 actions and charges Ironwood actions against a separate
  bundle. Proposals targeting earlier heights retain the pre-NU6.3 policy.
- `addProofsToPCZT` now proves Ironwood bundles. PCZTs sent to external signers
  use the full signer view and the minimum encoding version that represents
  their content, while retaining Ironwood witness and output-metadata
  redaction.
- Transparent-address transaction enhancement now requires lightwalletd
  v0.4.18 or newer. `ZcashError.serviceGetTaddressTxidsFailed` retains its
  public shape but has updated message text.

## Removed
- The shielded voting API has been removed: `VotingRustBackend`, all public
  `Voting*` types, `PirSnapshotResolver`, `PirSnapshotProbing`, and
  `HTTPPirSnapshotProbe`. Calls using these symbols no longer compile and must
  be removed.

## Fixed
- Wallet databases upgraded by affected prerelease builds no longer fail every
  scan because of a missing ZIP 318 migration column. Production-network data
  is repaired automatically; a migration planned on a test network with a
  custom anchor grid reports `AnchorIntervalMismatch` and must be re-planned.
- ZIP 318 crossings no longer fail with `ProposalError::AnchorNotFound` when an
  anchor bucket boundary contains no note commitments. The SDK falls back to
  an ordinary crossing when no anchor can be computed.
- Hardware wallets can sign post-NU6.3 transactions whose zero-value Orchard
  padding spends previously lacked ZIP 32 derivation metadata. External signers
  that do not support compact PCZT signer views, including deployed Keystone
  firmware, can sign these transactions again.
- Ironwood notes received on an account's internal address are now classified
  as change once the funding account is known. This corrects
  `ZcashTransaction.Overview.hasChange`, note counts, and
  `ZcashTransaction.Output.isChange`; balances were unaffected. Existing data
  is repaired during migration without a rescan.
- Addresses that have received only Ironwood notes are now treated as used, so
  `getCustomUnifiedAddress(accountUUID:receivers:)` does not return them again
  and the receiving account is reported as involved in the transaction.
  Existing data is repaired during migration.
- Transparent outputs funded from Ironwood are attributed to the funding
  account and included in `getTransactionOutputs(for:)`.
- Sent transactions that cannot be observed through shielded scanning are now
  queried by transaction ID, including transactions funded entirely by
  transparent inputs whose outputs belong to another wallet. Their mined and
  expired status is updated correctly, including after a rewind.
- `SynchronizerEvent.minedTransaction` fires exactly once for each sent
  transaction's unmined-to-mined transition, including fully transparent
  transactions.
- `ZcashRustBackend.setTransactionStatus` failures are no longer ignored and
  now throw `ZcashError.rustSetTransactionStatus` (`ZRUST0111`).
- Tor-backed lightwalletd and exchange-rate requests now fail on timeout instead
  of waiting indefinitely. `TorClient.httpRequest(for:retryLimit:)` also rejects
  URL schemes other than `http` and `https`.
- `deleteAccount(_:)` no longer fails when the account is recorded as the
  recipient of one of its own sent outputs.
- Payments to the wallet's own transparent addresses report the transparent
  receiver as the output recipient instead of the account's unified address.
- `createTransactionFromPCZT(pcztWithProofs:pcztWithSigs:)` now persists
  Ironwood outputs, including recipient addresses and memos, and tags shielded
  outputs with their note commitment tree. Wallet-internal Ironwood outputs are
  therefore available from `getTransactionOutputs(for:)` before mining.

# 2.8.0-rc.3 - 2026-07-29

## Changed

- `NetworkType` gained a `.regtest` case: an exhaustive `switch` over it stops compiling until the
  case is handled.
- `prepare(with:walletBirthday:name:keySource:)` no longer takes a `WalletInitMode`, and that enum is
  removed — the SDK derives new-versus-restore from the wallet state and the now-optional birthday.
  Drop the argument; see `MIGRATING.md`.
- `PoolBalance.total()` now includes `lockedValue`, so locked funds stay visible in account sums.
- `proposeImmediateMigration(accountUUID:)` returns an `ImmediateMigrationProposal` (a `Proposal`
  plus its decoded `amount` and `fee`) instead of a `MigrationSchedule`, and executes through the
  ordinary `createProposedTransactions` / `createPCZTFromProposal` pipeline. Record the broadcast with
  the new `recordImmediateMigration(accountUUID:txid:)` so `migrationProgress(accountUUID:)` reports
  it. See `MIGRATING.md`.
- Once an immediate sweep recorded that way mines, `migrationProgress(accountUUID:)` reports `nil`
  again rather than a terminal snapshot: there is nothing for the user to acknowledge, and a
  balance-gated prompt re-offers only if new Orchard funds arrive. `MigrationProgress.isImmediate`
  distinguishes an in-progress immediate sweep from an engine-tracked run; its initializer defaults
  the field, so existing construction still compiles. The immediate lane never creates an
  engine-tracked run, so `migrationAdvanceStep(accountUUID:)` stays `nil` throughout — the two
  surfaces are orthogonal.
- The SDK-side migration state machine (`MigrationState`, `MigrationAttentionReason`,
  `migrationState(accountUUID:)`) is removed before any release shipped it, replaced by the
  verbatim `migrationAdvanceStep(accountUUID:)` conduit above. See `MIGRATING.md` for the full
  case-by-case replacement mapping.
- `proposeOrchardToIronwoodMigration(accountUUID:)` remains for existing callers, but it sweeps only
  what fits in one transaction and cannot migrate a realistic Orchard balance; new integrations
  should drive the migration group above.
- The wallet database opens with a 15 s SQLite `busy_timeout`, so contention with a concurrent writer
  surfaces as a wait rather than an immediate `database is locked`.
- Updated the librustzcash crates to `zcash_client_backend 0.24.0-rc.6` and
  `zcash_client_sqlite 0.22.0-rc.6`, adopting the revised ZIP 318 migration timing
  (shorter transfer and preparation delays, and an anchor-age cap of 4 bucket
  boundaries rather than 16).
- A canonical ZIP 318 crossing is now funded from the single oldest Orchard note
  that covers the payment and its fee, falling back to ordinary multi-note funding
  when no such note exists. Canonical-denomination payments that previously lost
  the canonical shape to multi-note funding now take it whenever a single covering
  note exists.

## Fixed

- `ZcashRustBackend.decryptAndStoreTransaction` misread the FFI's -1 error sentinel as success (the
  FFI returns 1 on success and -1 on error, never 0, so the `result != 0` guard could not fire). A
  failed decrypt-and-store now throws `ZcashError.rustDecryptAndStoreTransaction` with the
  underlying Rust error instead of silently returning an all-zero txid — previously such failures
  were treated as completed work by transaction enhancement, the mempool monitor, and
  `enhanceTransactionBy`, hiding missing transaction data (memos, transparent history) without any
  error or retry.
- The witnesses-fix gate compared the recorded and current app versions with a plain String
  comparison, which orders versions lexicographically: whenever the shorter number's leading digit
  was the larger one (for example 2.9.0 → 2.10.0, 2.4.9 → 2.4.10, or 2.99.0 → 2.100.0) the upgrade
  read as a downgrade and silently skipped the note-commitment-witness repair check — and kept
  skipping it until some later version sorted above the stale recorded string. Versions are now
  compared numerically component-wise (missing components count as zero), and versions that cannot
  be ordered numerically run the check rather than risk missing a repair.
- The witnesses-fix gate recorded its "already repaired" marker under a single app-wide key.
  Because every synchronizer alias owns a separate data DB, only the first alias to call `prepare()`
  was ever repaired for a given app version; the other wallets' databases were never checked. The
  marker is now scoped per alias. Existing installs have no marker under the new key, so the repair
  check runs once more on the next launch.
- The witnesses-fix gate wrote its marker before running the repair, so a launch interrupted
  part-way through recorded a repair that never completed. The marker is now written afterwards.
- The witnesses-fix gate treated a host that reports no `CFBundleShortVersionString` as if it were
  running version `""`. After the first launch that gate could never re-open, and an unreadable
  version would overwrite a previously recorded real one. A missing version is now treated as
  unknown: the repair runs and no marker is recorded.
- The witnesses-fix marker was only ever moved forward, so a single higher version — a beta the
  user later rolled back from — suppressed the repair for every release below it. The marker now
  tracks the version that is actually running.
- The witnesses-fix gate now logs which version it decided for and why, so a skipped repair leaves
  a trace.
- Memos on Ironwood outputs are retrievable; a note id in the Ironwood pool was rejected as an
  unrecognized shielded protocol.
- `getAccountsBalances()` no longer reports empty balances for up to ~30 s after a restore completes,
  which briefly zeroed the restored funds and any migration eligibility derived from them.
- Under `SlipstreamSynchronizer`, the collapsed balance reported during a restore lands in the
  Ironwood pool once NU6.3 is active rather than in Orchard, so a host gating a migration prompt on a
  nonzero Orchard balance is no longer prompted on a guess. Totals are unchanged.
- `applyKeystoneBatchSignatures(pczts:batchSignResponse:)` accepts a batch whose PCZT ids are not
  engine-numeric; it previously failed after an otherwise successful device scan.
- A malformed or hostile lightwalletd subtree-roots response no longer crashes the process on an
  out-of-range `completingBlockHeight`.
- A stalled Ironwood subtree-roots stream is retried like the Sapling and Orchard streams instead of
  adding the full streaming deadline to every sync pass. Genuine "Ironwood not supported" responses
  are still skipped.
- A wallet whose database was upgraded by a build using
  `zcash_client_sqlite 0.22.0-rc.1` (the 2.6.6 internal build) no longer fails
  every scan. Such a wallet's `orchard_ironwood_migrations` table never acquired
  the `anchor_bucket_interval` column, added to the table-creation migration in
  place afterwards, and the column reference then failed on every scan — no block
  could be written and no transaction ever acquired a mined height, whether or not
  a pool migration was in progress. A new database migration adds the missing
  column. The backfilled value is exact on the production network; on a test
  network, a pool migration planned under a custom anchor grid is reported as
  `AnchorIntervalMismatch` and must be re-planned.
- A ZIP 318 crossing anchored to a bucket boundary whose block contains no note
  commitments in any pool no longer fails with `ProposalError::AnchorNotFound`:
  scanning now creates a checkpoint at every anchor-retention grid height, and
  proposal creation additionally falls back to an ordinary crossing when no anchor
  is computable at the boundary rather than proposing a build that would fail.
- Note selection now draws the oldest eligible notes first, in note commitment
  tree (chain) order. Notes were previously drawn in scan-discovery order, which
  for a restored wallet prefers its most recently discovered — typically newest —
  notes.
- A payment to one of the wallet's own transparent addresses is now reported with
  the transparent receiver address itself as the output's recipient, rather than
  the receiving account's unified address; for outputs the wallet created, the
  recipient address recorded at transaction construction time takes precedence
  over the receiving address.

# 2.8.0-rc.2 - 2026-07-28

## Changed
- `proposeTransfer` and `proposefulfillingPaymentURI`: once NU6.3 is active, a single payment whose
  value is a canonical ZIP 318 denomination (a `{1, 2, 5} * 10^k` amount from 0.01 to 10,000 ZEC)
  crossing the Orchard turnstile is proposed as a canonical crossing. Such a proposal pays one fewer
  ZIP 317 marginal-fee action, and requires up to two anchor-bucket intervals of confirmations on its
  inputs beyond the `ConfirmationsPolicy` you passed. No call-site change: a payment the wallet
  cannot fund that way is proposed as an ordinary transaction, as before.

## Fixed
- An Ironwood note received on an account's internal address is reported as change.
  `ZcashTransaction.Overview.hasChange` was `false` while the note was counted in `receivedNoteCount`
  and `sentNoteCount`, and `ZcashTransaction.Output.isChange` presented the account's own change as a
  recipient of the user's transaction. Balances were unaffected. Existing rows are repaired on
  upgrade; no rescan is required.
- An address that had received only Ironwood notes counted as unused, so
  `getCustomUnifiedAddress(accountUUID:receivers:)` could hand it out again and the receiving account
  was not reported as involved in the transaction that paid it. Since NU6.3 delivers every payment to
  an Orchard receiver in the Ironwood bundle, this affected ordinary receives. Repaired on upgrade.
- `getTransactionOutputs(for:)` omitted the transparent outputs of a transaction funded entirely from
  the Ironwood pool, and could attribute an output funded from several pools to an account other than
  the largest contributor.
- A sent transaction whose shielded spends and outputs this wallet cannot observe — one funded
  entirely by transparent inputs whose shielded outputs belong to another wallet — now has its mined
  or expired status resolved during enhancement.
- Calls routed over Tor time out instead of hanging indefinitely against a server that accepts a
  connection and then never responds: `Synchronizer.refreshExchangeRateUSD()`,
  `TorClient.getExchangeRateUSD()`, and every lightwalletd call the SDK sends over Tor.
- `TorClient.httpRequest(for:retryLimit:)` rejects a `URLRequest` whose URL scheme is neither `http`
  nor `https` instead of sending it as plaintext HTTP.

# 2.7.0-rc.3 - 2026-07-28

## Changed
- `proposeTransfer` and `proposefulfillingPaymentURI`: once NU6.3 is active, a single payment whose
  value is a canonical ZIP 318 denomination (a `{1, 2, 5} * 10^k` amount from 0.01 to 10,000 ZEC)
  crossing the Orchard turnstile is proposed as a canonical crossing. Such a proposal pays one fewer
  ZIP 317 marginal-fee action, and requires up to two anchor-bucket intervals of confirmations on its
  inputs beyond the `ConfirmationsPolicy` you passed. No call-site change: a payment the wallet
  cannot fund that way is proposed as an ordinary transaction, as before.

## Fixed
- An Ironwood note received on an account's internal address is reported as change.
  `ZcashTransaction.Overview.hasChange` was `false` while the note was counted in `receivedNoteCount`
  and `sentNoteCount`, and `ZcashTransaction.Output.isChange` presented the account's own change as a
  recipient of the user's transaction. Balances were unaffected. Existing rows are repaired on
  upgrade; no rescan is required.
- An address that had received only Ironwood notes counted as unused, so
  `getCustomUnifiedAddress(accountUUID:receivers:)` could hand it out again and the receiving account
  was not reported as involved in the transaction that paid it. Since NU6.3 delivers every payment to
  an Orchard receiver in the Ironwood bundle, this affected ordinary receives. Repaired on upgrade.
- `getTransactionOutputs(for:)` omitted the transparent outputs of a transaction funded entirely from
  the Ironwood pool, and could attribute an output funded from several pools to an account other than
  the largest contributor.
- A sent transaction whose shielded spends and outputs this wallet cannot observe — one funded
  entirely by transparent inputs whose shielded outputs belong to another wallet — now has its mined
  or expired status resolved during enhancement.
- Calls routed over Tor time out instead of hanging indefinitely against a server that accepts a
  connection and then never responds: `Synchronizer.refreshExchangeRateUSD()`,
  `TorClient.getExchangeRateUSD()`, and every lightwalletd call the SDK sends over Tor.
- `TorClient.httpRequest(for:retryLimit:)` rejects a `URLRequest` whose URL scheme is neither `http`
  nor `https` instead of sending it as plaintext HTTP.

# v2.8.0-rc.1 - 2026-07-26

## Added
- `ZcashError.initializerSeedMismatch` (`ZINIT0006`):
  `Synchronizer.prepare` / `Initializer.initialize` now validate the supplied
  seed against the wallet's existing seed-derived accounts and throw instead of
  silently opening a wallet the seed cannot spend from (previously the app's
  keychain seed and the on-disk account could diverge, so the wallet displayed
  and received funds at an address it could not spend from). Restoring a
  different wallet requires `wipe()` first. Wallets whose only accounts are
  imported (hardware-wallet UFVKs) are exempt: there is no seed-derived account
  to compare against. See MIGRATING.md.
- `CreatedTransaction`, `SubmissionTiming`, `TransactionSubmissionOutcome`, and
  `TransactionSubmissionReport`: the value types of the reworked `Broadcaster`
  submission API (see Changed).
- `LightWalletEndpoint` now conforms to `Equatable`.

## Changed
- `Broadcaster` has been redesigned for submission to multiple servers. This is
  a breaking change; see MIGRATING.md.
  - `createProposedTransactions` / `createTransactionFromPCZT` return
    `[CreatedTransaction]` (with non-optional `raw` bytes) instead of
    `[ZcashTransaction.Overview]`. `CreatedTransaction(overview:)` rebuilds one
    from a stored overview, e.g. to submit a transaction created in an earlier
    session.
  - `submit(_ rawTransaction: Data, to: LightWalletEndpoint)` is replaced by
    `submit(transaction:to:timing:)`, which submits to all supplied endpoints in
    parallel — first acceptance wins, the remaining submissions get a grace
    window — and returns a `TransactionSubmissionOutcome` instead of throwing.
    `submit(transactions:to:timing:)` submits a batch sequentially and stops at
    the first transaction that is not accepted.
  - The endpoints passed to `submit` are recorded as the transaction's retry
    plan. Background resubmission retries pending transactions through their
    recorded endpoints rather than the synchronizer's default endpoint, and
    never auto-submits a `Broadcaster`-created transaction the app has not
    submitted itself. Plans are kept until the transaction expires, so a chain
    reorg cannot detach a transaction from its endpoints, and
    `Synchronizer.wipe()` deletes them.
  - The retry plan is recorded before any network attempt and survives
    `.cancelled` and `.timedOut`, so both mean "outcome unknown", not "not
    sent"; the transaction may still be broadcast later.
  - With Tor enabled, each endpoint submission uses an isolated Tor client.
- `Initializer.InitializationResult` gained a `.seedNotRelevant` case, returned
  by `Initializer.initialize` and `Synchronizer.prepare` when the rust layer
  reports that the provided seed is not relevant to the wallet database.
  Previously this was indistinguishable from `.success`, so callers proceeded as
  if they had prepared the wallet they expected even when the database on disk
  belonged to a different wallet (for example, a device-backup restore that
  brings back `data.db` without the matching keychain seed). This is a breaking
  change: exhaustive switches over `InitializationResult` must handle
  `.seedNotRelevant` — treat it as you already treat `.seedRequired`. See
  MIGRATING.md.
- New wallets take their birthday from a recent lightwalletd tree state below
  the reorg horizon instead of the bundled checkpoint, cutting first-launch
  scanning while remaining reorg-safe. Falls back to the bundled checkpoint when
  the server is unreachable.

- The lightwalletd protobuf definitions (`compact_formats.proto`,
  `service.proto`) are now vendored from
  https://github.com/zcash/lightwallet-protocol as a git subtree under
  `lightwallet-protocol/`, currently at v0.5.0, and the generated Swift
  sources have been regenerated from it. Future updates should use
  `Scripts/update-lightwallet-protocol.sh <ref>`, which pulls the subtree and
  regenerates the sources (a nix dev shell providing `protoc` is available
  via the new `flake.nix`). Protocol v0.5.0 renames `CompactTx.hash` to
  `CompactTx.txid`, removes `CompactTx.protoVersion`, and adds transparent
  `vin`/`vout` data, the `PoolType` enum, `BlockRange.poolTypes`, and new
  `LightdInfo` fields; these generated types are internal to the SDK, so the
  public API is unchanged.
- Transparent-address transaction enhancement now uses the
  `GetTaddressTransactions` RPC in place of the deprecated (and otherwise
  identical) `GetTaddressTxids`, so it requires a lightwalletd new enough to
  serve lightwallet-protocol v0.3.6 (lightwalletd v0.4.18, 2025-05) or newer.
  The public `ZcashError.serviceGetTaddressTxidsFailed` case is unchanged
  aside from its message text.

## Fixed
- Tor-layer errors (`rustTorConnectToLightwalletd`, `rustTorLwdGetInfo`,
  `rustTorLwdSubmit`, `rustTorLwdFetchTransaction`,
  `rustTorLwdLatestBlockHeight`, `rustTorLwdGetTreeState`) are now treated as
  retryable service errors. Previously they bypassed the retry path and became a
  fatal sync failure, so a transient Tor circuit or stream problem required a
  full app restart to recover. They now trigger the same reset-and-retry
  behaviour as other transport errors, including tearing down cached Tor
  connections, up to `ZcashSDK.serviceFailureRetries` times.
- Server-streaming gRPC calls (UTXO fetch, subtree roots, transparent-address
  transactions, block ranges) now use the endpoint's streaming-call timeout
  rather than its single-call timeout, fixing spurious
  `[ZUTXO0001] Awaiting transactions from the stream failed` and equivalent
  failures on long streams.
- `Synchronizer.createProposedTransactions` and
  `Synchronizer.createTransactionFromPCZT` no longer emit
  `TransactionSubmitResult.submitFailure` for a transaction the server already
  has: on a non-zero submit error code the SDK asks the same lightwalletd
  whether the txid is in mempool or chain and emits
  `TransactionSubmitResult.success` if it is. This covers Zebra's
  `MempoolError::InMempool` / `AlreadyQueued` and zcashd's "already in chain"
  without depending on backend-specific error codes or message text.
- An unmined sent transaction whose expiry height has passed is now reported as
  `.expired` even when the wallet database's `expired_unmined` flag has not been
  updated. Such transactions — in particular sends left unmined across a
  consensus-rule change — previously stayed `.pending` indefinitely.
- Transaction enhancement now retries the write that follows a successful fetch,
  so a transient write failure no longer leaves a transaction un-enhanced after
  a single attempt.
- Background resubmission no longer re-broadcasts a freshly submitted
  transaction during the first sync cycle of a session; its five-minute throttle
  now applies from the first invocation.
- Tearing down a lightwalletd connection now releases its event-loop threads.
  Each ephemeral connection — one per endpoint per `Broadcaster` submission
  attempt — previously leaked a thread for the lifetime of the process.

## Removed
- The shielded voting surface (`VotingRustBackend`, the public `Voting*` types,
  `PirSnapshotResolver`/`PirSnapshotProbing`/`HTTPPirSnapshotProbe`, and the
  `zcashlc_voting_*` FFI symbols) is not shipped. `zcash_voting` cannot resolve
  against the Ironwood `orchard` release, so voting is withheld until the voting
  crates support it. This is a breaking change only for wallets upgrading from a
  2.6.0-alpha tag; the surface was already absent from 2.7.0-rc.1 onward. See
  MIGRATING.md.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3340000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3390000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4010000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4090000.json
````

# 2.7.0-rc.2 - 2026-07-26

## Changed
- The lightwalletd protobuf definitions (`compact_formats.proto`,
  `service.proto`) are now vendored from
  https://github.com/zcash/lightwallet-protocol as a git subtree under
  `lightwallet-protocol/`, currently at v0.5.0, and the generated Swift
  sources have been regenerated from it. Future updates should use
  `Scripts/update-lightwallet-protocol.sh <ref>`, which pulls the subtree and
  regenerates the sources (a nix dev shell providing `protoc` is available
  via the new `flake.nix`). Protocol v0.5.0 renames `CompactTx.hash` to
  `CompactTx.txid`, removes `CompactTx.protoVersion`, and adds transparent
  `vin`/`vout` data, the `PoolType` enum, `BlockRange.poolTypes`, and new
  `LightdInfo` fields; these generated types are internal to the SDK, so the
  public API is unchanged.
- Transparent-address transaction enhancement now uses the
  `GetTaddressTransactions` RPC in place of the deprecated (and otherwise
  identical) `GetTaddressTxids`. This raises the minimum server requirement:
  the SDK now needs a lightwalletd serving lightwallet-protocol v0.3.6 or
  newer (lightwalletd v0.4.18, 2025-05). Against an older server, enhancement
  of transparent transactions fails rather than falling back.
  `ZcashError.serviceGetTaddressTxidsFailed` is unchanged apart from its
  message text.
- Adding proofs to a PCZT now reuses a cached Orchard-family proving key
  across the Orchard and Ironwood proofs (both use the same PostNu6_3
  circuit after NU6.3) instead of rebuilding the key for each, and derives
  the Ironwood circuit version from the PCZT's consensus branch id rather
  than hardcoding it. The resulting proofs are unchanged.

## Fixed
- Hardware-wallet signing of post-NU6.3 (v6) transactions: the
  wallet-controlled zero-value Orchard spends that pad such transactions now
  carry ZIP 32 derivation metadata (via `zcash_client_backend 0.24.0-rc.4`),
  so signers can identify and sign them. Previously these actions were
  unsignable and v6 sends failed at finalization with a missing
  spend-auth-signature error even though the device approved the
  transaction.
- Redacting a PCZT for an external signer now requests
  `zcash_client_backend`'s full (non-compacted) signer view, and the PCZT
  encoding sent to the signer is the minimal version capable of representing
  its content (v1 for v5 transactions). The compact signer view previously
  adopted here requires receiver capabilities (v2 PCZT encoding,
  compact-field resolution) that deployed hardware-signer firmware does not
  provide in its ordinary signing flow, causing Keystone sends to fail at
  finalization with a missing-signature error. The Ironwood bundle redaction
  is preserved: the full view clears Ironwood spend witnesses and output
  metadata alongside the other bundles.

# 2.7.0-rc.1 - 2026-07-25

## Added
- Ironwood (NU6.3) receive/sync readiness. `AccountBalance.ironwoodBalance`
  exposes the Ironwood (Orchard note-version V3) pool balance alongside sapling
  and orchard (masked with them while the chain tip is stale). The lightwalletd
  protocol gains the Ironwood fields (`CompactTx.ironwoodActions`,
  `ChainMetadata.ironwoodCommitmentTreeSize`, `TreeState.ironwoodTree`,
  `ShieldedProtocol.ironwood`); `UpdateSubtreeRootsAction` fetches and stores
  Ironwood subtree roots (best-effort, skipping when the server does not serve
  them); and checkpoints can carry an `ironwoodTree` state. The path is dormant
  until NU6.3 activates and a lightwalletd serves the fields.

## Changed
- Bumped the Rust dependency stack to the Ironwood (NU6.3) crates.io releases
  (`orchard` 0.14→0.15, `zcash_client_backend` 0.23→0.24.0-rc.2,
  `zcash_client_sqlite` 0.21→0.22.0-rc.2, `zcash_primitives`/`zcash_proofs`
  0.28→0.30, `zcash_protocol` 0.9→0.10, `zcash_address` 0.12→0.13,
  `zcash_transparent` 0.8→0.10, `pczt` 0.7→0.8, `zcash_keys` 0.14→0.16)
  and dropped the `[patch.crates-io]` git overrides, matching the Android SDK's
  2.5.x dependency set. `addProofsToPCZT` now also proves Ironwood bundles.
- Once NU6.3 activates, a payment to an Orchard receiver is delivered through
  the Ironwood bundle of a version 6 transaction rather than as an Orchard
  output: a `Proposal` reports such payments and the change from Ironwood
  spends as Ironwood-pool outputs, and `createProposedTransactions` and
  `createPCZTFromProposal` build the version 6 transaction that carries them.
- Fee and change calculation derive the Orchard bundle version from the
  proposal's target height instead of always applying the pre-NU6.3 policy, so
  a proposal targeting a height at or beyond NU6.3 activation is charged one
  ZIP 317 action per Orchard spend or output rather than
  `max(spends, outputs)`, and Ironwood spends, outputs and change are charged
  against the separate Ironwood bundle. Proposals below the activation height
  are unaffected.

## Removed
- The shielded voting surface (`VotingRustBackend`, the public `Voting*` types,
  `PirSnapshotResolver`/`PirSnapshotProbing`/`HTTPPirSnapshotProbe`, and the
  `zcashlc_voting_*` FFI). `zcash_voting` cannot resolve against the Ironwood
  `orchard` release, so voting is not shipped on the 2.5.x line, matching the
  Android SDK.

## Fixed
- `deleteAccount(_:)` no longer fails with a rusqlite
  `InvalidParameterName(":address")` error when the account being deleted is
  recorded as the recipient of one of its own sent outputs, as happens after
  an internal transfer to that account. Wallets on the 2.6 line received this
  fix in 2.6.0-alpha.6.

# 2.6.0-alpha.6 - 2026-06-26

## Added
- `BlockEnhancer` now emits structured diagnostic logs at each step of an enhance cycle — cycle start with request count, per-request type and attempt, fetch response shape (status, whether a tx was returned, whether a `minedHeight` was set), the decision taken (`setTransactionStatus` or `decryptAndStoreTransaction`), per-attempt errors with error type, retry exhaustion, and cycle completion. Logs use opaque per-request correlation IDs (no transaction ids, addresses, or other PII) so production logs are debuggable for future stuck-transaction reports without exposing user-identifying data.

## Fixed
- `Synchronizer.deleteAccount(_:)` no longer fails with an `InvalidParameterName` error when deleting an account that is referenced by a cross-account transaction — for example, disconnecting a Keystone hardware-wallet account after funds were transferred between it and another account in the same wallet. Fixed upstream in `zcash_client_sqlite` 0.21.1 ([librustzcash#2426](https://github.com/zcash/librustzcash/pull/2426)); the bundled `libzcashlc` now builds against that version.
- `BlockEnhancer` retry loop now covers the post-fetch write step (`setTransactionStatus` / `decryptAndStoreTransaction`) on the `.getStatus` and `.enhancement` branches. Previously `retry = false` was set immediately after the fetch returned, so a write failure short-circuited the loop after one attempt and the new "retry exhausted" diagnostic never fired — exactly the stuck-transaction signature this PR is meant to make diagnosable. The `.transactionsInvolvingAddress` branch already had the correct ordering; the three cases are now consistent.
- `TxResubmissionAction.latestResolvedTime` now seeds to the current wall-clock time at construction instead of `0`. The previous zero-init made the 5-minute throttle a no-op on the action's first invocation (`diff = now - 0` is ~56 years, well over the 300s threshold), so the action could re-broadcast a freshly-submitted transaction during the very first sync cycle of the session. The throttle now engages on first invocation as intended.

## Changed
- New wallets now use a recent tree state from the lightwalletd server as the wallet birthday, reducing unnecessary block scanning on first launch while retaining reorg safety. Falls back to the bundled checkpoint if the server is unreachable.
- `Broadcaster` has been redesigned for multi-server submission (breaking change to the 2.6.0-alpha API; see MIGRATING.md):
  - `createProposedTransactions` / `createTransactionFromPCZT` now return `[CreatedTransaction]` (with non-optional raw bytes) instead of `[ZcashTransaction.Overview]`.
  - `submit(_:to:)` (raw bytes, single endpoint) has been replaced by `submit(transaction:to:timing:)` which submits to multiple endpoints in parallel — first acceptance wins, remaining submissions get a grace window — and returns a `TransactionSubmissionOutcome` instead of throwing. A batch variant `submit(transactions:to:timing:)` submits sequentially and stops at the first transaction that isn't accepted.
  - The endpoints used for submission are recorded as the transaction's retry plan (persisted in the SDK's general storage). Background resubmission retries pending transactions through their recorded endpoints, skips transactions created through `Broadcaster` that were never submitted, and keeps the default-endpoint behavior for everything else. The plan store fails safe (resubmission skips affected transactions when the store is unreadable), keeps plans until the transaction expires so a chain reorg cannot detach a transaction from its endpoints, and `Synchronizer.wipe()` deletes the plan database file.
  - Cancelling the task that awaits `submit` resolves `.cancelled` promptly; the recorded retry plan stays in place (see MIGRATING.md).
  - With Tor enabled, each endpoint submission uses an isolated Tor client so one stalled endpoint cannot serialize the parallel race.
  - `CreatedTransaction` and `TransactionSubmissionReport` gained public initializers so custom `Broadcaster` conformers and test doubles can construct them.
  - `LightWalletEndpoint` now conforms to `Equatable`.

## Fixed
- `LightWalletGRPCService` now shuts down its NIO event loop group in `stop()`, fixing a thread leak for every ephemeral connection (one per endpoint per `Broadcaster` submission attempt).
- `Synchronizer.submitTransactions` now verifies submit failures against the server before surfacing them: when the submit RPC returns a non-zero error code, the SDK immediately asks the same lightwalletd whether the tx is known via `GetTransaction`, and reclassifies the result as `TransactionSubmitResult.success` if the server reports the tx is in mempool or chain. This covers the cases that previously produced misleading failure UIs — Zebra's `MempoolError::InMempool` / `AlreadyQueued`, zcashd's `RPC_VERIFY_ALREADY_IN_CHAIN`, and any future "already known" variant we don't recognise — without depending on backend-specific error codes or message text.
- `ZcashTransaction.Overview.State.init` now accepts an optional `expiryHeight:` argument and treats an unmined transaction whose `expiryHeight` is at or below the supplied `currentHeight` as `.expired` even when the `expiredUnmined` column hasn't been flipped to `true`. This makes the Swift-side state-machine resilient to lagging or missed updates of that column (in particular: sent transactions that were unmined when the wallet migrated across a consensus-rule change, which previously stayed reported as `.pending` indefinitely). Existing call sites that don't pass `expiryHeight` keep their prior behaviour.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3357500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3390000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4040000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4090000.json
````

# 2.6.0-alpha.5

This release updates from 2.6.0-alpha.4 to fix premature timeouts on UTXO and
other server-streaming gRPC calls (`[ZUTXO0001]`).

## Fixed
- Fixed `[ZUTXO0001] Awaiting transactions from the stream failed` (and the same
  latent timeout on the subtree-root, transparent-address-txid, and block-range
  streams): these server-streaming gRPC calls now use the streaming-call timeout
  instead of the shorter single-call timeout.

# 2.6.0-alpha.4 - 2026-06-04

This release updates from 2.6.0-alpha.3 to integrate support for the NU6.2
network upgrade.

## Changed
- Updated the Rust dependency stack to the released crates.io versions carried
  by 2.5.2 below, including `zcash_protocol` 0.9, which sets the NU6.2
  activation heights (mainnet 3364600, testnet 4052000). Transactions
  targeting those heights and above are built against the NU6.2 consensus
  branch id.

# 2.5.2 - 2026-06-03

## Changed
- Updated the Rust dependency stack to released crates.io versions
  (`orchard` 0.13.1→0.14, `zcash_client_backend` 0.22→0.23,
  `zcash_client_sqlite` 0.20.2→0.21, `zcash_keys` 0.13→0.14,
  `zcash_primitives`/`zcash_proofs` 0.27→0.28, `zcash_protocol` 0.8→0.9,
  `zcash_address` 0.11→0.12, `zcash_transparent` 0.7→0.8, `pczt` 0.6→0.7).
  `zcash_protocol` 0.9 carries the NU6.2 activation heights (mainnet 3364600,
  testnet 4052000), so transactions targeting those heights and above are now
  built against the NU6.2 consensus branch id. The public Swift API is
  unchanged.

# 2.6.0-alpha.3 - 2026-05-27

## Changed
- Updated `zcash_voting` to 0.10.1, taken from the released crate rather than a
  git revision.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3340000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3355000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4010000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4030000.json
````

# 2.6.0-alpha.2 - 2026-05-18

## Added
- `VotingRustBackend.generateHotkey(seed:)`, deriving a `VotingHotkey` from the
  wallet seed.

## Changed
- Updated `zcash_voting` to 0.8.1 (from 0.6.0).

# 2.5.1 - 2026-05-14

## Fixed
- Fixed a bug that could cause transactions shielding more than 150 transparent
  P2PKH inputs to fail due to incorrect fee computation.

# 2.6.0-alpha.1 - 2026-05-12

## Added
- A Swift wrapper over the `zcashlc_voting_*` FFI introduced in 2.5.0:
  `VotingRustBackend` (voting-database handle, round setup and state, vote
  commitment and share-payload construction, share encryption, delegation PIR
  precomputation, vote-tree sync, VAN and note witness generation, and the
  vote/delegation transaction-hash store), the public `Voting*` value types,
  and `PirSnapshotResolver` / `PirSnapshotProbing` / `HTTPPirSnapshotProbe` for
  selecting a PIR snapshot server. This surface was removed again in
  2.7.0-rc.1.

# 2.5.0 - 2026-05-11

## Added
- `SDKSynchronizer.rescanFrom(height:)`: Rescans the chain from the given BlockHeight.
- `SynchronizerState.fullyScannedHeight`: Contiguous-from-birthday scan high-water mark published on `stateStream`/`latestState`. Callers that need an authoritative view of the wallet's note and nullifier state at a specific height (for example, balance anchored at a poll snapshot) should gate on this rather than `latestBlockHeight` (chain tip) or `maxScannedHeight` (head-first scan progress, which can race ahead under Spend-before-Sync).
- `Synchronizer.getTreeState(height:)`: Fetches the commitment tree state at the given block height from lightwalletd and returns the protobuf-serialized `TreeState` bytes, for app-layer consumers that need to hand tree state to an external component (for example, witness generation via FFI). A throwing default implementation keeps the addition source-compatible for downstream `Synchronizer` conformers.
- `zcash_voting` dependency foundation: SDK Rust crate now depends on `zcash_voting 0.5.7` (`default-features = false`, `client-pir`, `client-tree-sync`) and exposes pure-function FFI symbols for share-nullifier computation and PIR proof validation.
- `PirSnapshotResolver`, `PirSnapshotResolverError`, `PirSnapshotProbeOutcome`, `PirSnapshotProbing`, and `HTTPPirSnapshotProbe`: Select a vote-nullifier PIR endpoint whose `/root` metadata exactly matches a voting round's expected snapshot height.
- `Voting*` Swift types: public type contract for the shielded voting FFI boundary, in `Sources/ZcashLightClientKit/Rust/Voting/VotingTypes.swift`.
- `VotingRustBackend`: Swift wrapper for the voting `libzcashlc` surface. A `final class` that owns an opaque `VotingDatabaseHandle` for the duration of a voting session. Exposes:
  - Database lifecycle: `init()`, `open(path:)`, `close()` (idempotent), and `deinit` cleanup, over `zcashlc_voting_db_open` / `zcashlc_voting_db_free`.
  - `setWalletId(_:)` over `zcashlc_voting_set_wallet_id`.
  - `precomputeDelegationPir(roundId:bundleIndex:notes:pirEndpoints:expectedSnapshotHeight:networkId:pirResolver:)` over `zcashlc_voting_precompute_delegation_pir`, with `PirSnapshotResolver`-driven endpoint selection.
  - `generateNoteWitnesses(roundId:bundleIndex:walletDbPath:notes:networkId:)` over `zcashlc_voting_generate_note_witnesses`.
  - Vote-tree sync: `syncVoteTree(roundId:nodeUrl:)`, `generateVanWitness(roundId:bundleIndex:anchorHeight:)`, and `resetTreeClient(roundId:)` over the corresponding `zcashlc_voting_sync_vote_tree` / `_generate_van_witness` / `_reset_tree_client` FFI.
  - Vote casting: `encryptShares(roundId:shares:)`, `buildVoteCommitment(roundId:bundleIndex:hotkeySeed:networkId:proposalId:choice:numOptions:vanWitness:singleShare:progress:)`, `buildSharePayloads(commitment:voteDecision:numOptions:voteCommitmentTreePosition:singleShare:)`, `markVoteSubmitted(roundId:bundleIndex:proposalId:)`, and `signCastVote(hotkeySeed:networkId:commitment:)`.
  - The static `computeShareNullifier(voteCommitment:shareIndex:primaryBlind:)` over `zcashlc_voting_compute_share_nullifier`, with 32-byte input validation.
  - `VotingRustBackendError` cases `databaseAlreadyOpen` / `databaseNotOpen` for handle-state errors, alongside the existing `rustError` and `invalidData`.
- Extends `VotingRustBackend` with additional FFI wrappers and their FFI mappings:

  Foundation helpers (static)
  - `warmProvingCaches()` → `zcashlc_voting_warm_proving_caches`
  - `decomposeWeight(_:)` → `zcashlc_voting_decompose_weight`
  - `generateDelegationInputs(senderSeed:hotkeySeed:networkId:accountIndex:)` → `zcashlc_voting_generate_delegation_inputs`
  - `generateDelegationInputs(senderFvk:hotkeySeed:networkId:seedFingerprint:)` → `zcashlc_voting_generate_delegation_inputs_with_fvk`
  - `extractPcztSighash(pczt:)` → `zcashlc_voting_extract_pczt_sighash`
  - `extractSpendAuthSig(signedPczt:actionIndex:)` → `zcashlc_voting_extract_spend_auth_sig`
  - `extractOrchardFvk(ufvk:networkId:)` → `zcashlc_voting_extract_orchard_fvk_from_ufvk`
  - `extractNcRoot(treeState:)` → `zcashlc_voting_extract_nc_root`
  - `verifyWitness(_:)` → `zcashlc_voting_verify_witness`
  - `validatePirProof(_:)` → `zcashlc_voting_validate_pir_proof` (takes `VotingPirProof`)

  Round lifecycle
  - `initRound(roundId:snapshotHeight:eaPublicKey:ncRoot:nullifierImtRoot:sessionJson:)` → `zcashlc_voting_init_round`
  - `getRoundState(roundId:)` → `zcashlc_voting_get_round_state` (frees `FfiRoundState` via `zcashlc_voting_free_round_state`)
  - `listRounds()` → `zcashlc_voting_list_rounds` (frees `FfiRoundSummaries` via `zcashlc_voting_free_round_summaries`)
  - `getVotes(roundId:)` → `zcashlc_voting_get_votes` (frees `FfiVoteRecords` via `zcashlc_voting_free_vote_records`)
  - `clearRound(roundId:)` → `zcashlc_voting_clear_round`
  - `deleteSkippedBundles(roundId:keepCount:)` → `zcashlc_voting_delete_skipped_bundles`

  Wallet notes
  - `getWalletNotes(accountUuidBytes:dataDbPath:snapshotHeight:networkId:)` → `zcashlc_voting_get_wallet_notes`

  Recovery state
  - `storeDelegationTxHash(roundId:bundleIndex:txHash:)` → `zcashlc_voting_store_delegation_tx_hash`
  - `getDelegationTxHash(roundId:bundleIndex:)` → `zcashlc_voting_get_delegation_tx_hash`
  - `storeVoteTxHash(roundId:bundleIndex:proposalId:txHash:)` → `zcashlc_voting_store_vote_tx_hash`
  - `getVoteTxHash(roundId:bundleIndex:proposalId:)` → `zcashlc_voting_get_vote_tx_hash`
  - `storeCommitmentBundle(roundId:bundleIndex:proposalId:bundleJson:voteCommitmentTreePosition:)` → `zcashlc_voting_store_commitment_bundle`
  - `getCommitmentBundle(roundId:bundleIndex:proposalId:)` → `zcashlc_voting_get_commitment_bundle`
  - `storeKeystoneSignature(roundId:bundleIndex:sig:sighash:randomizedKey:)` → `zcashlc_voting_store_keystone_signature`
  - `getKeystoneSignatures(roundId:)` → `zcashlc_voting_get_keystone_signatures`
  - `clearRecoveryState(roundId:)` → `zcashlc_voting_clear_recovery_state`

  Share delegation tracking
  - `recordShareDelegation(roundId:bundleIndex:proposalId:shareIndex:sentToURLs:nullifier:submitAt:)` → `zcashlc_voting_record_share_delegation`
  - `getShareDelegations(roundId:)` → `zcashlc_voting_get_share_delegations`
  - `getUnconfirmedDelegations(roundId:)` → `zcashlc_voting_get_unconfirmed_delegations`
  - `markShareConfirmed(roundId:bundleIndex:proposalId:shareIndex:)` → `zcashlc_voting_mark_share_confirmed`
  - `addSentServers(roundId:bundleIndex:proposalId:shareIndex:newURLs:)` → `zcashlc_voting_add_sent_servers`

  Delegation workflow
  - `generateHotkey(seed:)` → `zcashlc_voting_generate_hotkey` (frees `FfiVotingHotkey` via `zcashlc_voting_free_hotkey`)
  - `setupBundles(roundId:notes:)` → `zcashlc_voting_setup_bundles` (frees `FfiBundleSetupResult` via `zcashlc_voting_free_bundle_setup_result`)
  - `getBundleCount(roundId:)` → `zcashlc_voting_get_bundle_count`
  - `buildPczt(_:)` → `zcashlc_voting_build_pczt` (takes `VotingBuildPcztParams`)
  - `storeTreeState(roundId:treeState:)` → `zcashlc_voting_store_tree_state`
  - `getDelegationSubmission(roundId:bundleIndex:senderSeed:networkId:accountIndex:)` → `zcashlc_voting_get_delegation_submission`
  - `getDelegationSubmission(roundId:bundleIndex:keystoneSig:sighash:)` → `zcashlc_voting_get_delegation_submission_with_keystone_sig`
  - `storeVanPosition(roundId:bundleIndex:position:)` → `zcashlc_voting_store_van_position`
  - `buildAndProveDelegation(roundId:bundleIndex:notes:hotkeyRawAddress:pirEndpoints:expectedSnapshotHeight:networkId:pirResolver:progress:)` (`async`, resolves the PIR snapshot endpoint, then runs proving on a detached `Task`) → `zcashlc_voting_build_and_prove_delegation` (with progress callback bridge)
- `Broadcaster` protocol — separates transaction creation from submission, enabling custom broadcast strategies (e.g. submitting to multiple lightwalletd servers in parallel).
  - `Broadcaster.createProposedTransactions(proposal:spendingKey:)` — creates transactions locally without broadcasting, returning `[ZcashTransaction.Overview]` with raw bytes.
  - `Broadcaster.createTransactionFromPCZT(pcztWithProofs:pcztWithSigs:)` — extracts and stores a transaction from PCZT data without submitting.
  - `Broadcaster.submit(_:to:)` — submits raw transaction bytes to a specific `LightWalletEndpoint`. Respects Tor configuration.
- `Synchronizer.broadcaster` property, also exposed through the closure and Combine synchronizer facades, to access the `Broadcaster` from SDK synchronizer instances.
- `libzcashlc` voting tree-sync FFI: `zcashlc_voting_sync_vote_tree`, `zcashlc_voting_generate_van_witness`, and `zcashlc_voting_reset_tree_client`. Operate on the existing `VotingDatabaseHandle`, which also carries a `zcash_voting::tree_sync::VoteTreeSync` constructed in `zcashlc_voting_db_open`.
- `libzcashlc` voting wallet-notes FFI: `zcashlc_voting_get_wallet_notes`. Loads unspent Orchard notes for a wallet account at a snapshot height and returns them as a JSON-encoded `Vec<NoteInfo>`, suitable as the `notes` input to `zcashlc_voting_precompute_delegation_pir`. `account_uuid` must be a non-null pointer to exactly 16 bytes; otherwise the call fails (returns null).
- `libzcashlc` voting key-utility FFI: `zcashlc_voting_extract_orchard_fvk_from_ufvk`. Decodes a UFVK string and returns the raw 96-byte Orchard FVK. Returns null on missing Orchard component, malformed UFVK, or invalid `network_id`.
- `libzcashlc` voting utility FFI: `zcashlc_voting_warm_proving_caches`, `zcashlc_voting_decompose_weight`, `zcashlc_voting_generate_delegation_inputs`, `zcashlc_voting_generate_delegation_inputs_with_fvk`, `zcashlc_voting_extract_pczt_sighash`, `zcashlc_voting_extract_spend_auth_sig`, `zcashlc_voting_extract_nc_root`, and `zcashlc_voting_verify_witness`. These cover voting proof setup, PCZT/signature extraction, note-commitment root extraction, and witness verification.
- `libzcashlc` voting witness FFI: `zcashlc_voting_generate_note_witnesses`. Generates Orchard Merkle inclusion witnesses for a bundle's notes anchored at the round's snapshot height. Adds `incrementalmerkletree 0.8` as a direct Rust dependency.
- `libzcashlc` voting round, recovery, and delegation workflow FFI: adds C-compatible return structs and free helpers, persisted round-state APIs, crash-recovery metadata helpers, share-delegation tracking, hotkey and bundle setup, delegation PCZT/proof generation, delegation submission payloads, and VAN position persistence.
- `libzcashlc` vote-casting FFI: encrypts vote shares, builds vote commitments and share payloads, marks submitted votes, and signs cast-vote transactions.

## Changed
- Bumped Rust dependencies to current crates.io releases (`zcash_address` 0.10→0.11, `zcash_client_backend` 0.21→0.22, `zcash_client_sqlite` 0.19→0.20, `zcash_primitives`/`zcash_proofs` 0.26→0.27, `zcash_protocol` 0.7→0.8, `zcash_transparent` 0.6→0.7, `sapling-crypto` 0.6→0.7, `orchard` 0.12→0.13, `pczt` 0.5→0.6) and removed the `[patch.crates-io]` git-rev overrides. No public Swift API changes.
- Pinned `orchard` to `=0.13.1` and enabled its `unstable-voting-circuits` feature, required transitively by `zcash_voting`. No public Swift API changes.
- `SDKSyncrhonizer.importAccount` extended with `birthday: BlockHeight?`. Leaving the default `nil` value sets the chain tip, otherwise given `birthday` height is used.
- Enabled the `client-tree-sync` feature on `zcash_voting`, required by the new voting tree-sync FFI listed above.
- Added `zcash_keys 0.13` (`orchard` feature) as a Rust dependency, used by the new voting wallet-notes, key-utility, and utility FFI to decode UFVKs and derive Orchard FVKs. No public Swift API changes.
- Bumped `zcash_voting` to `0.5.7` so `network_id` matches the SDK (`0` = testnet, `1` = mainnet) end-to-end for wallet-notes JSON consumed by delegation PIR, and submitted-vote marking fails when no persisted vote row matches. No public Swift API changes.

## Fixed
- `Transport became inactive` connectivity issue.
- `NIOHTTP2` connectivity issues. 

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3297500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3337500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3940000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/4000000.json
````

# 2.4.9 - 2026-04-04

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3285000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3295000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3920000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3930000.json
````

# 2.4.8 - 2026-03-25

## Fixed
- Networking connections are closed properly, resetting the state and letting the next re-run to properly initialize. This fixes the issues with restore after reset and also server switch issues. 

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3280000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3282500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3910000.json
````

# 2.4.7 - 2026-03-20

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3265000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3277500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3890000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3900000.json
````

# 2.4.6 - 2026-03-12

## Fixed
- `switchTo` server updates `TransactionEncoder`. It was missing and submission of the transactions went through the previous server instead of a current one. 

# 2.4.5 - 2026-03-06

## Fixed
- Fix for a long-standing note commitment tree corruption error.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3252500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3262500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3870000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3880000.json
````

# 2.4.4 - 2026-02-24

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3220000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3250000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3810000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3860000.json
````

# 2.4.3 - 2026-02-02

## Fixed
- LightWalletGRPCServiceOverTor.submit now throws ZcashError.serviceSubmitFailed instead of a generic error. This fix mirrors LightWalletGRPCService’s error reporting and resolves the discrepancy between the Tor and non-Tor submit APIs.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3172500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3217500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3740000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3800000.json
````

# 2.4.2 - 2025-12-16

## Added
- `SDKSynchronizer.deleteAccount(AccountUUID)`: Deletes the specified account, and all transactions that exclusively involve it, from the wallet database.

## Changed
- `downloadParamsIfnotPresent` now retries up to three times on sync pipeline failure.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3157500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3170000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3720000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3730000.json
````

# 2.4.1 - 2025-12-03

## Added
- Custom SQL functions to `Synchronizer.debugDatabase`:
  - `txid(Blob) -> String`: converts a transaction ID from its byte form to a user-facing string.
  - `memo(Blob?) -> String?`: prints the given blob as a string if it is a text memo, and as hex-encoded bytes otherwise.

- `SDKSynchronizer.estimateTimestamp(for height: Blockheight)`: Get an estimated timestamp for a given block height.

- `SDKSynchronizer.enhanceTransactionBy(txId)` Calls an enhance action for a given txId.

## Fixed
- The Sapling parameter files download logic replaces the files atomically rather than moving them into the final destination. This prevents errors caused by partially downloaded files.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3130000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3155000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3680000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3710000.json
````

# 2.4.0 - 2025-11-10

## Added
- `SDKSynchronizer.getSingleUseTransparentAddress` Get an ephemeral single use transparent address.
- `SDKSynchronizer.checkSingleUseTransparentAddresses` Checks to find any single-use ephemeral addresses exposed in the past day that have not yet received funds, excluding any whose next check time is in the future. This will then choose the address that is most overdue for checking, retrieve any UTXOs for that address over Tor, and add them to the wallet database. 
- `SDKSynchronizer.updateTransparentAddressTransactions` Finds all transactions associated with the given transparent address.
- `SDKSynchronizer.fetchUTXOsBy(address)` Checks to find any UTXOs associated with the given transparent address. This check will cover the block range starting at the exposure height for that address, if known, or otherwise at the birthday height of the specified account.

## Fixed
- [2.3.6 change] Transparent funds are now reported after `UpdateChainTipAction` is processed. Attempt to shield before this action has been failing otherwise. Update: the solution handled only cold start of a client, now it resets the logic with each stop() call of the SDK.
- Updated to zcash_client_sqlite-0.18.9 to fix problems in transparent UTXO selection for shielding, including incorrect handling of outputs received at ephemeral addresses and selection of dust transparent outputs for shielding.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3107500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3127500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3640000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3670000.json
````

# 2.3.7 - 2025-10-20

## Added
- New public API `func debugDatabase(sql: String) -> String` for querying the database from the client. Usa cautiously, ideally for debugging purposes only. A However note, the connection to the database is created in a read-only mode.

## Fixed
- Updated FFI 0.18.4 with fixes for the transaction states alongside changes in the enhancement logic for handling not found transactions.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3095000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3105000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3620000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3630000.json
````

# 2.3.6 - 2025-10-10

## Changed
- Transparent funds are now reported after `UpdateChainTipAction` is processed. Attempt to shield before this action has been failing otherwise. 

## Fixed
- FFI bumped to 0.18.3 with sqp fixes for balances.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3090000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3092500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3610000.json
````

# 2.3.5 - 2025-10-06

## Fixed
- Zero confirmation shielding error. With mempool detection a new scenario appeared - clients could make an attempt to shield while the transparents funds haven't been confirmed (it's associated receiving transaction). [2nd fix for this issue alongside 2.3.4]

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3082500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3087500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3600000.json
````

# 2.3.4 - 2025-09-29

## Fixed
- Zero confirmation shielding error. With mempool detection a new scenario appeared - clients could make an attempt to shield while the transparents funds haven't been confirmed (it's associated receiving transaction).

# 2.3.3 - 2025-09-28

## Added
- Mempool detection support: see
  `CompactBlockProcessor.{watchMempool,consumeMempoolStream,resolveMempools}`.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3052500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3080000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3570000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3590000.json
````

# 2.3.2 - 2025-09-03

## Fixed
- This release fixes a potential false-positive in the `expired_unmined` column of the `v_transactions` view.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3040000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3050000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3560000.json
````

# 2.3.1 - 2025-08-22

## Added
- `SDKSynchronizer.httpRequestOverTor(for request: URLRequest, retryLimit: UInt8)` New public API for http requests done via Tor.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3020000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3037500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3530000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3550000.json
````

# 2.3 - 2025-08-05

## Removed
- `latencyThresholdMillis` parameter was removed from `Synchronizer.evaluateBestOf()` method. The algorithm of servers evaluation was changed to always require `kServers` to be returned.

## Updated
- `Initializer.init(..., isTorEnabled: Bool, isExchangeRateEnabled: Bool)` The initializer has been updated to include flags that control Tor setup.

## Added
- `func tor(enabled: Bool)` A function that allows clients to configure Tor usage for lwd and http calls.
- `func exchangeRateOverTor(enabled: Bool)` A function that allows clients to configure Tor usage for exchange rate.
- `func isTorSuccessfullyInitialized() async -> Bool?` A function that returns the result of the TorClient initialization. A nil value indicates that initialization has not been initiated. True/false represents success or failure, respectively.
- `ZcashTransaction.Overview state` that holds information whether the transaction has been confirmed or expired or is still pending.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2962500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/3017500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3440000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3520000.json
````

# 2.2.17 - 2025-06-16

## Fixed
- FFI 0.17.0 introduces retry logic for Tor, significantly improving the reliability of currency conversion fetches.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2925000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2960000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3400000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3430000.json
````

# 2.2.16 - 2025-05-21

## Fixed
- BlockEnhancer has got stuck in a while loop due to a missing break (retry = false)

# 2.2.15 - 2025-05-15

## Added
- `SDKSynchronizer.getCustomUnifiedAddress`: Obtain a newly-generated Unified Address
  with the specified receiver types.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2907500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2922500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3380000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3390000.json
````

# 2.2.14 - 2025-04-30

## Fixed

### [#1482] Fix the wipe function
- An occasional error occurred after the wipe function was called due to a missing termination of the timer. The next trigger caused the compact block processor to run again, but without any database in place, resulting in a “no such table: accounts” error.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2902500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2905000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3370000.json
````

# 2.2.13 - 2025-04-25

## Changed
- The base sapling params download URL has been changed to `https://download.z.cash/downloads/`

# 2.2.12 - 2025-04-24

## Added
- `SDKSynchronizer.estimateBirthdayHeight(for date: Date)`: Get an estimated height for a given date, typically used for estimating birthday.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2877500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2900000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3330000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3360000.json
````

# 2.2.11 - 2025-04-03

## Fixed
- `transparent_gap_limit_handling` migration, whereby wallets having received transparent outputs at child indices below the index of the default address could cause the migration to fail.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2870000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2875000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3320000.json
````

# 2.2.10 - 2025-03-27

## Fixed
- Adopted `zcashlc_fix_witnesses` for the note commitment tree fix.
- Transparent gap limit handling. SDK can find all transparent funds and shield them. This has been tested to successfully recover Ledger funds.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2842500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2867500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3280000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3310000.json
````

# 2.2.9 - 2025-03-06

## Added
- `SDKSynchronizer.redactPCZTForSigner`: Decrease the size of a PCZT for sending to a signer.
- `SDKSynchronizer.PCZTRequiresSaplingProofs`: Check whether the Sapling parameters are required for a given PCZT.

## Updated
- Methods returning an array of `ZcashTransaction.Overview` try to evaluate transaction's missing blockTime. This typically applies to an expired transaction.  

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2782500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2840000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3180000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3270000.json
````

# 2.2.8 - 2025-01-10

## Added
- `SDKSynchronizer.listAccounts` Returns a list of the accounts in the wallet.
- `SDKSynchronizer.importAccount` Imports a new account for unified full viewing key.
- `SDKSynchronizer.createPCZTFromProposal` Creates a partially-created (unsigned without proofs) transaction from the given proposal.
- `SDKSynchronizer.addProofsToPCZT` Adds proofs to the given PCZT
- `SDKSynchronizer.createTransactionFromPCZT` Takes a PCZT that has been separately proven and signed, finalizes it, and stores it in the wallet. Internally, this logic also submits and checks the newly stored and encoded transaction.

## Changed
- `zcashlc_propose_transfer`, `zcashlc_propose_transfer_from_uri` and `zcashlc_propose_shielding` no longer accpt a `use_zip317_fees` parameter; ZIP 317 standard fees are now always used and are not configurable.
- The SDK no longer assumes a default account. All business logic with instances of Zip32AccountIndex(<index>) has been refactored.
- `SDKSynchronizer.getAccountBalance -> AccountBalance?` into `SDKSynchronizer.getAccountsBalances -> [AccountUUID: AccountBalance]`

## Removed
- `SDKSynchronizer.sendToAddress`, deprecated in 2.1
- `SDKSynchronizer.shieldFunds`, deprecated in 2.1

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2675000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2780000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3010000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3170000.json
````

# 2.2.7 - 2024-11-17

## Added
- `DerivationTool.deriveArbitraryWalletKey`
- `DerivationTool.deriveArbitraryAccountKey`
- `DerivationTool.deriveUnifiedAddressFrom(ufvk)`

# 2.2.6 - 2024-10-22

## Fixed
- This release fixes a bug in wallet reorg handling that could result in a crash
  under certain circumstances.

# 2.2.5 - 2024-10-10

## Fixed
- This release fixes a bug in scan progress calculation that could result in
  occasionally reporting scan progress values greater than 100%.

# 2.2.4 - 2024-10-07

## Fixed
- This release fixes a potential source of corruption in wallet note commitment
  trees related to incorrect handling of chain reorgs. It includes a database
  migration that will repair the corrupted database state of any wallet
  affected by this corner case.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2650000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2672500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2800000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/3000000.json
````

# 2.2.3 - 2024-09-17

## Changed

### [#1488] Resolve build issues with SQLight
- SQLight's `Expression` is no longer a unique identifier, namespace needed to be added as a prefix to it. Buildability solved with `SQLight.Expression` instead.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2637500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2647500.json
````

# 2.2.2 - 2024-09-06

## Added

### [#1466] Choose the best server by testing responses from multiple hosts
- Synchronizer's `evaluateBestOf(endpoints: [], ...) async -> [LightWalletEndpoint]` method takes a list of endpoints and evaluates top k best performant servers. 

- `TransactionEntity` extended to access `is_shielding` from the DB and provides the value to the clients. 

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2620000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2635000.json
````

# 2.2.1 - 2024-08-21

## Fixed
- This release fixes an error in database migration logic that could cause problems
  when upgrading certain wallets from versions in the 2.1.x range.

# 2.2.0 - 2024-08-20

## Added
- `Synchronizer.exchangeRateUSDStream: AnyPublisher<FiatCurrencyResult?, Never>`,
  which returns the currently-cached USD/ZEC exchange rate, or `nil` if it has not yet been
  fetched.
- `Synchronizer.refreshExchangeRateUSD()`, which refreshes the rate returned by
  `Synchronizer.exchangeRateUSDStream`. Prices are queried over Tor (to hide the wallet's
  IP address).

## Changed

### [#1475] Adopt transaction data requests
- The transaction history is now processed using `transaction data requests`, which are fetched every 1,000 blocks during longer syncs or with each sync loop when a new block is mined.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2562500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2617500.json
````

# 2.1.12 - 2024-07-04

## Fixed

### [#1462] Syncing is broken
The CompactBlockProcessor's state machine got stuck in some cases at the updateChainTip action.

# 2.1.11 - 2024-07-03

## Added

### [#452] TX Resubmission-the wallet has to periodically resubmit unmined transactions
The Compact block processor's state machine has been extended to check whether there are any unmined and unexpired transactions, and it attempts to resubmit such transactions every 5 minutes.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2542500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2560000.json
````

# 2.1.10 - 2024-06-14

## Fixed
- Further changes for compatibility with Xcode 15.3 and above. 

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2532500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2540000.json
````

# 2.1.9 - 2024-06-05

## Fixed
- Synchronizer's' `prepare()` method passes even if server is down and not providing chan tip. 

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2522500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2530000.json
````

# 2.1.8 - 2024-05-30

## Added
- New API `getMemos(for rawID: Data) -> [Memos]` to load memos for a certain transaction (ZcashTransaction.Overview) defined by its rawID. 

## Fixed
- Swiftlint issues have been addressed.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2475000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2520000.json
````

# 2.1.7 - 2024-05-16

## Changed
- `minimumShieldingConfirmations` set to 1 instead of 10. This should fasten the time it takes to swap transparent funds to shielded ones.

# 2.1.6 - 2024-05-15

## Fixed
- The backend method proposeShielding checks the pointer for a null value before attempting to construct the Data with it. Without this check, proposeShielding would crash when there were either zero funds to shield or when the amount was less than the threshold defined by the client.

# 2.1.5 - 2024-04-18

## Changed
- Updated to `zcash-light-client-ffi` version 0.8.0. This includes a migration to
  ensure that the default Unified Address for existing wallets contains an Orchard
  receiver.
- This release includes a workaround for build and deployment issues related to
  a bug in XCode 15.3.

# 2.1.4 - 2024-04-17

## Changed
- The database locking mechanism has been changed to use async/await concurrency approach - the DBActor.

## Fixed
- Call of wipe() resets local (in memory) values.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2450000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2472500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2780000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2790000.json
````

# 2.1.3 - 2024-03-28

## Fixed
- Orchard subtree roots are now fetched alongside Sapling subtree roots.

# 2.1.2 - 2024-03-27

## Fixed
- Bug in note selection when sending to a transparent recipient.

# 2.1.1 - 2024-03-27

## Fixed
- Bug in an SQL query that prevented shielding of transparent funds.

# 2.1.0 - 2024-03-26

### [#1379] Fulfill Payment from a valid ZIP-321 request
New API implemented that allows clients to use a ZIP-321 Payment URI to create transaction.
```
func fulfillPaymentURI(
        _ uri: String,
        spendingKey: UnifiedSpendingKey
    ) async throws -> ZcashTransaction.Overview
```

Possible errors:
- `ZcashError.rustProposeTransferFromURI`
- Other errors that `sentToAddress` can throw

## Removed

- `SDKSynchronizer.latestUTXOs`

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2430000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2447500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2750000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2770000.json
````

# 2.0.11 - 2024-03-08

## Changed
- Migrated to `zcash-light-client-ffi 0.6.0`.

### [#1186] Enable ZIP 317 fees
- The SDK now generates transactions using [ZIP 317](https://zips.z.cash/zip-0317) fees,
  instead of a fixed fee of 10,000 Zatoshi. Use `Proposal.totalFeeRequired` to check the
  total fee for a transfer before creating it.

## Added

### [#1204] Expose APIs for working with transaction proposals
New `Synchronizer` APIs that enable constructing a proposal for transferring or
shielding funds, and then creating transactions from a proposal. The intermediate
proposal can be used to determine the required fee, before committing to producing
transactions.

The old `Synchronizer.sendToAddress` and `Synchronizer.shieldFunds` APIs have been
deprecated, and will be removed in 2.1.0 (which will create multiple transactions
at once for some recipients).

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2402500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2427500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2690000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2740000.json
````

# 2.0.10 - 2024-02-12

## Added

### [#1153] Allow runtime switch of lightwalletd servers
New API implemented that allows clients to change the `mainnet` endpoint. Use `func switchTo(endpoint: LightWalletEndpoint) async throws`.
Possible errors:
- `ZcashError.synchronizerServerSwitch` will perform a check to ensure that it's possible to communicate with the specified lightwalletd server, which may result in an an error. If this check fails, the user should be prompted to check the address, port and verify that the `address:port` format is respected.
- Switching endpoints causes a call to `synchronizer.Start()`, which may throw a `ZcashError`.

## Changed

### [#1369] SynchronizerState refactor and balances cleanup
`SynchronizerState` cleaned up and changed to provide only `AccountBalance`. This struct holds `saplingBalance: PoolBalance` which represents shielded balance for both total and spendable. Also holds `unshielded: Zatoshi` which represents transparent balance.

## Removed

### [#1369] SynchronizerState refactor and balances cleanup
- `WalletBalance` has been removed from the SDK, replaced with `AccountBalance`.
- `getTransparentBalance(accountIndex: Int)`, use `getAccountBalance(accountIndex: Int = 0)` instead
- `getShieldedBalance(accountIndex: Int)`, use `getAccountBalance(accountIndex: Int = 0)` instead
- `getShieldedVerifiedBalance(accountIndex: Int)`, use `getAccountBalance(accountIndex: Int = 0)` instead

# 2.0.9 - 2024-01-31

## Changed

### [#1363] Account balances in the SynchronizerState
`shieldedBalance: WalletBalance` has been replaced with `accountBalances: AccountBalance`. `AccountBalance` provides the same values as `shieldedBalance` but adds up a pending changes. Under the hood this calls rust's `getWalletSummary` which improved also the syncing initial values of % and balances.

## Added

### [#1153] Allow runtime switch of lightwalletd servers
New API implemented that allows clients to change the `mainnet` endpoint. Use `func switchTo(endpoint: LightWalletEndpoint) async throws`.
Possible errors:
- `ZcashError.synchronizerServerSwitch`: endpoint fails, check the address, port and format address:port,
- Some `ZcashError` related to `synchronizer.Start()`: the switch calls `start()` at the end and that is the only throwing function except the validation.

# 2.0.8 - 2024-01-30

Adopt `zcash-light-client-ffi 0.5.1`. This fixes a serialization problem
broke shielding.

# 2.0.7 - 2024-01-29

## Added
- `Model.ScanSummary`
- `Model.WalletSummary.{PoolBalance, AccountBalance, WalletSummary}`

## Changed
- The `ZcashError` type has changed.
  - Added variant `rustGetWalletSummary`
  - Removed variants:
    - `rustGetVerifiedBalance` (expect `rustGetWalletSummary` instead)
    - `rustGetScanProgress` (expect `rustGetWalletSummary` instead)
    - `rustGetBalance` (expect `rustGetWalletSummary` instead)
- The performance of `getWalletSummary` and `scanBlocks` have been improved.

# 2.0.6 - 2024-01-28

## Changed

### [#1346] Troubleshooting synchronization
We focused on performance of the synchronization and found out a root cause in progress reporting. Simple change reduced the synchronization significantly by reporting less frequently. This affect the UX a bit because the % of the sync is updated only every 500 scanned blocks instead of every 100. Proper solution is going to be handled in #1353.

### [#1351] Recover from block stream issues
Async block stream grpc calls sometimes fail with unknown error 14, most of the times represented as `Transport became inactive` or `NIOHTTP2.StreamClosed`. Unless the service is truly down, these errors are usually false positive ones. The SDK was able to recover from this error with the next sync triggered but it takes 10-30s to happen. This delay is unnecessary so we made 2 changes. When these errors are caught the next sync is triggered immediately (at most 3 times) + the error state is not passed to the clients.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2332500.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2382500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2640000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2690000.json
````

# 2.0.5 - 2023-12-15

## Added

### [#1336] Tweaks for sdk metrics
Shielded verified and total balances are logged for every sync of `SDKMetrics`.

## Checkpoints

Mainnet
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2330000.json

Testnet
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2630000.json

# 2.0.4 - 2023-12-12

## Changed
The `SDKMetrics` logs data using os_log. The public API `enableMetrics()` and `disableMetrics()` no longer exist. All metrics are automatically logged for every sync run. Extraction of the metrics is up to the client/dev - done by using `OSLogStore`.

## Added

### [#1325] Log metrics
The sync process is measured and detailed metrics are logged for every sync run. The data are logged using os_log so any client can export it. Verbose logs are under `sdkLogs_default` category, `default` level. Sync specific logs use `error` level.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2270000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2327500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2560000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2620000.json
````

# 2.0.3 - 2023-10-20

## Fixed

### [#1308] Enhancing seems to not process all ranges
The enhancing of the transactions now processes all the blocks suggested by scan ranges. The issue was that when new scan ranges were suggested the value that drives the enhancing range computation wasn't reset, so when higher ranges were processed, the lower ranges were skipped. This fix ensures all transaction data are properly set, as well as fixing eventStream `.foundTransaction` reporting.

### Fix incorrect note deduplication in v_transactions (librustzcash)
This is a fix in the rust layer. The amount sent in the transaction was incorrectly reported even though the actual amount was sent properly. Now clients should see the amount they expect to see in the UI.

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2250000.json
...
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2267500.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2540000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2550000.json
````

# 2.0.2 - 2023-10-12

## Changed

### [#1303] Don't invalidate the timer with the error
The SDK has some simple logic of retrying when some erros occurs. There were 5 attempts of retry until the SDK stopped the synchronization process completely. (The timer is not restarted after those). That approach led to some annoying UX issue of manually starting the SDKSynchronizer from the client, shifting the responsibility to the devs/clients. This has been changed, the SDK never stops the timer unless `synchronizer.stop()` is called.

## Fixed

### [#1301] foundTransactions don't emit after rewind
The `.foundTransactions` observed on eventStream worked well during the sync until the rewind was called. That API missed reset of the ActionContext in the CompactBlockProcesser and that led to never observing the same transactions again. This ticket fixed the problem, reset is called in the rewind and new sync passes the transactions to the stream.

# 2.0.1 - 2023-10-03

## Changed

### [#1294] Remove all uses of the incorrect 1000-ZAT fee
The 1000 Zatoshi fee proposed in ZIP-313 is deprecated now and so the minimum is 10k Zatoshi, defined in ZIP-317.
The SDK has been cleaned up from deprecated fee but note, real fee is handled in a rust layer.
The public API `NetworkConstants.defaultFee(for: BlockHeight)` has been refactored to `NetworkConstants.defaultFee()`.

# 2.0.0 - 2023-09-25

## Notable Changes

This release updates `ZcashLightClientKit` to implement the Spend-Before-Sync fast
synchronization algorithm.

## Changed

Updated dependencies:
- `zcash-light-client-ffi 0.4.0`

`CompactBlockProcessor` now processes compact blocks from the lightwalletd server with Spend-before-Sync algorithm (i.e. non-linear order). This feature shortens the time after which a wallet's spendable balance can be used.

### [#1196] Check logging level priorities
The levels for logging have been updated according to Log Levels in Swift. (https://www.swift.org/server/guides/libraries/log-levels.html).
There's one naming difference, instead of `notice` we use `event`. So the order is debug, info, event, warning, error.

### [#1111] Change how the sync progress is stored inside the SDK

`Initializer` has now a new parameter called `generalStorageURL`. This URL is the location of the directory
where the SDK can store any information it needs. A directory doesn't have to exist. But the SDK must
be able to write to this location after it creates this directory. It is suggested that this directory is
a subdirectory of the `Documents` directory. If this information is stored in `Documents` then the
system itself won't remove these data.

Synchronizer's prepare(...) public API changed: `viewingKeys:
[UnifiedFullViewingKey]` has been removed and `for walletMode: WalletInitMode`
added. `WalletInitMode` is an enum with 3 cases: .newWallet, .restoreWallet and
.existingWallet. Use `.newWallet` when preparing the SDKSynchronizer for a
brand new wallet that has been generated. Use `.restoreWallet` when wallet is
about to be restored from a seed and `.existingWallet` for all other scenarios.

## Removed

### [#1181] Correct computation of progress for Spend before Sync
`latestScannedHeight` and `latestScannedTime` have been removed from `SynchronizerState`. With multiple algorithms
of syncing the amount of data provided is reduced so it's consistent. Spend before Sync is done in non-linear order
so both Height and Time don't make sense anymore.

### [#1230] Remove linear sync from the SDK

- `latestScannedHeight` and `latestScannedTime` have been removed from the
  SynchronizerState.
- The concept of pending transaction has changed: `func allPendingTransactions()`
  is no longer available. Use `public func allTransactions()` instead.

# 0.22.0-beta

## Checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2057500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2060000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2062500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2065000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2067500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2070000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2072500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2075000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2077500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2080000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2082500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2085000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2087500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2090000.json
````

Testnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2320000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2330000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2340000.json
````

## Fixed

- [#1037] Empty string memo throws `ZcashError.memoTextInputEndsWithNullBytes`
- [#1016] Rebuild download stream periodically while downloading
This fixes a memory consumption issue coming from GRPC-Swift.
- [#1019] Memo has trailing garbled text

### [#1111] Change how the sync progress is stored inside the SDK

`Initializer` has now a new parameter called `generalStorageURL`. This URL is the location of the directory
where the SDK can store any information it needs. A directory doesn't have to exist. But the SDK must
be able to write to this location after it creates this directory. It is suggested that this directory is
a subdirectory of the `Documents` directory. If this information is stored in `Documents` then the
system itself won't remove these data.

### [#1019] Memo has trailing garbled text

Changes the way unpadded bytes are turned into a UTF-8 Swift String
without using cString assuming APIs that would overflow memory and
add garbled trailing bytes.

- [#781] This fixes test `testMaxAmountMinusOneSend` by creating two separate tests:
  - testMaxAmountMinusOneSendFails
  - testMaxAmountSend

Also includes new functionality that tracks sent transactions so
that users can be notified specifically when they are mined and uses "idea B" of
issue #1033.

closes #1033
closes #781

### [#1001] Remove PendingDb in favor of `v_transactions` and `v_tx_output` Views

## Changed

- `WalletTransactionEncoder` now uses a `LightWalletService` to submit the
encoded transactions.

- Functions returning or receiving `ZcashTransaction.Sent` or `ZcashTransaction.Received` now
will be simplified by returning `ZcashTransaction.Overview` or be replaced by their Overview
counterparts

## Added

- `ZcashTransaction.Overview` can be checked for "pending-ness" by calling`.isPending(latestHeight:)` latest height must be provided so that minedHeight
  can be compared with the lastest and the `defaultStaleTolerance` constant.

- `TransactionRecipient` is now a public type.

- `ZcashTransaction.Output` can be queried to know the inner details of a
  `ZcashTransaction.Overview`. It will return an array with all the tracked
  outputs for that transaction so that they can be shown to users who request them

- `ZcashTransaction.Overview.State` is introduced to represent `confirmed`,
  `pending` or `expired` states. This State is relative to the current height
  of the chain that is passed to the function `getState(for currentHeight: BlockHeight)`.

State should be a transient value and it's not adviced to store it unless
transactions have stale values such as `confirmed` or `expired`.

### Synchronizer Changes

- `public func getTransactionOutputs(transaction) async -> [ZcashTransaction.Output]` is added to
get the outputs related to the given transaction. You can use this to know every detail of the
transaction Overview and show it in a more fine-grained UI.

- `TransactionRecipient` is returned on `getRecipients(for:)`.

## Renamed

- `AccountEntity` called `Account` is now `DbAccount`

## Removed

- `ZcashTransaction.Received` and `ZcashTransaction.Sent` are removed
  and replaced by `Overview` since the notion of Sent and received is
  not entirely applicable to Zcash transactions where value can be
  sent and received at the same time. Transactions with negative value
  will be considered as "sent" but that won't be enforced with a type
  anymore
- `cancelSpend()`: support for cancel spend was removed since its
  completion was not guaranteed
- `PendingTransactionEntity` and all of its related components.
  Pending items are still tracked and visualized by the existing APIs
  but they are retrieved from the `TransactionRepository` instead by
  returning `ZcashTransaction.Overview` instead.
- `pendingDbURL` is removed from every place it was required. Its
  deletion is responsibility of wallet developers.
- `ClearedTransactions` are now just `transactions`.`MigrationManager`
  is deleted. Now all migrations are in charge of the rust welding layer.
- `PendingTransactionDao.swift` is removed.
- `PendingTransactionRepository` protocol is removed.
- `TransactionManagerError`
- `PersistentTransactionManager`
- `OutboundTransactionManager` is deleted and replaced by `TransactionEncoder`
  which now incorporates `submit(encoded:)` functionality
- `DatabaseMigrationManager` is remove since it's no longer needed all Database
  migrations shall be hanlded by the rust layer.
- `ZcashSDK.defaultPendingDbName` along with any sibling members
- `TransactionRepository`
    - `findMemos(for receivedTransaction: ZcashTransaction.Received)`
    - `findMemos(for sentTransaction: ZcashTransaction.Sent)`

### [#1013] Enable more granular control over logging behavior

Now the SDK allows for more fine-tuning of its logging behavior. The `LoggingPolicy` enum
provides for three options: `.default(OSLogger.LogLevel)` wherein the SDK will use its own logger, with the option
to customize the log level by passing an `OSLogger.LogLevel` to the enum case.
`custom` allows one to pass a custom `Logger` implementation for completely customized logging.
Lastly, `noLogging` disables logging entirely.

To utilize this new configuration option, pass a `loggingPolicy` into the `Initializer`. If unspecified, the SDK
will utilize an internal `Logger` implementation with an `OSLogger.LogLevel` of `.debug`

### [#442] Implement parallel downloading and scanning

The SDK now parallelizes the download and scanning of blocks. If the network connection of the client device is fast enough then the scanning
process doesn't have to wait for blocks to be downloaded. This makes the whole sync process faster.

`Synchronizer.stop()` method is not async anymore.

### [#361] Redesign errors inside the SDK

Now the SDK uses only one error type - `ZcashError`. Each method that throws now throws only `ZcashError`.
Each publisher (or stream) that can emit error now emitts only `ZcashError`.

Each symbol in `ZcashError` enum represents one error. Each error is used only in one place
inside the SDK. Each error has assigned unique error code (`ZcashErrorCode`) which can be used in logs.

# 0.21.0-beta

## Checkpoints

Mainnet:

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2032500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2035000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2037500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2040000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2042500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2045000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2047500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2050000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2052500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2055000.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2290000.json
````

### [#969] Clear cache on error to avoid discontinuities when verifying
This change drops the file-system cache whenever an error occurs when storing blocks
so that there is not a discontinuity in the cached block range that could cause a
discontinuity error on libzcashlc when calling `scan_blocks`. This will have a setback of
at most 100 blocks that would have to be re-downloaded when resuming sync.

### [#959] and [#914] Value of outbound transactions does not match user intended tx input

This change switches to a new (future) version of the rust crates that will get
rid of the sent and received transactions Views in favor of a v_transaction
view that will do better accounting of outgoing and incoming funds.
Additionally it will support an outputs view for seeing the inner details of
transactions enabling the SDKs tell the users the precise movement of value
that a tx causes in its multiple possible ways according to the protocol.

the v_tx_outputs view is not yet implemented.

Sent and Received transaction sub-types are kept for compatibility purposes but
they are generated from Overviews instead of queried from a specific view.

In the transaction Overview the value represents the whole value transfer for
the transaction from the point of view of a given account including fees. This
means that the value for a single transaction Overview struct represents the
addition or subtraction of ZEC value to the account's balance.

Future updates will give clients the possibility to drill into the inner
workings of those value changes in a per-output basis for each transaction.

Also, the field pending_unmined field was added to v_transactions so that
wallets can query DataDb for pending but yet unmined txs

This will prepare the field for removing the notion of a "PendingDb" and its nuances.

### [#888] Updates to layer between Swift and Rust

This is mostly internal change. But it also touches the public API.

`KeyDeriving` protocol is changed. And therefore `DerivationTool` is changed. `deriveUnifiedSpendingKey(seed:accountIndex:)` and
`deriveUnifiedFullViewingKey(from:)` methods are now async. `DerivationTool` offers alternatives for these methods. Alternatives are using either
closures or Combine.

### [#469] ZcashRustBackendWelding to Async

This is mostly internal change. But it also touches the public API.

These methods previously returned Optional and now those methods return non-optional value and those methods can an throw error:
- `getSaplingAddress(accountIndex: Int) async throws -> SaplingAddress`
- `func getUnifiedAddress(accountIndex: Int) async throws -> UnifiedAddress`
- `func getTransparentAddress(accountIndex: Int) async throws -> TransparentAddress`

These methods are now async:
- `func getShieldedBalance(accountIndex: Int) async throws -> Zatoshi`
- `func getShieldedVerifiedBalance(accountIndex: Int) async throws -> Zatoshi`

`Initializer` no longer have methods to get balance. Use `SDKSynchronizer` (or it's alternative APIs) to get balance.

# 0.20.0-beta

## Checkpoints:

Mainnet:

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2012500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2015000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2017500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2020000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2022500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2025000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2027500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2030000.json
````

Testnet:

````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2260000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2270000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2280000.json
````

## Deprecations made effective:

Synchronizer:
- `func getShieldedBalance(accountIndex: Int) -> Int64`
- `func getShieldedVerifiedBalance(accountIndex: Int) -> Int64`
  use the API retuning Zatoshi instead. If needed `zatoshi.amount` would return an
  Int64 value.

Initializer:
- `func getBalance(account index: Int = 0) -> Int64`
  use the API retuning Zatoshi instead. If needed `zatoshi.amount` would return an
  Int64 value.
- `func getVerifiedBalance(account index: Int = 0) -> Int64`
  use the API retuning Zatoshi instead. If needed `zatoshi.amount` would return an
  Int64 value.

ZcashSDK.NetworkConstants:
- `func defaultFee(for height: BlockHeight) -> Int64`
  use the API retuning Zatoshi instead. If needed `zatoshi.amount` would return an
  Int64 value.

ZcashRustBackendWelding:
- `func getReceivedMemoAsUTF8(dbData:idNote:networkType:) -> String?`
  Use `getReceivedMemo(dbData:idNote:networkType)` instead
- `func getSentMemoAsUTF8(dbData:idNote:networkType:) -> String?`
  Use `getSentMemo(dbData:idNote:networkType)` instead

## Changed

### [#209] Support Initializer Aliases

Added `ZcashSynchronizerAlias` enum which is used to identify an instance of the `SDKSynchronizer`. All the paths
to all resources (databases, filesystem block storage...) are updated automatically inside the SDK according to the
alias. So it's safe to create multiple instances of the `SDKSynchronizer`. Each instance must have unique Alias. If
the `default` alias is used then the SDK works the same as before this change was introduced.

The SDK now also checks which aliases are used and it prevents situations when two instances of the `SDKSynchronizer`
has the same alias. Methods `prepare()` and `wipe()` do checks for used alias. And those methods fail
with `InitializerError.aliasAlreadyInUse` if the alias is already used.

If the alias check fails in the `prepare()` method then the status of the `SDKSynchronizer` isn't switched from `unprepared`.
These methods newly throw `SynchronizerError.notPrepared` error when the status is `unprepared`:
- `sendToAddress(spendingKey:zatoshi:toAddress:memo:) async throws -> PendingTransactionEntity`
- `shieldFundsspendingKey:memo:shieldingThreshold:) async throws -> PendingTransactionEntity`
- `latestUTXOs(address:) async throws -> [UnspentTransactionOutputEntity]`
- `refreshUTXOs(address:from:) async throws -> RefreshedUTXOs`
- `rewind(policy:) -> AnyPublisher<Void, Error>`

Provided file URLs to resources (databases, filesystem block storage...) are now parsed inside the SDK and updated
according to the alias. If some error during this happens then `SDKSynchronzer.prepare()` method throws
`InitializerError.cantUpdateURLWithAlias` error.

### [#831] Add support for alternative APIs

There are two new protocols (`ClosureSynchronizer` and `CombineSynchronizer`). And there are two new
objects which conform to respective protocols (`ClosureSDKSynchronizer` and `CombineSDKSynchronizer`). These
new objects offer alternative API for the `SDKSynchronizer`. Now the client app can choose which technology
it wants to use to communicate with Zcash SDK and it isn't forced to use async.

These methods in the `SDKSynchronizer` are now async:
- `prepare(with:viewingKeys:walletBirthday:)`
- `start(retry:)`
- `stop()`
- `cancelSpend(transaction:)`
- All the variants of the `getMemos(for:)` method.
- All the variants fo the `getRecipients(for:)` method.
- `allConfirmedTransactions(from:limit:)`

These properties in the `SDKSynchronizer` are now async:
- `pendingTransactions`
- `clearedTransactions`
- `sentTransactions`
- `receivedTransactions`

Non async `SDKsynchronizer.latestHeight(result:)` were moved to `ClosureSDKSynchronizer`.

### [#724] Switch from event based notifications to state based notifications

The `SDKSynchronizer` no longer uses `NotificationCenter` to send notifications.
Notifications are replaced with `Combine` publishers. Check the migrating document and
documentation in the code to get more information.

### [#826] Change how the SDK is initialized

- `viewingKeys` and `walletBirthday` are removed from `Initializer` constuctor. These parameters moved to
  `SDKSynchronizer.prepare` function.
- Constructor of the `SDKSynchronizer` no longer throws exception.
- Any value emitted from `lastState` stream before `SDKSynchronizer.prepare` is called has `latestScannedHeight` set to 0.
- `Initializer.initialize` function isn't public anymore. To initialize SDK call `SDKSynchronizer.prepare` instead.

# 0.19.1-beta

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2002500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2005000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2007500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2010000.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2250000.json
````

## Fixed

### [#821] `failedToWriteMetadata` at sync startup

No public API changes.

Adds `func shouldClearBlockCacheAndUpdateInternalState() -> BlockHeight?` to `SyncRanges`
so that the compact block processor can advert internal states that are not consistent and
recover from such state.

For concrete examples check out the tests in:
`Tests/NetworkTests/CompactBlockProcessorTests.swift`

## Deleted
Removed linter binary from repository

# 0.19.0-beta

### [#816] Improve how rewind call can be used

`SDKSynchronizer.rewind(policy:)` function can be now called anytime. It returns `AnyPublisher` which
completes or fails when the rewind is done. For more details read the documentation for this method
in the code.

### [#801] Improve how wipe call can be used

`SDKSynchronizer.wipe()` function can be now called anytime. It returns `AnyPublisher` which
completes or fails when the wipe is done. For more details read the documentation for this method
in the code.

### [#793] Send synchronizerStopped notification only when sync process stops

`synchronizerStopped` notification is now sent after the sync process stops. It's
not sent right when `stop()` method is called.

### [#795] Include sapling-spend file into bundle for tests

This is only an internal change and doesn't change the behavior of the SDK. `Initializer`'s
constructor has a new parameter `saplingParamsSourceURL`. Use `SaplingParamsSourceURL.default`
value for this parameter.

### [#764] Refactor communication between components inside th SDK

This is mostly an internal change. A consequence of this change is that all the notifications
delivered via `NotificationCenter` with the prefix `blockProcessor` are now gone. If affected
notifications were used in your code use notifications with the prefix `synchronizer` now.
These notifications are defined in `SDKSynchronizer.swift`.

### [#759] Remove Jazz-generated HTML docs

We remove these documents since they are outdated and we rely on the docs in the code itself.

### [#726] Modularize GRPC layer

This is mostly internal change. `LightWalletService` is no longer public. If it
is used in your code replace it by using `SDKSynchronizer` API.

### [#770] Update GRPC swift library
This updates to GRPC-Swift 1.14.0.

## Checkpoints added:

Mainnet:
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1965000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1967500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1970000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1972500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1975000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1977500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1980000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1982500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1985000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1987500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1990000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1992500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1995000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1997500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/2000000.json
````

Testnet:
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2210000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2220000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2230000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2240000.json
````
## File system backed block cache

File system based block cache. Compact blocks will now be stored
on the file system. Caller must provide a `URL` pointing to the
filesystem root directory where the fsBlock cache is. this directory
is expected to contain a `/blocks` sub-directory with the blocks stored
in the convened filename format `{height}-{hash}-compactblock`. This directory
must be granted both read and write permissions.

the file system cache will have a "bookkeeping" database that the rust
welding layer will use to know the state of the cache and locate the
cached compact blocks. This directory can be deleted provided that the
Compactblock processor or Synchronizer are not running. Upon deletion
caller is responsible for initializing these objects for the cache to
be created.

Implementation notes: Users of the SDK will know the path they will
provide but must assume no behavior whatsoever or rely on the cached
information in any way, since it is an internal state of the SDK.
Maintainers might provide no support for problems related to speculative
use of the file system cache. If you consider your application needs any
other information than the one available through public APIs, please
file the corresponding feature request.

### Added

- `Synchronizer.shieldFunds(spendingKey:memo:shieldingThreshold)` shieldingThreshold
was added allowing wallets to manage their own shielding policies.

### Removed
- `InitializerError.cacheDbMigrationFailed`

### Deprecations
CacheDb references that were deprecated instead of **deleted** are pointing out
that they should be useful for you to migrate from using cacheDb.

- `ResourceProvider.cacheDbURL` deprecated but left for one release cycle for clients
to move away from cacheDb.

- `NetworkConstants.defaultCacheDbName` deprecated but left for one release cycle for clients
to move away from cacheDb.

## Other Issues Fixed by this PR:

### [#587] ShieldFundsTests:
 - https://github.com/zcash/ZcashLightClientKit/issues/720
 - https://github.com/zcash/ZcashLightClientKit/issues/587
 - https://github.com/zcash/ZcashLightClientKit/issues/667

### [#443] Delete blocks from cache after processing them
    Closes https://github.com/zcash/ZcashLightClientKit/issues/443
### [#754] adopt name change in libzashlc package that fixes a deprecation in SPM
    Closes https://github.com/zcash/ZcashLightClientKit/issues/754

# 0.18.1-beta
### [#767] implement getRecipients() for Synchronizer.

This implements `getRecipients()` function which retrieves the possible
recipients from a sent transaction. These can either be addresses or
internal accounts depending on the transaction being a shielding tx
or a regular outgoing transaction.

Other changes:
- Fix version of zcash-light-client-ffi to 0.1.1
- Enhance error reporting on a test make Mock comply with protocol

# 0.18.0-beta

## Farewell Cocoapods.
### [#612] Remove Support for Cocoapods (#706)

It wouldn't have been possible to release an SDK without you, pal.

We are moving away from Cocoapods since our main dependencies, SwiftGRPC
and SWIFT-NIO are. We don't have much of a choice.

We've been communicating this for a long time. Although, if you really need Cocoapods,
please let us know by opening an issue in our repo and we'll talk about it.

### Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1937500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1940000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1942500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1945000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1947500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1950000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1952500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1955000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1957500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1960000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1962500.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2180000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2190000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2200000.json
````

## Bugfixes

### [#645] Default rewind after ReOrg is 20 blocks when it should be 10
This fixes an issue where the default reorg was 20 blocks rewind instead of 10. The
reorg count was incremented before calling the rewind height computing function.

## Use Librustzcash database views to query and represent transactions

### [#556] Change data structures which represent transactions.

These data types are gone: `Transaction`, `TransactionEntity`, `ConfirmedTransaction`,
`ConfirmedTransactionEntity`. And these data types were added: `ZcashTransaction.Overview`,
`ZcashTransaction.Received`, `ZcashTransaction.Sent`.

New data structures are very similar to the old ones. Although there many breaking changes.
The APIs of the `SDKSynchronizer` remain unchanged in their behavior. They return different
data types. **When adopting this change, you should check which data types are used by methods
of the `SDKSynchronizer` in your code and change them accordingly.**

New transaction structures no longer have a `memo` property. This responds to the fact that
Zcash transactions can have either none or multiple memos. To get memos for the transaction
the `SDKSynchronizer` has now new methods to fetch those:
- `func getMemos(for transaction: ZcashTransaction.Overview) throws -> [Memo]`,
- `func getMemos(for receivedTransaction: ZcashTransaction.Received) throws -> [Memo]`
- `func getMemos(for sentTransaction: ZcashTransaction.Sent) throws -> [Memo]`

## CompactBlockProcessor is now internal
### [#671] Make CompactBlockProcessor Internal.

The CompactBlockProcessor is no longer a public class/API. Any direct access will
end up as a compiler error. Recommended way how to handle things is via `SDKSynchronizer`
from now on. The Demo app has been updated accordingly as well.

## We've changed how we download and scan blocks. Status reporting has changed.

### [#657] Change how blocks are downloaded and scanned.

In previous versions, the SDK first downloaded all the blocks and then it
scanned all the blocks. This approach requires a lot of disk space. The SDK now
behaves differently. It downloads a batch of blocks (100 by default), scans those, and
removes those blocks from the disk. And repeats this until all the blocks are processed.

`SyncStatus` was changed. `.downloading`, `.validating`, and `.scanning` symbols
were removed. And the `.scanning` symbol was added. The removed phases of the sync
process are now reported as one phase.

Notifications were also changed similarly. These notifications were
removed: `SDKSynchronizerDownloading`, `SDKSyncronizerValidating`, and `SDKSyncronizerScanning`.
And the `SDKSynchronizerSyncing` notification was added. The added notification replaces
the removed notifications.

## New Wipe Method to delete wallet information. Use with care.

### [#677] Add support for wallet wipe into SDK. Add new method `Synchronizer.wipe()`.

## Benchmarking APIs: A primer

### [#663] Foundations for the benchmarking/performance testing in the SDK.

This change presents 2 building blocks for the future automated tests, consisting
of a new SDKMetrics interface to control flow of the data in the SDK and
new performance (unit) test measuring synchronization of 100 mainnet blocks.

# 0.17.6-beta

### [#756] 0.17.5-beta updates to libzcashlc 0.2.0 when it shouldn't

Updated checkpoints to the ones present in 0.18.0-beta

# 0.17.5-beta

Update checkpoints

Mainnet

````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1912500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1915000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1917500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1920000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1922500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1925000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1927500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1930000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1932500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1935000.json
````

Tesnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2150000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2160000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2170000.json
````

# 0.17.4-beta

### [#665] Fix testShieldFunds() `get_transparent_balance` error
updates `libzcashlc` to `0.1.1` to fix an error where getting a
transparent balance on an empty database would fail.

# 0.17.3-beta

### [#646] SDK sync process resumes to previously saved block height
This change adds an internal storage test on UserDefaults that tells the
SDK where sync was left off when cancelled whatever the reason for it
to restart on a later attempt. This fixes some issues around syncing
long block ranges in several attempts not enhancing the right transactions
because the enhancing phase would only consider the last range scanned.
This only fixes the situation where rewinding the SDK would cause the
whole database to be cleared instead and syncing to be restarted from
scratch (issue [#660]).

- commit `3b7202c` Fix `testShieldFunds()` dataset loading issue. (#659)

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1897500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1900000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1902500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1905000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1907500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1910000.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2140000.json
````

New Checkpoint for `testShieldFunds()`
```
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1631000.json
```

# 0.17.2-beta

- [#660] Fix the situation when any rewind causes full rescan

# 0.17.1-beta

- [#651] Change the rewind behavior. Now if the rewind is used while the sync process is in progress then an exception is thrown.
- [#616] Download Stream generates too many updates on the main thread
  **WARNING**: Notifications from SDK are no longer delivered on main thread.
- [#585] Fix RewindRescanTests (#656)
- Cleanup warnings (#655)
- [#637] Make sapling parameter download part of processing blocks (#650)
- [#631] Verify SHA1 correctness of Sapling files after downloading (#643)
- Add benchmarking info to SyncBlocksViewController (#649)
- [#639] Provide an API to estimate TextMemo length limit correctly (#640)
- [#597] Bump up SQLite Swift to 0.14.1 (#638)
- [#488] Delete cache db when sync ends

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1882500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1885000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1887500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1890000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1892500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1895000.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2120000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2130000.json
````

# 0.17.0-beta

- [#321] Validate UA
- [#384] Adopt Type Safe Memos in the FFI and SDK
- [#355] Update lib.rs to lastest librustzcash master
- [#373] Demo App shows ZEC balances in scientific notation
- [#380] One of the initAccountsTable() is dead code (except for tests)
- [#374] XCTest don't load Resources from the module's bundle
- [#375] User can't go twice in a row to SendFundsViewController
- [#490] Rebase long dated PRs on top of the feature branches
- [#510] Change references of Shielded address to Sapling Address
- [#511] Derivation functions should only return a single resul
- [#512] Remove derivation of t-address from pubkey
- [#520] Use UA Test Vector for Recipient Test
- [#544] Change Demo App to use USK and new rolling addresses
- [#602] Improve error logging for InitializerError and RustWeldingError
- [#579] Fix database lock
- [#595] Update Travis to use Xcode 14
- [#592] Fix various tests and deleted some that are not useful anymore
- [#523] Make a CompactBlockProcessor an Actor
- [#593] Fix testSmallDownloadAsync test
- [#577] Fix: reduce batch size when reaching increased load part of the chain
- [#575] make Memo and MemoBytes parameters nullable so they can be omitted  when sending to transparent receivers.
- commit `1979e41` Fix pre populated Db to have transactions from darksidewalletd seed
- commit `a483537` Ensure that the persisted test database has had migrations applied.
- commit `1273d30` Clarify & make regular how migrations are applied.
- commit `78856c6` Fix: successive launches of the application fail because the closed range of the migrations to apply would be invalid (lower range > that upper range)
- commit `7847a71` Fix incorrect encoding of optional strings in PendingTransaction.
- commit `789cf01` Add Fee field to Transaction, ConfirmedTransaction, ReceivedTransactions and Pen dingTransactions. Update Notes DAOs with new fields
- commit `849083f` Fix UInt32 conversions to SQL in PendingTransactionDao
- commit `fae15ce` Fix sent_notes.to_address column reference.
- commit `23f1f5d` Merge pull request #562 from zcash/fix_UnifiedTypecodesTests
- commit `30a9c06` Replace `db.run` with `db.execute` to fix migration issues
- commit `0fbf90d` Add migration to re-create pending_transactions table with nullable columns.
- commit `36932a2` Use PendingTransactionEntity.internalAccount for shielding.
- commit `f5d7aa0` Modify PendingTransactionEntity to be able to represent internal shielding tx.
- [#561] Fix unified typecodes tests
- [#530] Implement ability to extract available typecodes from UA

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1872500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1875000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1877500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1880000.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2110000.json
````

# 0.17.0-beta.rc1

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1852500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1855000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1857500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1860000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1862500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1865000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1867500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1870000.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2020000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2030000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2040000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2050000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2060000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2070000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2080000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2090000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2100000.json
````

# 0.17.0-alpha.5

- update to libzcashlc 0.1.0-beta.3. This fixes an issue spending change notes

# 0.17.0-alpha.4

- update to libzcashlc 0.1.0-beta.2

# 0.17.0-alpha.3

- [#602] Improve error logging for InitializerError and RustWeldingError

# 0.17.0-alpha.2

- [#579] Fix database lock
- [#592] Fix various tests and deleted some that are not useful anymore
- [#581] getTransparentBalanceForAccount error not handled

# 0.17.0-alpha.1

See MIGRATING.md

# 0.16-13-beta

- [#597] SDK does not build with SQLite 0.14

# 0.16.12-beta

## Checkpoints added:

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1832500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1835000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1837500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1840000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1842500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1845000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1847500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1850000.json
````

# 0.16.11-beta

## Checkpoints added:

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1812500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1815000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1817500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1820000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1822500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1825000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1827500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1830000.json
````

# 0.16.10-beta

- [#532] [0.16.x-beta] Download does not stop correctly

  Issue Reported:

  When the synchronizer is stopped, the processor does not cancel
  the download correctly. Then when attempting to resume sync, the
  synchronizer is not on `.stopped` and can't be resumed

  this doesn't appear to happen in `master` branch that uses
  structured concurrency for operations.

  Fix:

  This commit makes sure that the download streamer checks cancelation
  before processing any block, or getting called back to report progress

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1807500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1810000.json
````

# 0.16.9-beta

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1787500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1790000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1792500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1795000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1797500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1800000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1802500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1805000.json
````

# 0.16.8-beta

## Checkpoints added

Mainnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1775000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1777500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1780000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1782500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1785000.json
````

Testnet
````
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2000000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/2010000.json
````

# 0.16.7-beta

- [#455] revert queue priority downgrade changes from [#435] (#456)
  This reverts queue priority changes from commit `a5d0e447748257d2af5c9101391dd05a5ce929a2` since we detected it might prevent downloads to be scheduled in a timely fashion

## Checkpoints added

Mainnet
```
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1757500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1760000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1762500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1765000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1767500.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1770000.json
Sources/ZcashLightClientKit/Resources/checkpoints/mainnet/1772500.json
```

Testnet
```
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/1980000.json
Sources/ZcashLightClientKit/Resources/checkpoints/testnet/1990000.json
```

# 0.16.6-beta

- There's a problem with 0.16.5-beta hash. Re-releasing

# 0.16.5-beta

- [#449] Use CompactBlock Streamer download instead of batch downloads (#451)
  This increases the speed of downloads significantly while reducing the memory footprint.

- [#435] thread sanitizer issues (#448)
  Issues related to Thread Sanitizer warnings

- Adds new Checkpoint for 1755000 on mainnet

# 0.16.4-beta

- [#444] Syncing Restarts to zero when the wallet is wiped and synced from zero in one go. (#445)
- [#440] Split constants for Download Batches and Scanning Batches (#441)
  This change was done to aleviate memory load when downloading large blocks.
  Default download batch constant is deprecated in favor of `DefaultDownloadBatch` and
  `DefaultScanningBatch`

# 0.16.3-beta

- [#436] Add checkpoint with a lower interval on mainnet (#437)
  This adds checkpoint at a 2500 block interval to help reduce scan times
  on new wallets

# 0.16.2-beta

- [#418] "Swift.EncodingError.InvalidValue Encoding an Int64 is not supported" (#430)
  This fixes Cocoapods clients pointing to SQLite 0.12.2 instead of using 0.13
  the former does not support custom encoding of Int64 and makes Zatoshi break

- [#428] make some helpers publicly accessible (#429)

# 0.16.1-beta

- [#422] Make Zatoshi extensions of `NSDecimalNumber` public (#423)
- [#419] Fix Unavailable Transport 14 when attempting to sync (#426)
  this changes timeout settings and Keepalive changes.
  Recommended settings for lightwalletd.com are 60000ms singleCallTimeout
  on `LightWalletEndpoint`

- [#416] Update GRPC to 1.8.2 (#421)

# 0.16.0-beta

This version changes the way wallet birthdays are handled. `WalletBirthday`
struct is not longer public and has been renamed to `Checkpoint`.

`SynchronizerError` has a default `LocalizedError` compliance to
help debug errors and display them to the user. This is a workaround
to get rid of cryptic errors that are being reported to maintainers and
are subject to change in future versions.

- [#392] Synchronizer error 8. when syncing. (#413)
- [#398] Make WalletBirthday an internal type (#414)
- [#411] add Fresh checkpoints for release 0.16.0-beta (#412)
- [#406] some BirthdayTests fail for MacOS target (#410)
- [#404] Configure GRPC KeepAlive according to docs (#409)

# 0.15.1-beta (hotfix)

- [#432] create 0.15.1-beta with SQLite 0.13
  this build is a hotfix for cocoapods. which has the wront SQLite dependency
  It moves it from 0.12.2 to 0.13

# 0.15.0-beta

** IMPORTANT ** This version no longer supports iOS 12
We've made a decision to make iOS 13 the minimum deployment target
in order to adopt and support Structured Concurrency and other important features
of the Swift language like Combine.

- [#363] bump iOS minimum deployment target to iOS 13.0 (#407)
- [#381] Move Zatoshi and Amount Types to the SDK (#396)
  This deprecates many methods on `SDKSynchronizer` using Zatoshi for amounts
  instead of `Int64`. This exposes number formatters that conveniently provide
  decimal conversion from `Zatoshi` to "human-readable" ZEC decimal numbers.

- [#397] Checkpoint format that supports NU5 TreeStates (#399)
  `WalletBirthday` now have both `saplingTree` and `orchardTree` values. The
  latter being Optional for checkpoints prior to Orchard activation height.

- [#401] DecodingError when refreshing pending transactions (#402)
- [#394] Update swift-grpc to 1.8.0 (#395)

# 0.14.0-beta

- [#388] Integrate libzcashlc 0.0.3 to support v5 transaction parsing on NU5 activation

# 0.13.1-beta

- [#326] Load Checkpoint files from bundle.
  This is great news! now checkpoints are loaded from files on the bundle instead of
  hardcoding them on source files. This will make updates easier, less error prone,
  and mostly automatable.

- PR #356 Adds a caveat to SPM / Xcode integration in Readme
- [#367] Darksidewalletd for testing `shield_funds`
- [#351] Write a Commit message Section for CONTRIBUTING.md

# 0.13.0-beta.2

- [Enhancement] Fix: make BlockProgress `.nullProgress` static property public for ECC Reference Wallet CombineSynchonizer

# 0.13.0-beta.1

- [Enhancement] PR #338. Rust-less build. Check for new documentation on how to benefit from this huge change
- [Enhancement] Swift Package Manager Support!

# 0.12.0-beta.6

- [Enhancement] Fresh checkpoints

# 0.12.0-beta.5

- FIX fixes to Apple Silicon M1 builds

# 0.12.0-beta.4

- Fix: add parameter to ensure 10 confs when shielding.

# 0.12.0-beta.2

- [Fix] Issue #293 MaxAttemptsReached error surfaces when it's actually dismissable and the wallet is working fine
- [Enhancement] Add test to verify that a checksum invalid t-address fails to validate.

# 0.12.0-alpha.11

- [Enhancement] Network Agnostic build

#  0.12.0-alpha.10

- Fix: UNIQUE Constraint bug when coming from background. fixed and logged warning to keep investigating
- [New] latestScannedHeight added to SDKSynchronizer

# 0.12.0-alpha.9

- CompactBlockProcessor states don't propagate correctly

# 0.12.0-alpha.8

- target height reporting enhancements

# 0.12.0-alpha.7

- improve status publishing for SDKSynchronizer
- [FIX] missingStartHeight error when scanning from sapling activation

# 0.12.0-alpha.6

- Make sapling parameters default url public

# 0.12.0-alpha.5

- add output files to build phase to avoid CI failures
- fix lint warnings

# 0.12.0-alpha.4

- Tests
- [Fix] Issue #289 main thread lock when validating the server
- [Fix] info single call times out all the time
- make sure operations cancel in a timely manner
- FigureNextBatchOperation.swift tests
- make range function static

# tag: 0.12.0-alpha.3

- getInfo service times out too soon

# 0.12.0-alpha.2

- FIX: processor stalls on reconnection
- Fix warnings

# 0.12.0-alpha.1

- Replace Status for SyncStatus
- fix tests
- Fix Demo App
- fetch operation does not cancel when the previous operations do
- Fix: operations start when they have been canceled already
- fix progress being > 1
- Synchronizing by phases, preview
- Add fetch UTXO operation to compact block processor
- CompactBlock batch download and stream download operation tests pass.

# 0.11.2

- [FIX] Fix build for Apple Silicon (M1) #285 by @ealymbaev

# 0.11.1

- [Enhancement] Rewind API has a `.quick` option

# 0.11.0

- [New] Shield Funds Feature
- [New] Get Transparent Balance for account
- [New] Z -> T Restore: transactions to transparent addresses are now restored when the user restores from seed or re-scans the wallet
- [New] [Preview] Unified Viewing Key Structure
- [New] Abstractions over Transparent Address and ShieldedAddress
- [FIX] `CompactBlockProcessor` validates LightdInfo from Lightwalletd
- [Enhancement] Add BlockTime to SDKSynchronizer updates
- [New] Db Migration for UVKs
- [FIX] Rewind API breaks on quick re-scan
- [Update] 37f2232: Update to gRPC-Swift 1.0.0

# 0.10.2

- Adds Mainnet and Testnet Checkpoints

# 0.10.1

- Adds Mainnet Checkpoints

# 0.10.0

- [critical] Fix #255 #261 outgoing no-change transactions not reported as mined
- [NEW] Rewind API. Allow Wallet developers to rewind synchronizer and (eventually) rescan
- [NEW] Rust Welding 0.0.6 - using rust crates 0.5 and Data Access API
- [NEW] updated Logger API to use StaticString on line and function as many logging libraries do
- [FIX] Mac OS BIG SUR build fixed

# 0.9.4

- New: added viewing key derivation to Derivation Tool
- Issue #252 - blockheight progress is latest height instead of upperbound of last scanned range

# 0.9.3

- added new checkpoints for mainnet

# 0.9.2

- Fix: memo string handling

# 0.9.1

- Fix: issue #240 reorg not catched because of ARC dealloc

# 0.9.0

- implement ZIP-313 reducing fees to 1000 zatoshi

# 0.8.0

- [IMPORTANT] Issue #237 Untie SDKSynchronizer from UIApplication Events
- Fix #236 fix CI problem
- Issue #176 operation gets cancelled when backgrounding
- Issue #136 on https://github.com/zcash/zcash-ios-wallet
- Issue #123 on https://github.com/zcash/zcash-ios-wallet
- PR from @ant013: Forcibly change the state to stopped when the handle cancels any task in OperationQueue

# 0.7.2

- Checkpoint for Mainnet

# 0.7.1

- Issue 208 - Improve API method to request transaction history
- Added Found transaction notification to SDK Synchronizer
- Add darksidewalletd tests for foundTransactions notifications
- [CRITICAL] Fix sqlite crate canopy issue. Add a new checkpoint to aid testing
- FIX - UNIQUE constraint violation when an operation failed

# 0.7.0

## Improvements

- #22 Sapling parameter downloader
- #201 Throw exception when seed can't be provided
- #204 Add DerivationTool to Initializer
- #205 Add IVK initialization capabilities to Initializer
- #206 [community request @esengulov] add extension function to identify inbound v. outbound txs on a client side
- #207 [community request @esengulov] Add extension function for timestamps on transactions

# 0.6.4

- FIX: transaction details listing duplicate transactions on certain transactions with several outputs and inputs
- added checkpoints

# 0.6.3

- updated to gRPC-Swift 1.0.0-alpha19
- readme warning on issues with rustc 1.46.0
- improvement on build system to help switch network environment faster

# 0.6.2

- added new checkpoints for testnet and mainnet

# 0.6.1

- Updated librustzcash to support Canopy on testnet

# 0.6.0

- Error handling improvements (breaks API)

# 0.5.3

- Fixes #158 #132 #134 #135 #133

# 0.5.2

- update Librustzcash to point to master repo!
- enhance pending transaction handling (#160)
- Added memo demo!
- automation!

# 0.5.1

- remove MnemonicKit dependency from tests

# 0.5.0

- Enable heartwood. (#138)
- Update LICENSE
- Switch to MnemonicSwift (#142)
- Issue 136 Null bytes in strings effectively truncate the string from … (#140)
- Fixes issue 136 - expiry height -1 on pending transactions (#139)
- Advanced Re Org tests + Balance tests (#137)
- CI doc mods (#116)
- Update issue templates
- Replace the threat model with the one on readthedocs (#131)
- Add bug report and feature request issue templates
- remove commit lock from podfile
- Canonical empty memo test (#112)
- Memo tests (#111)
- Decrypt transactions. Full wallet restore (#110)

# 0.4.0

- Updated GRPC dependency to Swift GRPC NIO. this change does not break any public interfaces

# 0.3.2

-  reorg testing (#104)
-  Docs - Fix typos and cleanup (#103)
-  ZcashRustBackend.decryptAndStoreTransaction()
-  Enhance logging on compact block processor
-  parameterize helper method with constant

# 0.3.1

- Reverted  -> update librustzcash to commit 52d8b436300724bc4b83aa4a0c659ab34c3dbce7

# 0.3.0

- testing: fix test crash
- fix: updated sample code where interface changed
- ENHANCEMENT: Retry support + error management
- FIX: processor crashes when lightwalletd has not caught up with latest height
- Better error handing when scanning fails
- [IMPORTANT] update librustzcash to commit 52d8b436300724bc4b83aa4a0c659ab34c3dbce7
- improved docs Move read.me up a directory
- NEW: Integrate logging capabilities
- FIX: account initialization error
- ENHANCEMENT: Mainnet checkpoints (#88)

# 0.2.1

**IMPORTANT: this version contains a critical fix, upgrade to it as soon as possible**

- [CRITICAL] Fixed a hardcoded COIN_TYPE on lib.rs
- added mainnet checkpoints

# 0.2.0

**Warning: These changes might break interfaces in your project.**

- upgraded to note-spending-v7
- fixed memory leak and blockrange error
- fixed memory cycles and leaks
- Fixed capture blocks retaining references
- fixed bug where compact block processor wouldn't reschedule
- add address validation functionality to Initializer
- Fixes to initializer, added v7 methods, documented API. Fixed compact block processor not initializing correctly upon new wallets.
- use "zip32 compliant" seed on demo app

# 0.1.3

Changes to createToAddress function to fix issues with paths that have spaces

Synchronizer:

change from computed variables to functions to allow throwing errors to clients

https://github.com/zcash/ZcashLightClientKit/pull/84
