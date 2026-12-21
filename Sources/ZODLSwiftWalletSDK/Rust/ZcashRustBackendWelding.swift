//
//  ZcashRustBackendWelding.swift
//  ZODLSwiftWalletSDK
//
//  Created by Francisco 'Pacu' Gindre on 2019-12-09.
//  Copyright © 2019 Electric Coin Company. All rights reserved.
//

import Foundation

typealias LCZip32Index = Int32

enum ZcashRustBackendWeldingConstants {
    static let validChain: Int32 = -1
}

/// Enumeration of potential return states for database initialization.
///
/// If `seedRequired` is returned, the caller must re-attempt initialization providing the seed.
public enum DbInitResult {
    case success
    case seedRequired
    case seedNotRelevant
}

/// Enumeration of potential return states for database rewind.
///
public enum RewindResult {
    /// The rewind succeeded. The associated block height indicates the maximum height of
    /// stored block data retained by the database; this may be less than the block height that
    /// was requested.
    case success(BlockHeight)
    /// The rewind did not succeed but the caller may re-attempt given the associated block height.
    case requestedHeightTooLow(BlockHeight)
}

protocol ZcashRustBackendWelding {
    /// Returns a list of the accounts in the wallet.
    func listAccounts() async throws -> [Account]

    /// Adds a new account to the wallet by importing the UFVK that will be used to detect incoming
    /// payments.
    ///
    /// Derivation metadata may optionally be included. To indicate that no derivation metadata is
    /// available, `seedFingerprint` and `zip32AccountIndex` should be set to `nil`. Derivation
    /// metadata will not be stored unless both the seed fingerprint and the HD account index are
    /// provided.
    ///
    /// - Returns: the globally unique identifier for the account.
    // swiftlint:disable:next function_parameter_count
    func importAccount(
        ufvk: String,
        seedFingerprint: [UInt8]?,
        zip32AccountIndex: Zip32AccountIndex?,
        treeState: TreeState,
        recoverUntil: UInt32?,
        purpose: AccountPurpose,
        name: String,
        keySource: String?
    ) async throws -> AccountUUID

    /// Finds the account in the wallet that shares an incoming viewing key component (Orchard, Sapling or transparent P2PKH)
    /// with `ufvk`, and reports what importing `ufvk` with `importAccount` would do to it. The wallet database is opened
    /// read-only, so the lookup never changes it.
    ///
    /// - Parameter ufvk: the key to look up. The rust layer never puts any part of it in the error it reports.
    /// - Returns: `nil` when importing `ufvk` would add an account; otherwise the account that shares a component with `ufvk`,
    ///   and what importing `ufvk` would do to it.
    /// - Throws:
    ///     - `accountKeyOverlapMultipleAccounts` if the components of `ufvk` match more than one account.
    ///     - `rustFindAccountKeyOverlap` if the rust layer fails to look `ufvk` up.
    func findAccountKeyOverlap(ufvk: UnifiedFullViewingKey) async throws -> AccountKeyOverlap?

    /// Adds the next available account-level spend authority, given the current set of [ZIP 316]
    /// account identifiers known, to the wallet database.
    ///
    /// Returns the newly created [ZIP 316] account identifier, along with the binary encoding of the
    /// [`UnifiedSpendingKey`] for the newly created account.  The caller should manage the memory of
    /// (and store) the returned spending keys in a secure fashion.
    ///
    /// If `seed` was imported from a backup and this method is being used to restore a
    /// previous wallet state, you should use this method to add all of the desired
    /// accounts before scanning the chain from the seed's birthday height.
    ///
    /// By convention, wallets should only allow a new account to be generated after funds
    /// have been received by the currently-available account (in order to enable
    /// automated account recovery).
    /// - parameter seed: byte array of the zip32 seed
    /// - parameter treeState: The TreeState Protobuf object for the height prior to the account birthday
    /// - parameter recoverUntil: the fully-scanned height up to which the account will be treated as "being recovered"
    /// - Returns: The `UnifiedSpendingKey` structs for the number of accounts created
    /// - Throws: `rustCreateAccount`.
    func createAccount(
        seed: [UInt8],
        treeState: TreeState,
        recoverUntil: UInt32?,
        name: String,
        keySource: String?
    ) async throws -> UnifiedSpendingKey

    /// Checks whether the given seed is relevant to any of the derived accounts in the wallet.
    ///
    /// - parameter seed: byte array of the seed
    func isSeedRelevantToAnyDerivedAccount(seed: [UInt8]) async throws -> Bool

    /// Scans a transaction for any information that can be decrypted by the accounts in the wallet, and saves it to the wallet.
    /// - parameter tx:     the transaction to decrypt
    /// - parameter minedHeight: height on which this transaction was mined. this is used to fetch the consensus branch ID.
    /// - Returns: The transaction's ID.
    /// - Throws: `rustDecryptAndStoreTransaction`.
    func decryptAndStoreTransaction(txBytes: [UInt8], minedHeight: UInt32?) async throws -> Data

    /// Checks whether a raw transaction can be valid in the next block, so that nothing is submitted that no block can
    /// include.
    ///
    /// A block accepts only a transaction built for the consensus branch its own height is under, and only one that has
    /// not expired by then. The transaction is judged against the next block, the one after the higher of the wallet's
    /// chain tip and `submissionServerHeight`, the latest block height of the server the transaction is about to be
    /// submitted to: the wallet lags every block it has not synced yet, and the server may lag the wallet. A wallet that
    /// has no chain tip yet is judged by the server's height alone. The branch is compared only for a transaction whose
    /// encoding commits to one (v5 and later). These validity checks apply at every height.
    ///
    /// The wallet is opened read-only. Nothing is written to it.
    /// - Parameters:
    ///   - rawTransaction: the serialized transaction, as it would be submitted.
    ///   - submissionServerHeight: the latest block height the submission server reported, read on the service and in
    ///     the mode the transaction will be submitted over, just before this call.
    /// - Returns: `nil` when the transaction can be valid in the next block, otherwise why it cannot.
    /// - Throws: `rustCheckTransactionSubmittable` when the transaction cannot be judged: the server height is not a
    ///   height, the wallet database cannot be read, or `rawTransaction` is no transaction. Such a transaction must not
    ///   be submitted.
    func checkTransactionSubmittable(
        _ rawTransaction: Data,
        submissionServerHeight: BlockHeight
    ) async throws -> TransactionSubmissionRefusal?

    /// Returns the most-recently-generated unified payment address for the specified account.
    /// - parameter account: index of the given account
    /// - Throws:
    ///     - `rustGetCurrentAddress` if rust layer returns error.
    ///     - `rustGetCurrentAddressInvalidAddress` if generated unified address isn't valid.
    func getCurrentAddress(accountUUID: AccountUUID) async throws -> UnifiedAddress

    /// Returns a newly-generated unified payment address for the specified account, with the next available diversifier.
    /// - parameter account: index of the given account
    /// - parameter receiverFlags: bitflags specifying which receivers to include in the address.
    /// - Throws:
    ///     - `rustGetNextAvailableAddress` if rust layer returns error.
    ///     - `rustGetNextAvailableAddressInvalidAddress` if generated unified address isn't valid.
    func getNextAvailableAddress(accountUUID: AccountUUID, receiverFlags: UInt32) async throws -> UnifiedAddress

    /// Get memo from note.
    /// - parameter txId: ID of transaction containing the note
    /// - parameter outputPool: output pool identifier (2 = Sapling, 3 = Orchard, 4 = Ironwood)
    /// - parameter outputIndex: output index of note
    func getMemo(txId: Data, outputPool: UInt32, outputIndex: UInt16) async throws -> Memo?

    /// Get the verified cached transparent balance for the given address
    /// - parameter account; the account index to query
    /// - Throws:
    ///     - `rustGetTransparentBalanceNegativeAccount` if `account` is < 0.
    ///     - `rustGetTransparentBalance` if rust layer returns error.
    func getTransparentBalance(accountUUID: AccountUUID) async throws -> Int64

    /// Initializes the data db. This will performs any migrations needed on the sqlite file
    /// provided. Some migrations might need that callers provide the seed bytes.
    /// - Parameter seed: ZIP-32 compliant seed bytes for this wallet
    /// - Returns: `DbInitResult.success` if the dataDb was initialized successfully
    /// or `DbInitResult.seedRequired` if the operation requires the seed to be passed
    /// in order to be completed successfully.
    /// Throws `rustInitDataDb` if rust layer returns error.
    func initDataDb(seed: [UInt8]?) async throws -> DbInitResult

    /// Returns a list of the transparent receivers for the diversified unified addresses that have
    /// been allocated for the provided account.
    /// - parameter account: index of the given account
    /// - Throws:
    ///     - `rustListTransparentReceivers` if rust layer returns error.
    ///     - `rustListTransparentReceiversInvalidAddress` if transarent received generated by rust is invalid.
    func listTransparentReceivers(accountUUID: AccountUUID) async throws -> [TransparentAddress]

