import Foundation

/// Preserves the full SDK's runtime Tor policy and circuit-specific client reuse.
final class TorOHTTPClientProvider {
    private let clients = OHTTPClientPool()
    private let factory: OHTTPClientFactory
    private let sdkFlags: SDKFlags?
    private let torClient: TorClient

    /// Test-only overrides observe which isolated Tor client carries each relay request.
    var testTorSender: ((TorClient) -> OHTTPTransport.HTTPSender)?
    var testTorStreamSender: ((TorClient) -> OHTTPTransport.StreamSender)?

    init(factory: OHTTPClientFactory, tor: TorClient, sdkFlags: SDKFlags? = nil) {
        self.factory = factory
        torClient = tor
        self.sdkFlags = sdkFlags
    }

    /// A gateway is only ever reached through its relay, whatever the mode: a Tor mode, or `.direct` while
    /// Tor is enabled, puts the relay leg on Tor, never on a plain connection to the gateway host. The Tor
    /// circuit follows the mode: `.direct` and `.defaultTor` (block ranges, tree states, chain tip) share
    /// one circuit, each `.torInGroup` name has its own, and `.uniqueTor` gets a new one per call.
    func client(mode: ServiceMode) async throws -> OHTTPGRPCClient {
        try factory.validateGateway()

        let isTorEnabled = await sdkFlags?.torEnabled ?? false
        let circuit: String?
        switch mode {
        case .direct:
            circuit = isTorEnabled ? Self.sharedCircuit : nil
        case .defaultTor:
            circuit = Self.sharedCircuit
        case .torInGroup(let group):
            circuit = "group:\(group)"
        case .uniqueTor:
            circuit = nil
        }

        let viaTor = mode == .uniqueTor || circuit != nil
        if mode == .uniqueTor || SubmissionBudget.current != nil {
            return try await makeClient(viaTor: viaTor)
        }
        return try await clients.client(for: circuit) {
            try await self.makeClient(viaTor: viaTor)
        }
    }

    private func makeClient(viaTor: Bool) async throws -> OHTTPGRPCClient {
        guard viaTor else { return try factory.directClient() }
        let httpSender: OHTTPTransport.HTTPSender
        let streamSender: OHTTPTransport.StreamSender
        let isolated = (OHTTPHealthProbe.budget != nil || SubmissionBudget.current != nil) ? torClient : try await torClient.isolatedClient()
        if let testTorSender {
            httpSender = testTorSender(isolated)
        } else {
            // C-08: a sealed request is never resent (the gateway answers a repeated nonce with 409); it is
            // tried again, on a new circuit, only when it failed before any of it was sent.
            // Rely on the native Tor timeout (the wrapper cannot interrupt a synchronous FFI call).
            httpSender = { request, maxBytes in
                if let budget = SubmissionBudget.current {
                    return try await isolated.httpRequestSentOnce(
                        for: request,
                        maxBytes: maxBytes,
                        timeoutMilliseconds: budget.remainingMilliseconds()
                    )
                }
                if let budget = OHTTPHealthProbe.budget {
                    return try await isolated.httpRequestSentOnce(
                        for: request,
                        maxBytes: maxBytes,
                        timeoutMilliseconds: budget.remainingMilliseconds()
                    )
                }
                return try await isolated.httpRequestSentOnce(for: request, maxBytes: maxBytes)
            }
        }
        // S1: streaming calls (mempool long poll) must also use the Tor circuit
        if let testTorStreamSender {
            streamSender = testTorStreamSender(isolated)
        } else {
            streamSender = { request, maxBytes in
                try await isolated.httpPostStream(for: request, maxBytes: maxBytes)
            }
        }
        return try factory.client(viaTor: true, httpSender: httpSender, streamSender: streamSender)
    }

    /// Health probes use a fresh client and the explicitly selected route.
    func healthInfo(viaTor: Bool) async throws -> OHTTPHealthOutcome {
        guard factory.isConfigured else { return .configurationFailure }
        let client = try await makeClient(viaTor: viaTor)
        return try await OHTTPHealthProbe.readInfo(client: client, network: factory.networkType)
    }

    private static let sharedCircuit = "shared"
}
