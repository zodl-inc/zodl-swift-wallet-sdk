import Foundation

/// Gateway RPC operations, independent of the transport used to reach the relay.
/// The provider owns route selection, connection reuse and network validation.
final class OHTTPGatewayService: LightWalletService {
    var connectionStateChange: ((ConnectionState, ConnectionState) -> Void)?
    private let clientForMode: (ServiceMode) async throws -> OHTTPGRPCClient

    init(clientForMode: @escaping (ServiceMode) async throws -> OHTTPGRPCClient) {
        self.clientForMode = clientForMode
    }

    /// The range RPC stays injectable so returned wire blocks can be validated offline.
    var blockRangeRPC: (OHTTPGRPCClient, BlockRange) async throws -> [CompactBlock] = { client, range in
        try await client.serverStreaming(
            path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetBlockRange",
            request: range
        )
    }

    var latestBlockRPC: (OHTTPGRPCClient, ChainSpec) async throws -> BlockID = { client, spec in
        try await client.unary(path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetLatestBlock", request: spec)
    }
    var transactionRPC: (OHTTPGRPCClient, TxFilter) async throws -> RawTransaction = { client, filter in
        try await client.unary(path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetTransaction", request: filter)
    }
    var utxosRPC: (OHTTPGRPCClient, GetAddressUtxosArg) async throws -> [GetAddressUtxosReply] = { client, args in
        try await client.serverStreaming(path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetAddressUtxosStream", request: args)
    }

    /// The longest `GetBlockRange` span asked of the gateway in one exchange (ZIP "Deployment": the
    /// client's span is 2 000 blocks); a longer range is fetched in halves.
    private static let maximumSpan = 2000

    /// Below this many blocks a `GetBlockRange` refused with INVALID_ARGUMENT is not split any further:
    /// the gateway's span limit (reference 10 000 blocks) is above it, so the refusal has another cause.
    private static let minimumSplitSpan = 1000

    /// The blocks `start...end`, in halves while the span is above `maximumSpan` or when the gateway
    /// refuses it with INVALID_ARGUMENT (its own span limit).
    private func fetchBlocks(_ client: OHTTPGRPCClient, from start: BlockHeight, to end: BlockHeight) async throws -> [CompactBlock] {
        if end - start >= Self.maximumSpan {
            return try await fetchHalves(client, from: start, to: end)
        }
        do {
            return try await blockRangeRPC(client, BlockRange(startHeight: start, endHeight: end))
        } catch LightWalletServiceError.failed(let code, _) where code == OHTTPGRPCStatus.invalidArgument && end - start >= Self.minimumSplitSpan {
            return try await fetchHalves(client, from: start, to: end)
        }
    }

    private func fetchHalves(_ client: OHTTPGRPCClient, from start: BlockHeight, to end: BlockHeight) async throws -> [CompactBlock] {
        let middle = start + (end - start) / 2
        let lower = try await fetchBlocks(client, from: start, to: middle)
        let upper = try await fetchBlocks(client, from: middle + 1, to: end)
        return lower + upper
    }

    // MARK: - LightWalletService Protocol

    func getInfo(mode: ServiceMode) async throws -> LightWalletdInfo {
        let client = try await self.clientForMode(mode)

        do {
            let info: LightdInfo = try await client.unary(
                path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetLightdInfo",
                request: Empty()
            )
            return info
        } catch {
            let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
            throw ZcashError.serviceGetInfoFailed(serviceError)
        }
    }

    func latestBlock(mode: ServiceMode) async throws -> BlockID {
        let client = try await self.clientForMode(mode)

        do {
            return try await latestBlockRPC(client, ChainSpec())
        } catch {
            let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
            throw ZcashError.serviceLatestBlockFailed(serviceError)
        }
    }

    func latestBlockHeight(mode: ServiceMode) async throws -> BlockHeight {
        do {
            let blockID = try await latestBlock(mode: mode)
            guard let height = BlockHeight(serverHeight: blockID.height) else {
                throw LightWalletServiceError.generalError(message: "The server reported a latest block with a height the SDK can't use.")
            }
            return height
        } catch {
            throw ZcashError.serviceLatestBlockHeightFailed(error.mapToServiceError())
        }
    }
}

extension OHTTPGatewayService {
    func blockRange(_ range: CompactBlockRange, mode: ServiceMode) throws -> AsyncThrowingStream<ZcashCompactBlock, Error> {
        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let client = try await self.clientForMode(mode)

                    let blocks = try await self.fetchBlocks(client, from: range.lowerBound, to: range.upperBound)

                    for block in blocks {
                        continuation.yield(try ZcashCompactBlock(compactBlock: block))
                    }
                    continuation.finish()
                } catch {
                    let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
                    continuation.finish(throwing: ZcashError.serviceBlockRangeFailed(serviceError))
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    func submit(spendTransaction: Data, mode: ServiceMode) async throws -> LightWalletServiceResponse {
        let client = try await self.clientForMode(mode)

        do {
            var transaction = RawTransaction()
            transaction.data = spendTransaction
            let response: SendResponse = try await client.unary(
                path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/SendTransaction",
                request: transaction
            )
            return response
        } catch {
            let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
            throw ZcashError.serviceSubmitFailed(serviceError)
        }
    }

    func fetchTransaction(txId: Data, mode: ServiceMode) async throws -> (tx: ZcashTransaction.Fetched?, status: TransactionStatus) {
        let client = try await self.clientForMode(mode)

        var txFilter = TxFilter()
        txFilter.hash = txId

        do {
            let rawTx = try await transactionRPC(client, txFilter)

            return ZcashTransaction.Fetched.returned(rawID: txId, raw: rawTx.data, atServerHeight: rawTx.height)
        } catch let error as LightWalletServiceError {
            // Map specific error messages to txidNotRecognized
            if case .failed(let code, let message) = error {
                if code == 5 || // NOT_FOUND
                    message.contains("Transaction not found") ||
                    message.contains("No such mempool or main chain transaction") ||
                    message.contains("No such mempool or blockchain transaction") {
                    return (tx: nil, .txidNotRecognized)
                }
            }
            throw ZcashError.serviceFetchTransactionFailed(error)
        } catch {
            let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
            throw ZcashError.serviceFetchTransactionFailed(serviceError)
        }
    }

    func fetchUTXOs(for tAddress: String, height: BlockHeight, mode: ServiceMode) throws -> AsyncThrowingStream<UnspentTransactionOutputEntity, Error> {
        return try fetchUTXOs(for: [tAddress], height: height, mode: mode)
    }

    func fetchUTXOs(
        for tAddresses: [String],
        height: BlockHeight,
        mode: ServiceMode
    ) throws -> AsyncThrowingStream<UnspentTransactionOutputEntity, Error> {
        guard !tAddresses.isEmpty else {
            return AsyncThrowingStream { continuation in continuation.finish() }
        }

        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let client = try await self.clientForMode(mode)

                    var args = GetAddressUtxosArg()
                    args.addresses = tAddresses
                    args.startHeight = UInt64(height)

                    let replies = try await self.utxosRPC(client, args)

                    for reply in replies {
                        let utxo = try UTXO(reply: reply)
                        continuation.yield(utxo)
                    }
                    continuation.finish()
                } catch {
                    let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
                    continuation.finish(throwing: ZcashError.serviceFetchUTXOsFailed(serviceError))
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    func blockStream(
        startHeight: BlockHeight,
        endHeight: BlockHeight,
        mode: ServiceMode
    ) throws -> AsyncThrowingStream<ZcashCompactBlock, Error> {
        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let client = try await self.clientForMode(mode)

                    let blocks = try await self.fetchBlocks(client, from: startHeight, to: endHeight)

                    for block in blocks {
                        continuation.yield(try ZcashCompactBlock(compactBlock: block))
                    }
                    continuation.finish()
                } catch {
                    let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
                    continuation.finish(throwing: ZcashError.serviceBlockStreamFailed(serviceError))
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}

extension OHTTPGatewayService {
    /// Mempool long poll over OHTTP. The gateway ends it with grpc-status: 0 after ~25 seconds
    /// without messages, which the caller treats as "poll again later", not an error.
    func getMempoolStream() throws -> AsyncThrowingStream<RawTransaction, Error> {
        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let client = try await self.clientForMode(.direct)

                    let empty = Empty()
                    let stream: AsyncThrowingStream<RawTransaction, Error> = try await client.serverStreamingIncremental(
                        path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetMempoolStream",
                        request: empty
                    )

                    for try await rawTx in stream {
                        continuation.yield(rawTx)
                    }
                    continuation.finish()
                } catch {
                    let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
                    continuation.finish(throwing: ZcashError.serviceGetMempoolStreamFailed(serviceError))
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    func getSubtreeRoots(_ request: GetSubtreeRootsArg, mode: ServiceMode) throws -> AsyncThrowingStream<SubtreeRoot, Error> {
        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let client = try await self.clientForMode(mode)

                    let roots: [SubtreeRoot] = try await client.serverStreaming(
                        path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetSubtreeRoots",
                        request: request
                    )

                    for root in roots {
                        continuation.yield(root)
                    }
                    continuation.finish()
                } catch {
                    let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
                    continuation.finish(throwing: ZcashError.serviceSubtreeRootsStreamFailed(serviceError))
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    func getTreeState(_ id: BlockID, mode: ServiceMode) async throws -> TreeState {
        let client = try await self.clientForMode(mode)

        return try await client.unary(
            path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetTreeState",
            request: id
        )
    }

    func getTaddressTransactions(_ request: TransparentAddressBlockFilter, mode: ServiceMode) throws -> AsyncThrowingStream<RawTransaction, Error> {
        return AsyncThrowingStream { continuation in
            let task = Task {
                do {
                    let client = try await self.clientForMode(mode)

                    let transactions: [RawTransaction] = try await client.serverStreaming(
                        path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetTaddressTxids",
                        request: request
                    )

                    for tx in transactions {
                        continuation.yield(tx)
                    }
                    continuation.finish()
                } catch {
                    let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
                    continuation.finish(throwing: ZcashError.serviceGetTaddressTxidsFailed(serviceError))
                }
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}

extension OHTTPGatewayService {
    // MARK: - Transparent-address checks

    // The wallet half (which address, its range, the storing) is `TransparentAddressWalletStore`; the server
    // half rides the OHTTP transport like every other RPC, so these never reach the Tor gRPC connector. In
    // Tor mode the synchronizers ask for `.uniqueTor`: each wallet-identifying call gets its own circuit.
    //
    // The two wallet steps of a single-use check (the address due, then the back-off after a check that
    // found nothing) are separate database handles around the network call, each reading the chain height
    // anew. The Tor path does both inside one handle, but outside a transaction too, so nothing is lost:
    // only the chain height the back-off is computed from may be a little newer here. Accepted as is.
    func checkSingleUseTransparentAddresses(
        dbData: (String, UInt),
        networkType: NetworkType,
        accountUUID: AccountUUID,
        mode: ServiceMode
    ) async throws -> TransparentAddressCheckResult {
        let client = try await self.clientForMode(mode)

        guard let due = try await TransparentAddressWalletStore.singleUseAddressToCheck(
            dbData: dbData,
            networkType: networkType,
            accountUUID: accountUUID
        ) else {
            return .notFound
        }
        let found = try await storeTransactions(
            client,
            of: due.address,
            from: due.startHeight,
            to: due.endHeight,
            dbData: dbData,
            networkType: networkType
        )
        if !found {
            try await TransparentAddressWalletStore.scheduleNextSingleUseAddressCheck(
                address: due.address,
                dbData: dbData,
                networkType: networkType,
                accountUUID: accountUUID
            )
        }
        return found ? .found(due.address) : .notFound
    }

    // swiftlint:disable:next function_parameter_count
    func updateTransparentAddressTransactions(
        address: String,
        start: BlockHeight,
        end: BlockHeight,
        dbData: (String, UInt),
        networkType: NetworkType,
        mode: ServiceMode
    ) async throws -> TransparentAddressCheckResult {
        let client = try await self.clientForMode(mode)

        // A negative end is open-ended, as `zcashlc_tor_lwd_conn_update_transparent_address_transactions` reads it.
        let found = try await storeTransactions(client, of: address, from: start, to: end < 0 ? nil : end, dbData: dbData, networkType: networkType)
        return found ? .found(address) : .notFound
    }

    func fetchUTXOsByAddress(
        address: String,
        dbData: (String, UInt),
        networkType: NetworkType,
        accountUUID: AccountUUID,
        mode: ServiceMode
    ) async throws -> TransparentAddressCheckResult {
        let client = try await self.clientForMode(mode)

        guard let start = try await TransparentAddressWalletStore.utxoStartHeight(
            address: address,
            dbData: dbData,
            networkType: networkType,
            accountUUID: accountUUID
        ) else {
            return .notFound
        }

        var args = GetAddressUtxosArg()
        args.addresses = [address]
        args.startHeight = UInt64(start)
        let replies: [GetAddressUtxosReply]
        do {
            replies = try await client.serverStreaming(
                path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetAddressUtxosStream",
                request: args
            )
        } catch {
            let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
            throw ZcashError.serviceFetchUTXOsFailed(serviceError)
        }
        for reply in replies {
            try await TransparentAddressWalletStore.store(reply, dbData: dbData, networkType: networkType)
        }
        return replies.isEmpty ? .notFound : .found(address)
    }

    /// Fetches the transactions of `address` mined from `start` to `end` (nil: the chain tip) through
    /// `client`, stores each in the wallet, and returns whether there was one.
    // swiftlint:disable:next function_parameter_count
    private func storeTransactions(
        _ client: OHTTPGRPCClient,
        of address: String,
        from start: BlockHeight,
        to end: BlockHeight?,
        dbData: (String, UInt),
        networkType: NetworkType
    ) async throws -> Bool {
        var filter = TransparentAddressBlockFilter()
        filter.address = address
        filter.range = BlockRange(startHeight: start, endHeight: end)
        let transactions: [RawTransaction]
        do {
            transactions = try await client.serverStreaming(
                path: "/cash.z.wallet.sdk.rpc.CompactTxStreamer/GetTaddressTxids",
                request: filter
            )
        } catch {
            let serviceError = error as? LightWalletServiceError ?? LightWalletServiceError.genericError(error: error)
            throw ZcashError.serviceGetTaddressTxidsFailed(serviceError)
        }
        for transaction in transactions {
            try await TransparentAddressWalletStore.store(transaction, dbData: dbData, networkType: networkType)
        }
        return !transactions.isEmpty
    }

    func closeConnections() async {
        // Connection ownership belongs to the injected transport provider.
    }
}