    /// Get the verified cached transparent balance for the given account: what a payment may spend under
    /// the confirmation counts of the shielding policy. Zero-confirmation shielding does not apply to it, so
    /// it is not what `proposeShielding` may spend: it leaves out an output with no confirmations.
    /// - parameter account: account index to query the balance for.
    /// - Throws:
    ///     - `rustGetVerifiedTransparentBalanceNegativeAccount` if `account` is < 0.
    ///     - `rustGetVerifiedTransparentBalance` if rust layer returns error.
    func getVerifiedTransparentBalance(accountUUID: AccountUUID) async throws -> Int64

    /// Get the cached transparent balance of the given account that the transfer confirmations policy lets the wallet
    /// spend: the policy under which `proposeQuantumSafeMove(accountUUID:sources:)` selects its transparent inputs.
    /// `getVerifiedTransparentBalance(accountUUID:)` reads it under the shielding policy's confirmation counts
    /// instead.
    /// - Throws: `rustGetVerifiedTransparentBalance` if rust layer returns error.
    func getTransferVerifiedTransparentBalance(accountUUID: AccountUUID) async throws -> Int64

    /// Resets the state of the database to only contain block and transaction information up to the given height. clears up all derived data as well
    /// - parameter height: height to rewind to.
    /// - Throws: `rustRewindToHeight` if rust layer returns error.
    func rewindToHeight(height: BlockHeight) async throws -> RewindResult

    /// Truncates the data database to the specified chain state.
    ///
    /// In contrast to `rewindToHeight`, this method allows the caller to truncate the wallet database to a precise
    /// height by providing additional chain state information needed for note commitment tree maintenance after the
    /// truncation.
    /// - parameter chainState: the `TreeState` representing the chain state at the height to truncate to.
    /// - Throws: `rustTruncateToChainState` if rust layer returns error.
    func truncateToChainState(chainState: TreeState) async throws

    /// Resets the state of the FsBlock database to only contain block and transaction information up to the given height.
    /// - Note: this does not delete the files. Only rolls back the database.
    /// - parameter height: height to rewind to. This should be the height returned by a successful `rewindToHeight` call.
    /// - Throws: `rustRewindCacheToHeight` if rust layer returns error.
    func rewindCacheToHeight(height: Int32) async throws

    func putSaplingSubtreeRoots(startIndex: UInt64, roots: [SubtreeRoot]) async throws

    func putOrchardSubtreeRoots(startIndex: UInt64, roots: [SubtreeRoot]) async throws

    /// Adds a sequence of Ironwood (Orchard note-version V3 / NU6.3) subtree roots to the data store.
    func putIronwoodSubtreeRoots(startIndex: UInt64, roots: [SubtreeRoot]) async throws

    /// Updates the wallet's view of the blockchain.
    ///
    /// This method is used to provide the wallet with information about the state of the blockchain,
    /// and detect any previously scanned data that needs to be re-validated before proceeding with
    /// scanning. It should be called at wallet startup prior to calling `suggestScanRanges`
    /// in order to provide the wallet with the information it needs to correctly prioritize scanning
    /// operations.
    func updateChainTip(height: Int32) async throws

    /// Returns the height to which the wallet has been fully scanned.
    ///
    /// This is the height for which the wallet has fully trial-decrypted this and all
    /// preceding blocks beginning with the wallet's birthday height.
    func fullyScannedHeight() async throws -> BlockHeight?

    /// Returns the maximum height that the wallet has scanned.
    ///
    /// If the wallet is fully synced, this will be equivalent to `fullyScannedHeight`;
    /// otherwise the maximal scanned height is likely to be greater than the fully scanned
    /// height due to the fact that out-of-order scanning can leave gaps.
    func maxScannedHeight() async throws -> BlockHeight?

    /// Returns the account balances and sync status of the wallet.
    func getWalletSummary() async throws -> WalletSummary?

    /// Returns a list of suggested scan ranges based upon the current wallet state.
    ///
    /// This method should only be used in cases where the `CompactBlock` data that will be
    /// made available to `scanBlocks` for the requested block ranges includes note
    /// commitment tree size information for each block; or else the scan is likely to fail if
    /// notes belonging to the wallet are detected.
    func suggestScanRanges() async throws -> [ScanRange]

    /// Scans new blocks added to the cache for any transactions received by the tracked
    /// accounts, while checking that they form a valid chan.
    ///
    /// This function is built on the core assumption that the information provided in the
    /// block cache is more likely to be accurate than the previously-scanned information.
    /// This follows from the design (and trust) assumption that the `lightwalletd` server
    /// provides accurate block information as of the time it was requested.
    ///
    /// This function **assumes** that the caller is handling rollbacks.
    ///
    /// For brand-new light client databases, this function starts scanning from the Sapling
    /// activation height. This height can be fast-forwarded to a more recent block by calling
    /// [`initBlocksTable`] before this function.
    ///
    /// Scanned blocks are required to be height-sequential. If a block is missing from the
    /// cache, an error will be signalled.
    ///
    /// - parameter fromHeight: scan starting from the given height.
    /// - parameter fromState: The TreeState Protobuf object for the height prior to `fromHeight`
    /// - parameter limit: scan up to limit blocks.
    /// - Throws: `rustScanBlocks` if rust layer returns error.
    func scanBlocks(fromHeight: Int32, fromState: TreeState, limit: UInt32) async throws -> ScanSummary

    /// Upserts a UTXO into the data db database
    /// - parameter txid: the txid bytes for the UTXO
    /// - parameter index: the index of the UTXO
    /// - parameter script: the script of the UTXO
    /// - parameter value: the value of the UTXO
    /// - parameter height: the mined height for the UTXO
    /// - Throws: `rustPutUnspentTransparentOutput` if rust layer returns error.
    func putUnspentTransparentOutput(
        txid: [UInt8],
        index: Int,
        script: [UInt8],
        value: Int64,
        height: BlockHeight
    ) async throws

    /// Returns the query for the unspent coins of the post-quantum receivers the wallet watches for the account, as
    /// librustzcash's own sync asks for them: the lookup address of each watched post-quantum receiver, change and
    /// standalone ones included and legacy ones left out, from the later of the account's birthday and NU8 activation.
    /// Ask it only of a server that advertises post-quantum transparent support.
    /// - Returns: `nil` when there is nothing to ask: NU8 does not activate on the network, or the account watches no
    ///   post-quantum receiver.
    /// - Throws: `PostQuantumUTXOError.queryFailed` with a redacted message when the wallet cannot be read or does not
    ///   know the account, and `PostQuantumUTXOError.queryUnreadable` when the query cannot be read.
    func postQuantumUTXOQuery(accountUUID: AccountUUID) async throws -> GetAddressUtxosArg?

    /// Checks `reply`, one of the server's replies to `query` as it was sent, and stores the coin it reports for the
    /// account, as librustzcash's own sync does. The reply is refused unless the coin is mined at or above the query's
    /// start, carries post-quantum output data of format 0 and no script, pays a receiver `query` names, and the reply
    /// names that receiver's canonical lookup address.
    /// - Returns: `.stored` when the coin is stored, and `.rejected` with the reason when the reply is refused: then
    ///   nothing is stored, and the server misbehaves.
    /// - Throws: `PostQuantumUTXOError.storeFailed` with a redacted message when `query` names an address that is not
    ///   the lookup address of a post-quantum receiver or the wallet fails to store the coin; nothing is stored.
    func putPostQuantumUnspentTransparentOutput(
        accountUUID: AccountUUID,
        query: GetAddressUtxosArg,
        reply: GetAddressUtxosReply
    ) async throws -> PostQuantumUTXOStorage

    /// Select transaction inputs, compute fees, and construct a proposal for a transaction
    /// that can then be authorized and made ready for submission to the network with
    /// `createProposedTransaction`.
    ///
    /// - parameter account: index of the given account
    /// - Parameter to: recipient address
    /// - Parameter value: transaction amount in Zatoshi
    /// - Parameter memo: the `MemoBytes` for this transaction. pass `nil` when sending to transparent receivers
    /// - Parameter sizeBound: the caps the proposal is held to below consensus.
    /// - Throws: `rustProposeTransfer`, `rustProposalScanRequired`, `rustProposalInsufficientFunds`, or
    ///   `rustProposalTransactionTooLarge` when the proposal exceeds `sizeBound` or the relay limit of ZIP 273.
    func proposeTransfer(
        accountUUID: AccountUUID,
        to address: String,
        value: Int64,
        memo: MemoBytes?,
        sizeBound: TransactionSizeBound
    ) async throws -> FfiProposal

    /// Select transaction inputs, compute fees, and construct a "spend max" proposal that spends
    /// as much of the account's balance as `mode` allows, for a transaction that can then be
    /// authorized and made ready for submission to the network with `createProposedTransaction`.
    ///
    /// The proposal draws on shielded funds only (Sapling, Orchard, Ironwood); transparent balance
    /// is never selected and must be shielded first — see `proposeShielding`.
    ///
    /// - Parameter accountUUID: the account to spend from.
    /// - Parameter to: recipient address.
    /// - Parameter memo: the `MemoBytes` for this transaction. pass `nil` when sending to transparent receivers
    /// - Parameter mode: how much of the account's balance the proposal should target spending. See `MaxSpendMode`.
    /// - Parameter sizeBound: the caps the proposal is held to below consensus; exceeding them throws
    ///   `rustProposalTransactionTooLarge`.
    /// - Throws: `rustProposalScanRequired`, `rustProposalInsufficientFunds`, `rustProposalTransactionTooLarge`,
    ///   `rustProposalTransparentMemo`, `rustProposalUnsupportedAddress`, or otherwise `rustProposeSendMaxTransfer`.
    func proposeSendMaxTransfer(
        accountUUID: AccountUUID,
        to address: String,
        memo: MemoBytes?,
        mode: MaxSpendMode,
        sizeBound: TransactionSizeBound
    ) async throws -> FfiProposal

