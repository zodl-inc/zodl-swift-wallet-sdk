import Foundation

/// Builds relay clients without owning a Tor runtime or choosing a circuit.
final class OHTTPClientFactory {
    private let gatewayHost: String
    private let gatewayRelayURL: String?
    private let singleCallTimeoutMS: Int64
    private let streamingCallTimeoutMS: Int64
    let networkType: NetworkType

    /// Test-only overrides for the direct relay transport and signed key configuration.
    var testClearnetSender: OHTTPTransport.HTTPSender?
    var testClearnetStreamSender: OHTTPTransport.StreamSender?
    var testKeyVerifier: OHTTPTransport.KeyVerifier?

    init(
        endpoint: LightWalletEndpoint,
        singleCallTimeout: Int64? = nil,
        streamingCallTimeout: Int64? = nil,
        networkType: NetworkType
    ) {
        gatewayHost = endpoint.host
        gatewayRelayURL = try? OHTTPEndpoints.relayURL(for: endpoint.host)
        singleCallTimeoutMS = singleCallTimeout ?? endpoint.singleCallTimeoutInMillis
        streamingCallTimeoutMS = streamingCallTimeout ?? endpoint.streamingCallTimeoutInMillis
        self.networkType = networkType
    }

    var isConfigured: Bool { gatewayRelayURL != nil }

    /// Also checked before reusing a pooled client, since gateway configuration can change.
    func validateGateway() throws {
        guard isConfigured else {
            throw OHTTPError.transportError("Missing OHTTP gateway configuration")
        }
        try OHTTPEndpoints.checkGatewayNetwork(host: gatewayHost, network: networkType)
    }

    func directClient() throws -> OHTTPGRPCClient {
        let httpSender: OHTTPTransport.HTTPSender = testClearnetSender ?? { request, maxBytes in
            let (data, response) = try await OHTTPTransport.boundedDataWithDeadline(
                for: request,
                maxBytes: maxBytes,
                deadlineSeconds: Double(try SubmissionBudget.current?.remainingMilliseconds() ?? 100_000) / 1000
            )
            guard let httpResponse = response as? HTTPURLResponse else {
                throw OHTTPError.transportError("Invalid response type")
            }
            return (data, httpResponse)
        }
        let streamSender: OHTTPTransport.StreamSender = testClearnetStreamSender ?? { request, maxBytes in
            try await OHTTPTransport.streamedData(for: request, maxBytes: maxBytes)
        }
        return try client(viaTor: false, httpSender: httpSender, streamSender: streamSender)
    }

    /// Routing callers validate the gateway before selecting a circuit or reusing a client.
    func client(
        viaTor: Bool,
        httpSender: @escaping OHTTPTransport.HTTPSender,
        streamSender: @escaping OHTTPTransport.StreamSender
    ) throws -> OHTTPGRPCClient {
        guard let relayURL = gatewayRelayURL else {
            throw OHTTPError.transportError("Missing OHTTP gateway configuration")
        }
        let effectiveStreamSender: OHTTPTransport.StreamSender
        if OHTTPHealthProbe.budget != nil {
            effectiveStreamSender = { request, maxBytes in
                var request = request
                if let budget = OHTTPHealthProbe.budget { request.timeoutInterval = Double(try budget.remainingMilliseconds()) / 1000 }
                let (body, response) = try await httpSender(request, maxBytes)
                return OHTTPOuterStream(
                    status: response.statusCode,
                    contentType: response.value(forHTTPHeaderField: "Content-Type"),
                    retryAfter: response.value(forHTTPHeaderField: "Retry-After"),
                    body: AsyncThrowingStream { continuation in
                        continuation.yield(body)
                        continuation.finish()
                    }
                )
            }
        } else { effectiveStreamSender = streamSender }

        let transport = OHTTPTransport(
            gatewayHost: gatewayHost,
            relayURL: relayURL,
            clientTraceIdPrefix: OHTTPEndpoints.effectiveClientTraceIdPrefix,
            walletNetwork: networkType,
            testKeyVerifier: testKeyVerifier,
            viaTor: viaTor,
            streamSender: effectiveStreamSender,
            httpSender: httpSender
        )

        return OHTTPGRPCClient(
            authority: gatewayHost,
            transport: transport,
            singleCallTimeoutMS: Int(singleCallTimeoutMS),
            streamingCallTimeoutMS: Int(streamingCallTimeoutMS)
        )
    }
}