    /// Proposes migrating the account's entire Orchard balance into the Ironwood pool.
    ///
    /// Sends the maximum from Orchard to the account's own internal receiver so nothing is
    /// stranded when the Orchard turnstile closes at NU6.3. Fails unless NU6.3 is active.
    ///
    /// - Parameter accountUUID: the account whose Orchard balance is migrated.
    /// - Throws: `rustProposeOrchardToIronwoodMigration`, `rustProposalScanRequired`, or `rustProposalInsufficientFunds`.
    func proposeOrchardToIronwoodMigration(accountUUID: AccountUUID) async throws -> FfiProposal

    /// Select transaction inputs, compute fees, and construct a proposal for a transaction
    /// that can then be authorized and made ready for submission to the network with
    /// `createProposedTransaction` from a valid [ZIP-321](https://zips.z.cash/zip-0321) Payment Request UR
    ///
    /// - parameter uri: the URI String that the proposal will be made from.
    /// - parameter account: index of the given account
    /// - Parameter sizeBound: the caps the proposal is held to below consensus.
    /// - Throws: `rustProposeTransferFromURI`, `rustProposalScanRequired`, `rustProposalInsufficientFunds`, or
    ///   `rustProposalTransactionTooLarge` when the proposal exceeds `sizeBound` or the relay limit of ZIP 273.
    func proposeTransferFromURI(
        _ uri: String,
        accountUUID: AccountUUID,
        sizeBound: TransactionSizeBound
    ) async throws -> FfiProposal

    /// Constructs a transaction proposal to shield all found UTXOs in data db for the given account,
    /// that can then be authorized and made ready for submission to the network with
    /// `createProposedTransaction`.
    ///
    /// Returns the proposal, or `nil` if the transparent balance that would be shielded
    /// is zero or below `shieldingThreshold`.
    ///
    /// - parameter account: index of the given account
    /// - Parameter memo: the `Memo` for this transaction
    /// - Parameter transparentReceiver: a specific transparent receiver within the account
    ///             that should be the source of transparent funds. Default is `nil` which
    ///             will select whichever of the account's transparent receivers has funds
    ///             to shield.
    /// - Throws: `rustShieldFunds` if rust layer returns error.
    func proposeShielding(
        accountUUID: AccountUUID,
        memo: MemoBytes?,
        shieldingThreshold: Zatoshi,
        transparentReceiver: String?
    ) async throws -> FfiProposal?

    /// Creates a transaction from the given proposal.
    ///
    /// The Sapling proving parameters are only read when the proposal has a Sapling input,
    /// payment, change or dummy output; see `ZcashRustBackend.proposalRequiresSaplingParams(_:)`.
    /// - Parameter proposal: the transaction proposal.
    /// - Parameter usk: `UnifiedSpendingKey` for the account that controls the funds to be spent.
    /// - Parameter ovkPolicy: the outgoing viewing key the transactions' outputs are encrypted to.
    /// - Parameter sizeBound: checked before anything is built; exceeding it throws `rustProposalTransactionTooLarge`.
    /// - Parameter seed: the wallet's seed, which signs the proposal's post-quantum inputs. Pass `nil` for a proposal that
    ///   spends none; one that does then throws `rustCreateToAddressQuantumSafeSeedRequired`.
    /// - Returns: The ids of the created transactions.
    /// - Throws: `rustCreateToAddress`, `rustCreateToAddressQuantumSafeSeedRequired`, `rustProposalScanRequired`,
    ///   `rustProposalInsufficientFunds`, or `rustProposalTransactionTooLarge`.
    func createProposedTransactions(
        proposal: FfiProposal,
        usk: UnifiedSpendingKey,
        ovkPolicy: OvkPolicy,
        sizeBound: TransactionSizeBound,
        seed: WalletSeed?
    ) async throws -> [Data]

    /// Returns the wallet-store data available for the given transaction, or `nil` if the
    /// transaction is unknown or its raw bytes are unavailable. This works for both sent and
    /// received transactions.
    /// - Throws: `rustGetTransaction` if the wallet store cannot be read or the transaction cannot be decoded.
    func getTransaction(txId: Data) async throws -> TransactionData?

    /// Creates a partially-created (unsigned without proofs) transaction from the given proposal.
    ///
    /// Do not call this multiple times in parallel, or you will generate PCZT instances that, if
    /// finalized, would double-spend the same notes.
    ///
    /// - Parameter accountUUID: The account for which the proposal was created.
    /// - Parameter proposal: The proposal for which to create the transaction.
    /// - Parameter sizeBound: checked before the PCZT is created.
    /// - Returns The partially created transaction in [Pczt] format.
    ///
    /// - Throws rustCreatePCZTFromProposal as a common indicator of the operation failure, including a
    ///   proposal that exceeds `sizeBound`.
    func createPCZTFromProposal(accountUUID: AccountUUID, proposal: FfiProposal, sizeBound: TransactionSizeBound) async throws -> Pczt

    /// Redacts information from the given PCZT that is unnecessary for the Signer role.
    ///
    /// - Parameter pczt: The partially created transaction in its serialized format.
    ///
    /// - Returns The updated PCZT in its serialized format.
    ///
    /// - Throws  rustRedactPCZTForSigner as a common indicator of the operation failure
    func redactPCZTForSigner(pczt: Pczt) async throws -> Pczt

    /// Checks whether the caller needs to have downloaded the Sapling parameters.
    ///
    /// - Parameter pczt: The partially created transaction in its serialized format.
    ///
    /// - Returns `true` if this PCZT requires Sapling proofs.
    func PCZTRequiresSaplingProofs(pczt: Pczt) async -> Bool

    /// The id of the transaction `pczt` commits to, in the SDK's raw/internal byte order.
    ///
    /// A v5 or later transaction id (ZIP 244) commits to the transaction's effects only, so it is
    /// known as soon as the PCZT is created and stays the same through serialization, proving and
    /// signing, up to the transaction `createTransactionFromPCZT` builds from it.
    ///
    /// - Returns: `nil` when the bytes are not a PCZT, or its transaction id is not yet known (a
    ///   pre-v5 transaction); the Rust layer's last error then says why.
    func pcztTxid(pczt: Pczt) async -> Data?

    /// Adds proofs to the given PCZT.
    ///
    /// - Parameter pczt: The partially created transaction in its serialized format.
    ///
    /// - Returns The updated PCZT in its serialized format.
    ///
    /// - Throws  rustAddProofsToPCZT as a common indicator of the operation failure
    func addProofsToPCZT(pczt: Pczt) async throws -> Pczt

    /// Takes a PCZT that has been separately proven and signed, finalizes it, and stores
    /// it in the wallet. Internally, this logic also submits and checks the newly stored and encoded transaction.
    ///
    /// - Parameter pcztWithProofs
    /// - Parameter pcztWithSigs
    ///
    /// - Returns The id of the completed transaction.
    ///
    /// - Throws  PcztException.ExtractAndStoreTxFromPcztException as a common indicator of the operation failure
    func extractAndStoreTxFromPCZT(pcztWithProofs: Pczt, pcztWithSigs: Pczt) async throws -> Data

    /// Builds a Ledger signing session for a PCZT: loads the account's viewing key, prepares the PCZT
    /// for the device and runs every pre-flight check the device would otherwise fail mid-ceremony.
    ///
    /// - Parameter accountUUID: The account the PCZT spends from.
    /// - Parameter pczt: The PCZT `createPCZTFromProposal` returned, unredacted.
    /// - Parameter binding: The device and account index the account was paired with.
    /// - Parameter siblingAccounts: Other accounts of the same device that an output may pay. The signing
    ///   account is skipped when listed.
    /// - Parameter firmwareReply: The connected device's `GET_FIRMWARE_VERSION` reply.
    ///
    /// - Throws: `LedgerFFIError` when the account or a sibling account cannot be used or the device
    ///   cannot sign the transaction; nothing has been sent to the device.
    func createLedgerSignSession(
        accountUUID: AccountUUID,
        pczt: Pczt,
        binding: LedgerAccountBinding,
        siblingAccounts: [LedgerSiblingAccount],
        firmwareReply: Data
    ) async throws -> LedgerSigningSession

    /// Gets the consensus branch id for the given height
    /// - Parameter height: the height you what to know the branch id for
    /// - Throws: `rustNoConsensusBranchId` if rust layer returns error.
    func consensusBranchIdFor(height: Int32) throws -> Int32

    /// Initializes Filesystem based block cache
    /// - Throws: `rustInitBlockMetadataDb` if rust layer returns error.
    func initBlockMetadataDb() async throws

    /// Write compact block metadata to a database known to the Rust layer
    /// - Parameter blocks: The `ZcashCompactBlock`s that are going to be marked as stored by the metadata Db.
    /// - Throws:
    ///     - `rustWriteBlocksMetadataAllocationProblem` if there problem with allocating memory on Swift side.
    ///     - `rustWriteBlocksMetadata` if there is problem with writing blocks metadata.
    func writeBlocksMetadata(blocks: [ZcashCompactBlock]) async throws

    /// Gets the latest block height stored in the filesystem based cache.
    /// -  Parameter fsBlockDbRoot: `URL` pointing to the filesystem root directory where the fsBlock cache is.
    /// this directory  is expected to contain a `/blocks` sub-directory with the blocks stored in the convened filename
    /// format `{height}-{hash}-block`. This directory has must be granted both write and read permissions.
    /// - Returns `BlockHeight` of the latest cached block or `.empty` if no blocks are stored.
    func latestCachedBlockHeight() async throws -> BlockHeight

    /// Returns an array of [`TransactionDataRequest`] values that describe information needed by
    /// the wallet to complete its view of transaction history.
    ///
    /// Requests for the same transaction data may be returned repeatedly by successive data
    /// requests. The caller of this method should consider the latest set of requests returned
    /// by this method to be authoritative and to subsume that returned by previous calls.
    func transactionDataRequests() async throws -> [TransactionDataRequest]

    /// Stores a server's whole reply to a post-quantum history request, each transaction as
    /// `decryptAndStoreTransaction(txBytes:minedHeight:)` stores one, in the order the wallet requires: increasing
    /// mined height, unmined transactions last, and within one block each transaction after those of the reply whose
    /// outputs it spends. Every transaction is parsed before any is stored. Nothing is recorded as checked.
    /// - Parameter transactions: the reply, which the caller has already bounded.
    /// - Throws: `rustPostQuantumHistoryTransactionInvalid` when a transaction cannot be parsed or is longer than the
    ///   largest block; `rustStorePostQuantumHistory` with a redacted message for any other failure, storing a
    ///   transaction included. Either way nothing of the reply is stored.
    func storePostQuantumHistory(_ transactions: [PostQuantumHistoryTransaction]) async throws

    /// Records that the transactions involving the receiver of `request` were checked through `height`, which must be
    /// the last height of the request's range: `blockRangeEnd - 1`. `request` is as `transactionDataRequests()`
    /// returned it, except that a post-quantum history request may be passed back with a smaller `blockRangeEnd`.
    /// Its receiver, start, request time and filters stay the same. The narrowed request covers the first part of the
    /// listed range, `height` is then its end - 1, and the next request for the receiver starts after it.
    /// - Throws: `rustNotifyAddressChecked` with a redacted message, including when the wallet refuses the height.
    func notifyAddressChecked(_ request: TransactionsInvolvingAddress, asOf height: BlockHeight) async throws

    /// Updates the wallet backend with respect to the status of a specific transaction, from the
    /// perspective of the main chain.
    ///
    /// Fully transparent transactions, and transactions that do not contain either shielded inputs
    /// or shielded outputs belonging to the wallet, may not be discovered by the process of chain
    /// scanning; as a consequence, the wallet must actively query to determine whether such
    /// transactions have been mined.
    func setTransactionStatus(txId: Data, status: TransactionStatus) async throws

    /// Marks a stored transaction as trusted or untrusted in the sense of
    /// [ZIP 315](https://zips.z.cash/zip-0315): the outputs of a trusted transaction become
    /// spendable after `ConfirmationsPolicy.trusted` confirmations (3 by default) even though this
    /// wallet did not produce them, instead of the `untrusted` count (10) that applies to every
    /// other external receive.
    ///
    /// The transaction must already be stored, for instance through
    /// `decryptAndStoreTransaction(txBytes:minedHeight:)`, which stores nothing for a transaction
    /// that does not involve this wallet. An unknown transaction throws rather than succeeding
    /// with nothing recorded.
    /// - Parameters:
    ///   - txId: the 32-byte transaction id.
    ///   - trusted: `true` to trust the transaction, `false` to treat it as an ordinary external one.
    /// - Throws: `rustSetTransactionTrust`, including when the transaction is not stored.
    func setTransactionTrust(txId: Data, trusted: Bool) async throws

    /// Fix witnesses - addressing note commitment tree bug.
    /// This function is supposed to be called occasionaly. It's handled by the SDK Synchronizer and called only once per version.
    func fixWitnesses() async

    /// The conditions for Move to Quantum Safe to be available for the account.
    /// Throws when the wallet has no such account or cannot be read.
    func quantumSafeConditions(accountUUID: AccountUUID) async throws -> QuantumSafeConditions

    /// Sets up the account's post-quantum receiver from `seed`, as ZIP 333 specifies, with its spending key registered, so
    /// that its coins can be spent. librustzcash does this itself whenever `initDataDb(seed:)` is given the seed and when
    /// `createAccount` creates the account; this call asks it to, once the seed is known to be the account's, for a wallet
    /// opened without the seed. A second call changes nothing.
    /// - Parameters:
    ///   - accountUUID: the account to set up.
    ///   - seed: the seed the account was derived from. It is lent to the rust layer for this call only.
    /// - Throws: `rustProvisionQuantumSafeReceiversAccountNotFound`, `rustProvisionQuantumSafeReceiversNotSeedAccount`,
    ///   `rustProvisionQuantumSafeReceiversSeedMismatch`, or `rustProvisionQuantumSafeReceiversDerivationRefused` when the
    ///   account still has no receiver with a registered key after librustzcash's setup, and
    ///   `rustProvisionQuantumSafeReceivers` with a redacted message for any other failure.
    func provisionQuantumSafeReceivers(accountUUID: AccountUUID, seed: WalletSeed) async throws

    /// Returns the account's post-quantum P2SH address: the one the wallet issued last, or, when it has issued none, the one
    /// it issues now from the account's stored receivers. Once one is issued, every
    /// call returns that same address: this call never issues a second one.
    /// - Parameter accountUUID: the account whose address to return.
    /// - Throws: `rustQuantumSafeAddressAccountNotFound`, `rustQuantumSafeAddressScanRequired`,
    ///   `rustQuantumSafeAddressReceiversNotProvisioned` or `rustQuantumSafeAddressWindowFull` for those refusals, and
    ///   `rustQuantumSafeAddress` with a redacted message for any other failure.
    func quantumSafeAddress(accountUUID: AccountUUID) async throws -> QuantumSafeAddress

    /// Prices the move of the account's funds to its post-quantum receiver: the fee of the transaction
    /// `proposeQuantumSafeMove(accountUUID:sources:)` builds for the same `sources`. Nothing is written.
    /// - Parameters:
    ///   - accountUUID: the account whose funds would move.
    ///   - sources: where the move takes funds from. A pool appears at most once.
    /// - Throws: `quantumSafeMoveDuplicateSource` or `quantumSafeMoveInvalidAmount` for sources the FFI cannot express, one of
    ///   `rustQuantumSafeMoveNoReceiver`, `rustQuantumSafeMoveNoIronwoodReceiver`,
    ///   `rustQuantumSafeMoveInsufficientSource`, `rustQuantumSafeMoveExactLegacyUnsupported`,
    ///   `rustQuantumSafeMoveShieldingIncomplete` or `rustQuantumSafeMoveIncompatibleTxVersion` for those refusals,
    ///   `rustProposalScanRequired`, and `rustQuantumSafeMove` with a redacted message for any other failure. The quote
    ///   is returned even when the move would pay only the fee or a dust payment, so it never throws
    ///   `rustQuantumSafeMovePaymentBelowDustThreshold` or `rustProposalInsufficientFunds`; only the proposal does.
    func quantumSafeMoveFee(accountUUID: AccountUUID, sources: Set<QuantumSafeMoveSource>) async throws -> Zatoshi

    /// Proposes the move of the account's funds to its post-quantum receiver, as one transaction whose fee comes out of
    /// the moved amount and whose change returns as an Ironwood note. The wallet is not modified.
    /// - Throws: the errors of `quantumSafeMoveFee(accountUUID:sources:)`.
    func proposeQuantumSafeMove(accountUUID: AccountUUID, sources: Set<QuantumSafeMoveSource>) async throws -> FfiProposal

    /// Get an ephemeral single use transparent address
    func getSingleUseTransparentAddress(accountUUID: AccountUUID) async throws -> SingleUseTransparentAddress

    /// Attempts to delete an account defined by UUID
    func deleteAccount(_ accountUUID: AccountUUID) async throws

    /// Sets the human-readable name of the account `accountUUID` to `name`, replacing any name it had. The account's keys
    /// and all other state are unchanged.
    /// - Throws: `rustSetAccountName` if the name cannot be stored, including when no account has `accountUUID` and when
    ///   `name` contains a null character, which would cut it short at the FFI boundary.
    func setAccountName(_ accountUUID: AccountUUID, name: String) async throws

    // MARK: - Ironwood migration

    /// The engine's next step to advance `account`'s stored migration run, wrapped with its
    /// advisory OUTLOOK (upstream #2936; see ``MigrationAdvance``). This compatibility overload
    /// drives at the scanned target; migration hosts use the estimate-aware overload. Upstream
    /// `Reevaluate` and `Replan` arrive as their own bare cases
    /// (``MigrationAdvanceStep/reevaluate`` / ``MigrationAdvanceStep/replan``).
    /// Mined
    /// transactions reconciled first like every other read. `nil` means NO run is stored at all
    /// (nothing to advance); a stored TERMINAL run — complete or cancelled — reports
    /// ``MigrationAdvanceStep/complete`` verbatim (`next` is always `nil` for it) and is never
    /// driven further. See ``MigrationAdvanceStep`` for the step semantics and the discharge
    /// mapping, and ``MigrationAdvance`` / ``MigrationNextWork`` for the outlook's contract.
    /// - Throws: `rustMigrationAdvanceStep` if the rust layer returns an error.
    func migrationAdvanceStep(for account: AccountUUID) async throws -> MigrationAdvance?

    /// Estimate-aware drive entry point. `estimatedTip` is the wall-clock chain-tip estimate;
    /// destructive judgments remain anchored to the wallet's fully-scanned height upstream.
    func migrationAdvanceStep(
        for account: AccountUUID,
        estimatedTip: BlockHeight?
    ) async throws -> MigrationAdvance?

    /// Live migration progress, or `nil` when no snapshot is reportable: present only while an
    /// engine run is ACTIVE (not terminal) or a recorded immediate sweep is pending (unmined and
    /// unexpired); a terminal — complete or cancelled — run reports `nil`.
    /// - Throws: `rustMigrationProgress` if the rust layer returns an error.
    func migrationProgress(for account: AccountUUID) async throws -> MigrationProgress?

    /// The stored run's minimal sync/proving wake-up schedule as of the SCANNED chain tip: each
    /// row is a height at which to wake, sync, and prove, plus the transfer ids it covers. A
    /// verbatim marshal of the upstream engine's `sync_wakeup_schedule`. Jitter is re-drawn on
    /// every call — two calls may legitimately differ — so recompute (and re-register with the
    /// OS) after any state change rather than caching. No stored run, a terminal run, or no
    /// transfer still needing a proof returns the EMPTY schedule — not an error.
    /// - Throws: `migrationWakeupInfeasible` when a stored transfer admits no valid wake-up
    ///   height (an inconsistent stored schedule); `rustMigrationSyncWakeups` for other
    ///   rust-layer errors.
    func migrationSyncWakeups(for account: AccountUUID) async throws -> [MigrationSyncWakeup]

    /// The most recently scanned blocks' `(height, header time)` samples, at most `window` rows,
    /// ASCENDING by height — the raw inputs ``ChainTipEstimator`` projects an ESTIMATED chain tip
    /// from (fed back into ``migrationHasOverdueTransfers(for:estimatedTip:)`` /
    /// ``migrationAdvanceStep(for:estimatedTip:)``). A read-only, best-effort read of
    /// scanned-block metadata: a wallet with no scanned blocks yet returns the EMPTY list, never
    /// an error. Wallet-scoped, not account-scoped — the blocks table is shared.
    /// - Throws: `rustMigrationBlockRateSamples` if the rust layer returns an error.
    func migrationBlockRateSamples(window: UInt32) async throws -> [MigrationBlockRateSample]

    /// What the migration may start at the wallet's next height, the network-upgrade gate's
    /// phase for the app to decide which options to offer (see ``MigrationAvailability``).
    /// Wallet-scoped, not account-scoped: the gate depends on the chain alone, so the read takes no
    /// account and opens the wallet read-only. It is judged at the wallet's own chain tip, plus
    /// one, and never at a server's height or a wall-clock estimate.
    ///
    /// `upgradeGateBypass` is the host's opt-out (internal builds only): with it the gate is open
    /// at every height, as it is for the calls the gate refuses, and the answer needs no chain tip.
    /// It is passed explicitly, not read from the backend's own holder, because the read is
    /// wallet-scoped: the migration host serves it through the synchronizer's backend, which is not
    /// one of the per-account backends the host's shared holder reaches, and passes that holder's
    /// value.
    /// - Throws: `rustMigrationAvailability` if the rust layer returns an error, notably when the
    ///   wallet has no chain tip yet (sync first) on a network that has a gated network upgrade
    ///   and the bypass is off.
    func migrationAvailability(upgradeGateBypass: Bool) async throws -> MigrationAvailability


    /// Splits an ORDERED list of transaction action-weights (`MigrationUnsignedTransferPczt.actions`)
    /// into signer sessions bounded by `maxActionsPerSession`, preserving order, and returns the
    /// per-session transaction COUNTS (summing to `actions.count`): the caller re-slices its own
    /// ordered PCZT list by them. An order-preserving greedy split (the upstream `NextFit`
    /// strategy) — NOT the optimal packing behind `MigrationRunEstimate.Run.keystoneSigningSessions`,
    /// which is free to reorder; this call's caller generally cannot. Pure — no wallet database.
    /// - Throws: `rustMigrationBatchPcztsByActions` if the rust layer returns an error — notably
    ///   when any element of `actions` is not exactly 16 (preparation) or 3 (transfer), or when
    ///   `maxActionsPerSession` is below 16 (the minimum any signer must support, a single
    ///   preparation transaction). Both are caller bugs, not signer conditions.
    func migrationBatchPcztsByActions(actions: [UInt32], maxActionsPerSession: Int) async throws -> [Int]

    /// The LIVE status of every committed migration transaction for `account`, keyed by its
    /// stable id. A verbatim marshal of the engine's own `MigrationState::transaction_statuses`:
    /// nothing here is derived independently of the engine's view, and each row's `id` is STABLE
    /// across reads and across a stale-transfer rebuild (a rebuilt transfer keeps its id; only
    /// its state and heights change). Reconciles mined transactions first (the same read-path
    /// convention as `migrationAdvanceStep(for:)`), so a transaction the wallet's own scan has since
    /// observed mined is reported `.mined` here even if the stored run still marks it broadcast —
    /// or invalid: chain inclusion outranks an event-recorded
    /// ``MigrationTransactionStatus/State/invalid(reason:)`` verdict, so a mined row never
    /// reports invalid. No stored run, or a stored run with no transactions, returns an EMPTY
    /// array — not an error.
    /// - Throws: `rustMigrationTransactionStatuses` if the rust layer returns an error.
    func migrationTransactionStatuses(for account: AccountUUID) async throws -> [MigrationTransactionStatus]

    /// Whether the Orchard notes must be split before migration.
    ///
    /// - Throws: `rustMigrationIsNoteSplitNeeded` if the rust layer returns an error. In particular,
    ///   on a wallet that has never completed a sync (no chain tip known) this throws rather than
    ///   returning `false`.
    func migrationIsNoteSplitNeeded(for account: AccountUUID) async throws -> Bool

    /// Whether any scheduled transfer is past its send height but not yet broadcast — that is,
    /// whether the delivery lane has actionable work (an already-proved due transaction, or a
    /// due, dependency-satisfied prove-ready one the delivery call would drive through proving).
    ///
    /// NOT the sync-gate's work-pending predicate: a due-but-unproved `Signed` row this query
    /// counts needs MORE syncing (its proof is produced at sync wake-ups), so it must never hold
    /// sync hostage.
    ///
    /// `estimatedTip` (`nil` = disabled) is the platform's wall-clock chain-tip projection (see
    /// ``ChainTipEstimator``). It may only ACCELERATE scheduled-height due-ness — the effective
    /// tip is `max(scanned, estimated)`, so an estimate below the scanned tip is ignored — and
    /// EXPIRY is always evaluated against the SCANNED tip, never the estimate (the upstream
    /// engine's own dual-target `DuenessTargets` rule).
    /// - Throws: `rustMigrationHasOverdueTransfers` if the rust layer returns an error.
    func migrationHasOverdueTransfers(for account: AccountUUID, estimatedTip: BlockHeight?) async throws -> Bool

    /// Whether `account`'s stored, NON-TERMINAL run has a transaction that cannot proceed: one
    /// marked ``MigrationTransactionStatus/State/invalid(reason:)`` in the engine state (a
    /// terminal broadcast rejection recorded by
    /// `migrationRecordTransferResult(transferId:result:for:)`, or a spend of its inputs the
    /// engine's satisfiability oracle discovered from scanned wallet data), or an expired, unmined
    /// one. A terminal run — complete, or failed/cancelled — answers `false`: its attention
    /// lifecycle is over (cancelling IS the out-of-band resolution the invalid state asks for).
    /// - Throws: `rustMigrationHasInvalidTransfers` if the rust layer returns an error.
    func migrationHasInvalidTransfers(for account: AccountUUID) async throws -> Bool

    /// The optimal note split for the spendable Orchard balance.
    ///
    /// Any subsequent propose/prepare call for the same account supersedes previously returned
    /// proposal handles — commit calls carrying an older handle throw `migrationPlanStale`.
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is planned or cached) unless the backend's upgrade-gate bypass is on;
    ///   `rustMigrationPrepareNoteSplit` if the rust layer returns an error.
    func migrationPrepareNoteSplit(for account: AccountUUID) async throws -> NoteSplitProposal

    /// Builds, signs, and persists the note-split transaction; returns the broadcastable prepared
    /// transfer. Only `proposal.proposalHandle` crosses to the native side — it identifies the
    /// exact cached plan the user was shown, and the native side refuses to sign any other plan,
    /// so a stale display cannot sign different values than the ones the user approved.
    ///
    /// The returned transaction is checked, before the store's broadcast seam records it in the
    /// wallet, against the next block: the one after the higher of the wallet's chain tip and
    /// `submissionServerHeight`, the latest block height the server the transaction is about to be
    /// submitted to reports. It must be built for that block's consensus branch and not have expired
    /// by it. Valid committed work can continue before activation; the scheduling bypass never
    /// bypasses branch, expiry or height checks. A transaction that fails is not recorded;
    /// the committed run and the proof stay.
    /// - Parameter submissionServerHeight: the latest block height the submission server reported,
    ///   read on the connection the transaction will go over.
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is signed) unless the backend's upgrade-gate bypass is on; `migrationPlanStale`
    ///   when the identified plan is missing (process restart between propose and confirm) or
    ///   superseded by a later propose/prepare call, and no resumable run is stored — re-propose
    ///   and re-display; `migrationSubmissionRefused` when the transaction cannot be valid in the
    ///   next block; `rustMigrationSignNoteSplit` for other rust-layer errors, among them a
    ///   negative `submissionServerHeight`.
    func migrationSignNoteSplit(
        proposal: NoteSplitProposal,
        usk: UnifiedSpendingKey,
        submissionServerHeight: BlockHeight,
        for account: AccountUUID
    ) async throws -> PreparedMigrationTransfer

    /// What the WHOLE migration leaves in Orchard: the same `finalResidual`
    /// `estimateMigrationRuns(accountUUID:)` reports, with zero mapped to `nil`, never a single
    /// run's leftover. Read fresh from the live spendable balance; costs one planning pass per
    /// remaining run.
    ///
    /// - Throws: `rustMigrationResidualAfterMigration` if the rust layer returns an error. In
    ///   particular, on a wallet that has never completed a sync (no chain tip known) this throws
    ///   rather than returning `nil`.
    func migrationResidualAfterMigration(for account: AccountUUID) async throws -> Zatoshi?

    /// Locks EVERY currently-spendable, not-already-locked legacy-Orchard note of the account
    /// until explicit unlock and returns the total value locked (`Zatoshi(0)` when nothing was
    /// spendable — a legitimate result). Intended to be called at migration `Complete` to lock
    /// the sub-threshold residual that stays in Orchard (the "Lock balance" choice); the lock
    /// never expires on its own, so only `unlockMigrationResidual` releases it. Already-locked
    /// notes are excluded from selection, so repeating the call locks (and reports) only notes
    /// that became spendable since. Locked value leaves `PoolBalance.spendableValue` but stays
    /// in `PoolBalance.lockedValue` (and therefore in `total()`).
    /// - Throws: `rustMigrationLockResidual` if the rust layer returns an error (including a
    ///   concurrent-lock race, which the caller may retry).
    func lockMigrationResidual(accountUUID: AccountUUID) async throws -> Zatoshi

    /// Unlocks the account's locked outputs — the release half of `lockMigrationResidual` — and
    /// returns the number of outputs unlocked (`0` when nothing was locked). Clears ALL locks
    /// held for the account; that blanket clear is safe because the SDK never creates
    /// proposal-scoped output locks.
    /// - Throws: `rustMigrationUnlockResidual` if the rust layer returns an error.
    func unlockMigrationResidual(accountUUID: AccountUUID) async throws -> Int

    /// Estimates how the account migrates its whole spendable Orchard balance: the number of
    /// migration RUNS ("rounds") it takes, and for each run both what it migrates and what
    /// preparing it costs — including the signer ACTION workload and the precomputed Keystone
    /// signing-round count (see `MigrationRunEstimate`) — before anything is planned or
    /// committed. Runs are sized per account — one Keystone signing round each for an account whose
    /// `keySource` is `Account.keystoneKeySource`, the default 50-note cap for every other — by the
    /// same seam the planning calls use, so the estimate describes the runs that get planned. Costs
    /// one planning pass per run. A zero (or fully sub-quantum) balance yields the ZERO-RUN estimate
    /// (`runCount == 0`), a legitimate answer, not an error.
    /// - Throws: `rustMigrationEstimateRuns` if the rust layer returns an error.
    func estimateMigrationRuns(accountUUID: AccountUUID) async throws -> MigrationRunEstimate

    /// The full migration schedule for the spendable Orchard balance.
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is planned or cached) unless the backend's upgrade-gate bypass is on;
    ///   `rustMigrationProposeTransfers` if the rust layer returns an error.
    func migrationProposeTransfers(for account: AccountUUID) async throws -> MigrationSchedule

    /// Proposes the immediate-migration sweep: a "send everything" transaction that spends the
    /// account's whole spendable balance in `sourcePool` (minus the ZIP-317 fee) to a single
    /// recipient, entirely outside the migration engine -- the returned proposal is an ORDINARY
    /// proposal, held by the caller like any other transfer. An Orchard sweep never draws on
    /// Sapling funds; a Sapling sweep spends spendable Sapling notes only.
    ///
    /// - Parameter accountUUID: index of the given account.
    /// - Parameter recipient: the account's own unified address, which receives the swept value.
    /// - Parameter sourcePool: the pool to sweep.
    /// - Throws: `rustProposeSendMaxTransfer`, `rustProposalScanRequired`,
    ///   `rustProposalInsufficientFunds`, or `rustProposalTransactionTooLarge` for a sweep over the relay
    ///   limit of ZIP 273. A Sapling sweep that cannot fit one transaction throws
    ///   `rustProposalTransactionTooLarge` or `rustProposalShieldedActionLimitExceeded`.
    func proposeImmediateMigrationSweep(
        accountUUID: AccountUUID,
        recipient: UnifiedAddress,
        sourcePool: MigrationSourcePool
    ) async throws -> FfiProposal

    /// Pre-signs and persists every transfer in `schedule` (a no-op when a matching non-terminal
    /// run is already stored — the normal case, since the note-split submission commits the run).
    /// Only `schedule.proposalHandle` crosses to the native side — the schedule's display fields
    /// are never echoed back. Any subsequent propose/prepare call for the same account supersedes
    /// previously returned proposal handles — commit calls carrying an older handle throw
    /// `migrationPlanStale`. A fresh commit signs exactly the cached plan the handle identifies;
    /// the resume/no-op case does not consult the handle (the stored run is durable, already
    /// handle-verified state).
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is signed or stored) unless the backend's upgrade-gate bypass is on;
    ///   `migrationPlanStale` when nothing is committed and the identified plan is missing
    ///   (process restart) or superseded by a later propose/prepare call — re-propose and
    ///   re-display the new schedule before retrying; `rustMigrationSignAndStoreSchedule` for
    ///   other rust-layer errors.
    func migrationSignAndStoreSchedule(
        _ schedule: MigrationSchedule,
        usk: UnifiedSpendingKey,
        for account: AccountUUID
    ) async throws

    /// Proves the NAMED migration transactions — the batch a prior
    /// ``migrationAdvanceStep(for:estimatedTip:)`` call returned as its
    /// ``MigrationAdvanceStep/prove(transactions:)`` step — persisting each proof, and returns a
    /// ``MigrationProveOutcome``: how many were proved (`0` is the ordinary "nothing left to prove
    /// right now" answer) and THE TXIDS OF THE PREPARATIONS it proved.
    ///
    /// The txids are the handoff to ``migrationTakePreparation(txid:submissionServerHeight:for:)``: a proved preparation
    /// is submitted through the caller's ordinary raw-transaction machinery. Transfers are never
    /// named — they are delivered by the drive's broadcast instruction alone.
    ///
    /// This NEVER asks the engine what to prove: `migrationAdvanceStep` is the top-level call and
    /// every executor is subservient to it, so there is no proving to do without having first been
    /// instructed what to prove. Whether a candidate is worth proving at all, and whether a due
    /// broadcast outranks proving this session, were settled by the advance that issued the batch.
    ///
    /// Per row: a transaction that is no longer awaiting its proof is SKIPPED, so acting on a
    /// stale batch is safe (the engine re-offers whatever it has not recorded on the next
    /// advance); so is one whose anchor the wallet cannot resolve yet, which a later call retries.
    /// Safe to run on any schedule, including mid-sync — but call it as the wallet scans, NOT when
    /// about to broadcast: proving is expensive, and the delivery lane deliberately does none.
    ///
    /// `maxProofs` bounds how many proofs this call PRODUCES — the caller's session budget, since
    /// each proof is seconds of CPU. Skips do not count against it (that is the rust executor's
    /// own rule), so a bounded call always spends its whole budget on rows that actually needed
    /// proving. A budget below `1` proves nothing; the executor in front of this rejects that as a
    /// caller bug rather than silently no-op'ing.
    /// - Throws: `migrationProvingUnavailable` when proving fails for a non-transient reason;
    ///   `rustMigrationProveTransactions` for other rust-layer errors.
    func migrationProveTransactions(
        ids: [UInt32],
        maxProofs: Int,
        for account: AccountUUID
    ) async throws -> MigrationProveOutcome

    /// Serves the PROVED PREPARATION with `txid` for submission — the retrieval half of the
    /// handoff ``migrationProveTransactions(ids:maxProofs:for:)`` opens by returning the
    /// preparations' txids.
    ///
    /// A proved preparation is a complete PCZT, so its submission is the caller's ORDINARY path,
    /// not the engine's delivery ceremony: preparations are ZIP 318-exempt and the engine's own
    /// contract is that a preparation is broadcast as soon as it is proved. Submit the returned
    /// ``PreparedMigrationTransfer/pczt`` — a FINALIZED CONSENSUS TRANSACTION, submittable as-is —
    /// through whatever machinery already submits raw transactions, then close the loop with
    /// ``migrationRecordTransferResult(transferId:result:for:)`` under the returned
    /// ``PreparedMigrationTransfer/id`` — the ENGINE TRANSFER ID, so the caller keeps no identity
    /// of its own. (The `Synchronizer` surface wraps that last step as
    /// `recordMigrationPreparationBroadcast(accountUUID:_:result:)`, which gates it on the id
    /// naming a preparation.) The WALLET's own record needs no separate call: it bound at
    /// retrieval, below.
    ///
    /// THIS IS THE TAKE SEAM, NOT A BYTE READ: the retrieval goes through the store's atomic
    /// broadcast seam, so the wallet's own record of the transaction binds AT RETRIEVAL, in the
    /// same database transaction that hands the bytes back. It is idempotent — a consumer that
    /// crashed between retrieving and submitting re-retrieves the same bytes over the same record.
    /// Retrieved-but-never-submitted is therefore a bounded, engine-modelled state: the record is
    /// idempotent, the preparation carries a ZIP 203 expiry, and an unsubmitted row surfaces
    /// through the ordinary attention path once it expires.
    ///
    /// THE PREPARATION IS CHECKED BEFORE THE SEAM, so a preparation that cannot be valid in the next
    /// block is never recorded in the wallet. The next block is the one after the higher of the
    /// wallet's chain tip and `submissionServerHeight`, the latest block height of the server the
    /// caller reads it from; the preparation must be built for that block's consensus branch and not
    /// have expired by it. Valid committed work can continue before activation; the scheduling
    /// bypass never bypasses branch, expiry or height checks. A run that has ended serves nothing.
    /// - Parameters:
    ///   - txid: a txid ``MigrationProveOutcome/preparationTxids`` named, in the SDK's raw/internal
    ///     byte order.
    ///   - submissionServerHeight: the latest block height the server the preparation will be
    ///     submitted to reported, read just before this call.
    /// - Throws: `migrationProvingUnavailable` when the stored artifact cannot be turned into
    ///   servable bytes; `migrationSubmissionRefused` when the preparation cannot be valid in the
    ///   next block; `rustMigrationTakePreparation` otherwise — for a txid naming a TRANSFER
    ///   (transfers are served by the drive's broadcast instruction alone), for a txid the stored
    ///   run does not carry, for a run that has ended, for a negative `submissionServerHeight`, and
    ///   for the readiness refusal of a preparation that is not proved, which a caller discharges by
    ///   proving again rather than retrying this.
    func migrationTakePreparation(
        txid: Data,
        submissionServerHeight: BlockHeight,
        for account: AccountUUID
    ) async throws -> PreparedMigrationTransfer

    /// Serves the transaction `id` for broadcast — the instruction a prior
    /// ``migrationAdvanceStep(for:estimatedTip:)`` call returned as its
    /// ``MigrationAdvanceStep/broadcast(id:)`` step.
    ///
    /// This NEVER asks the engine what to serve: `migrationAdvanceStep` is the top-level call and
    /// every executor is subservient to it, so there is no broadcast to make without having first
    /// been instructed to make it. The re-spread, the satisfiability verification and the dueness
    /// judgement all happened in the advance that issued the instruction.
    ///
    /// The serve goes through the store's atomic broadcast seam: the transaction is finalized,
    /// extracted, and recorded in the wallet's own tables in the same database transaction that
    /// hands the bytes back, so the wallet's record binds at the broadcast ATTEMPT. The returned
    /// ``PreparedMigrationTransfer/pczt`` is therefore the FINALIZED CONSENSUS TRANSACTION,
    /// submittable as-is. Retrying a failed submission re-serves the same transaction over the
    /// same record.
    ///
    /// THE TRANSACTION IS CHECKED BEFORE THE SEAM, so a transaction that cannot be valid in the next
    /// block is never recorded in the wallet. The next block is the one after the higher of the
    /// wallet's chain tip and `submissionServerHeight`, the latest block height of the server the
    /// transaction is about to be submitted to; it must be built for that block's consensus branch
    /// and not have expired by it. Valid committed work can continue before activation; the scheduling
    /// bypass never bypasses branch, expiry or height checks. A run that has ended serves nothing.
    /// - Parameters:
    ///   - id: the transaction the instruction named.
    ///   - submissionServerHeight: the latest block height the submission server reported, read on
    ///     the connection the transaction will go over, just before this call.
    /// - Throws: `migrationProvingUnavailable` when the stored artifact cannot be turned into
    ///   servable bytes; `migrationSubmissionRefused` when the transaction cannot be valid in the
    ///   next block; `rustMigrationTakeBroadcastTransaction` for other rust-layer errors —
    ///   including the STALENESS refusal of a row that is no longer proved-and-servable, which a
    ///   caller discharges by advancing again rather than retrying the executor, the refusal of a
    ///   run that has ended, and a negative `submissionServerHeight`.
    func migrationTakeBroadcastTransaction(
        id: UInt32,
        submissionServerHeight: BlockHeight,
        for account: AccountUUID
    ) async throws -> PreparedMigrationTransfer

    /// Records the platform's broadcast outcome for `transferId`, advancing the engine's state.
    /// - Throws: `rustMigrationRecordTransferResult` if the rust layer returns an error;
    ///           `migrationInvalidTxId` if `result` is `.success` and its `txId` does not decode
    ///           to a 32-byte transaction id.
    func migrationRecordTransferResult(
        transferId: UInt32,
        result: MigrationTransferResult,
        for account: AccountUUID
    ) async throws

    /// Records a broadcast immediate-migration sweep (an ordinary send-max transaction proposed via
    /// ``proposeImmediateMigrationSweep(accountUUID:recipient:sourcePool:)``,
    /// built entirely outside the migration engine) so the platform's migration state machine
    /// reports it: `InProgress` (0 of 1) while unmined, `Complete` once mined, or a re-offer
    /// (`NotStarted`) if it expires unmined. One row per account: a new record supersedes any
    /// previous one.
    /// - Parameter txid: the swept transaction's id, in the SDK's raw/internal byte order (32 bytes).
    /// - Throws: `migrationRecordImmediateRunInvalidTxId` if `txid` is not exactly 32 bytes (checked
    ///   before any FFI call, since the C side reads it as a fixed 32-byte buffer). Otherwise
    ///   `rustMigrationRecordImmediateRun` if the rust layer returns an error (including "no chain
    ///   tip yet" on a wallet that has never completed a sync).
    func migrationRecordImmediateRun(txid: Data, for account: AccountUUID) async throws

    /// Cancels the stored run (its pre-signed transactions are abandoned; already-broadcast ones
    /// are unaffected on-chain), clears the invalid marks, and previews a fresh schedule against
    /// the live balance for the re-confirm lane, sized the way the account is sized now — which is
    /// also how a run planned under an earlier sizing moves onto the current one.
    ///
    /// Before the upcoming network upgrade has activated (judged at the wallet's own next height, and
    /// unless the backend's upgrade-gate bypass is on) nothing is planned: the run is cancelled and
    /// the answer is ``MigrationRestartOutcome/cancelledUntilNetworkUpgrade(activationHeight:)``,
    /// a success. Otherwise it is ``MigrationRestartOutcome/replanned(_:)`` with the fresh
    /// schedule.
    /// - Throws: `rustMigrationRestartStep` if the rust layer returns an error.
    func migrationRestartStep(for account: AccountUUID) async throws -> MigrationRestartOutcome

    /// Cancels `account`'s pending run and nothing more: the stored run is persisted as cancelled
    /// and eligible advisory note reservations are released. Recorded spends still follow the wallet's
    /// expiry and scan rules, even if network submission failed or was never attempted. Its pre-signed
    /// transactions are abandoned; already-broadcast ones are unaffected on-chain and may still be
    /// mined. A plan proposed earlier can no longer be committed. Unlike ``migrationRestartStep(for:)``, which cancels the same way, no new plan
    /// is made.
    ///
    /// Never gated by the network-upgrade gate (it ends a run, it starts nothing), so the
    /// backend's upgrade-gate bypass plays no part. With no run pending the call succeeds and
    /// changes no stored run.
    /// - Throws: `rustMigrationCancelRun` if the rust layer returns an error.
    func migrationCancelRun(for account: AccountUUID) async throws

    /// Rebuilds every EXPIRED transfer of the stored migration run in place through the engine:
    /// each rebuilt transfer re-spends the SAME funding note (recovered from the expired PCZT by
    /// nullifier identity, never an equal-value substitute) on a fresh schedule — a fresh
    /// memoryless delay from the current tip, a fresh canonical expiry, and a freshly drawn
    /// boundary anchor. Passing a spending key signs each rebuilt transfer anew in-process;
    /// passing `nil` (an external-signer account, whose spend authority never exists on this
    /// device) leaves it awaiting its signature, so the `migrationCreateUnsignedTransferPczts` /
    /// `migrationStoreSignedSchedulePczts` ceremony re-serves and completes it.
    ///
    /// Returns the run's FULL transfer schedule as stored AFTER the refresh — the same shape a
    /// restart's ``MigrationRestartOutcome/replanned(_:)`` carries, here read from the persisted
    /// run (its `proposalHandle` is `0`: a stored run is durable, already handle-verified state
    /// that commit-shaped calls resume without consulting a handle). The rebuilt state persists
    /// all-or-nothing, and the returned schedule is that atomically-persisted truth for the host
    /// to re-display (a rebuilt transfer's fresh scheduled/expiry heights exist nowhere else).
    /// With nothing expired the current stored schedule comes back unchanged; with no stored run,
    /// or a terminal (completed or cancelled) one, the schedule is empty.
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is rebuilt) unless the backend's upgrade-gate bypass is on;
    ///   `rustMigrationRefreshStaleTransfers` if the rust layer returns an error — notably when an
    ///   expired transfer's funding note was spent outside the migration, where the message names
    ///   `restartCurrentMigrationStep` (cancel and re-plan) as the remedy. On any throw nothing
    ///   was persisted.
    func migrationRefreshStaleTransfers(
        usk: UnifiedSpendingKey?,
        for account: AccountUUID
    ) async throws -> MigrationSchedule

    /// Builds the whole previewed migration UNSIGNED for an external signer — the run is created
    /// by this call, with every transaction persisted awaiting its signature — and returns the
    /// preparation (note-split) subset of the PCZTs for the signing ceremony. The transfer subset
    /// of the same build is served by `migrationCreateUnsignedTransferPczts`. Resumes a stored
    /// non-terminal run; replaces a terminal one (the sequential-runs path). Only
    /// `schedule.proposalHandle` crosses to the native side: the run is built from exactly the
    /// cached plan the user-reviewed schedule identifies.
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is built) unless the backend's upgrade-gate bypass is on; `migrationPlanStale`
    ///   when the identified plan is missing (process restart) or superseded by a later
    ///   propose/prepare call — re-propose and re-display;
    ///   `rustMigrationCreateUnsignedNoteSplitPczt` for other rust-layer errors.
    func migrationCreateUnsignedNoteSplitPczts(
        for schedule: MigrationSchedule,
        for account: AccountUUID
    ) async throws -> [MigrationUnsignedTransferPczt]

    /// Applies the ceremony's signatures to the run's preparation (note-split) transactions,
    /// all-or-nothing: every element must match a stored transaction awaiting its signature or
    /// nothing is persisted. Returns a STORAGE RECEIPT for the first preparation transaction (its
    /// `txid` is zeroed — the broadcastable, proven value is served by the delivery lane).
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is stored) unless the backend's upgrade-gate bypass is on;
    ///   `rustMigrationStoreSignedNoteSplitPczt` if the rust layer returns an error.
    func migrationStoreSignedNoteSplitPczts(
        _ signed: [MigrationSignedTransferPczt],
        for account: AccountUUID
    ) async throws -> PreparedMigrationTransfer

    /// Serves the TRANSFER subset of the unsigned build for the signing ceremony (see
    /// `migrationCreateUnsignedNoteSplitPczts` — the run and every unsigned transaction already
    /// exist, so the normal path here is the handle-free resume of the stored run;
    /// `schedule.proposalHandle` only gates the fresh-build case where this call is the one
    /// creating the run).
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is built) unless the backend's upgrade-gate bypass is on; `migrationPlanStale`
    ///   when nothing is committed and the identified plan is missing or superseded — re-propose
    ///   and re-display; `rustMigrationCreateUnsignedTransferPczts` for other rust-layer errors.
    func migrationCreateUnsignedTransferPczts(
        for schedule: MigrationSchedule,
        for account: AccountUUID
    ) async throws -> [MigrationUnsignedTransferPczt]

    /// Accepts the full set of externally signed transfer PCZTs (all-or-nothing) and, if every
    /// staged transfer is matched exactly, persists the committed schedule.
    /// - Throws: `migrationPausedUntilNetworkUpgrade` before the upcoming network upgrade has activated
    ///   (nothing is stored) unless the backend's upgrade-gate bypass is on;
    ///   `rustMigrationStoreSignedSchedulePczts` if the rust layer returns an error.
    func migrationStoreSignedSchedulePczts(_ signed: [MigrationSignedTransferPczt], for account: AccountUUID) async throws

    // MARK: - Ironwood migration: Keystone batch-signing UR bridge
    //
    // Pure PCZT/UR operations over caller-held bytes -- no wallet database, no migration engine,
    // no account. Bridges the migration ceremony's PCZTs to a Keystone hardware signer over an
    // animated multi-part QR UR.

    /// Builds the animated multi-part QR frames for a Keystone batch-signing request covering
    /// every PCZT in `pczts`, in the given order (preparation PCZTs first, then transfer PCZTs).
    ///
    /// Every PCZT is redacted for the batch-Signer role INSIDE this call before it reaches the
    /// wire -- the signing firmware rejects a batch request carrying a pre-existing spend
    /// authorization signature. Callers must NOT pre-redact, and must retain their own
    /// unredacted `pczts`: those unredacted bytes, in this SAME order, are what
    /// `migrationKeystoneApplyBatchSignatures(pczts:batchSignResponse:)` applies the device's
    /// signatures onto (the response's signatures are aligned by position, not by any id embedded
    /// in the wire format).
    /// - Parameters:
    ///   - requestId: an opaque correlation token (e.g. a UUID's bytes), round-tripped by the
    ///     device and checked in `migrationKeystoneDecodeSignBatchPart(_:expectedRequestId:)` to
    ///     reject a scan of an unrelated/stale response.
    ///   - pczts: the unsigned PCZTs to include, preparation-then-transfer, schedule order.
    ///   - maxFragmentLen: the maximum byte length of each animated QR frame's payload.
    /// - Returns: the QR frame strings, in wire fragment order.
    /// - Throws: `rustMigrationKeystoneBuildSignBatchQrParts` if the rust layer returns an error.
    func migrationKeystoneBuildSignBatchQrParts(
        requestId: Data,
        pczts: [MigrationUnsignedTransferPczt],
        maxFragmentLen: Int
    ) async throws -> [String]

    /// Discards any in-flight multi-part Keystone sign-batch-response scan session. Callers
    /// should invoke this on scan-screen entry, on retry, and on exit, so a new attempt always
    /// starts from a clean slate regardless of how a previous attempt ended (cancel, back button,
    /// mid-stream error). Infallible: only one decode session exists at a time.
    func migrationKeystoneResetSignBatchDecoder() async

    /// Feeds one scanned QR frame into the active (or a freshly started) Keystone
    /// sign-batch-response decode session.
    /// - Parameters:
    ///   - part: the scanned QR frame's raw string payload.
    ///   - expectedRequestId: must match the decoded response's own request id once complete, or
    ///     this throws (a scan of an unrelated/stale response) instead of silently accepting it.
    /// - Throws: `rustMigrationKeystoneDecodeSignBatchPart` if the rust layer returns an error
    ///   (including a request-id mismatch at completion).
    func migrationKeystoneDecodeSignBatchPart(
        _ part: String,
        expectedRequestId: Data
    ) async throws -> KeystoneBatchDecodeResult

    /// Applies the ceremony's Keystone batch signatures to `pczts`, positionally -- `pczts` MUST
    /// be the SAME PCZTs, in the SAME order, passed to
    /// `migrationKeystoneBuildSignBatchQrParts(requestId:pczts:maxFragmentLen:)` (the SAME
    /// unredacted bytes retained from that call). `batchSignResponse` is the completed
    /// `KeystoneBatchDecodeResult.data`. The device response is signatures-only -- no PCZT is
    /// echoed back -- so this reconstructs each signed PCZT from the caller-held unsigned bytes
    /// plus the response's signatures.
    /// - Returns: one signed PCZT per element of `pczts`, in the same order.
    /// - Throws: `rustMigrationKeystoneApplyBatchSignatures` if the rust layer returns an error
    ///   (including a signature-count mismatch against `pczts`).
    func migrationKeystoneApplyBatchSignatures(
        pczts: [MigrationUnsignedTransferPczt],
        batchSignResponse: Data
    ) async throws -> [MigrationSignedTransferPczt]
}

/// An explicit capability for backends that can read durable, unmasked balances directly from the
/// wallet database. Keeping this separate from `ZcashRustBackendWelding` prevents alternate
/// backends and test doubles from silently manufacturing local balances from the masked summary.
protocol LocalBalanceProviding {
    func getWalletSummaryWithLocalBalances() async throws -> (
        summary: WalletSummary?,
        localBalances: [AccountUUID: AccountBalance]
    )

    func getLocalAccountBalances() async throws -> [AccountUUID: AccountBalance]
}

extension ZcashRustBackendWelding {
    func migrationAdvanceStep(
        for account: AccountUUID,
        estimatedTip: BlockHeight?
    ) async throws -> MigrationAdvance? {
        try await migrationAdvanceStep(for: account)
    }
}
