import Foundation
import XCTest
@testable import ZODLSwiftWalletSDK

final class OHTTPGatewayServiceTests: XCTestCase {
    private enum Failure: Error { case provider }

    private func client() -> OHTTPGRPCClient {
        OHTTPGRPCClient(
            authority: "gateway.example",
            transport: OHTTPTransport(gatewayHost: "gateway.example", relayURL: "https://relay.example"),
            singleCallTimeoutMS: 1000,
            streamingCallTimeoutMS: 1000
        )
    }

    func testUnaryUsesInjectedClientAndPreservesMode() async throws {
        let client = client()
        let service = OHTTPGatewayService { mode in
            XCTAssertEqual(mode, .torInGroup("test"))
            return client
        }
        service.latestBlockRPC = { received, _ in
            XCTAssertTrue(received === client)
            var block = BlockID()
            block.height = 123
            return block
        }
        let height = try await service.latestBlockHeight(mode: .torInGroup("test"))
        XCTAssertEqual(height, 123)
    }

    func testStreamUsesInjectedClientWithoutTorRuntime() async throws {
        let client = client()
        let service = OHTTPGatewayService { mode in
            XCTAssertEqual(mode, .direct)
            return client
        }
        var calls = 0
        service.utxosRPC = { received, request in
            XCTAssertTrue(received === client)
            XCTAssertEqual(request.addresses, ["fixture"])
            calls += 1
            return []
        }
        for try await _ in try service.fetchUTXOs(for: ["fixture"], height: 1, mode: .direct) {
            XCTFail("An empty response must not yield outputs")
        }
        XCTAssertEqual(calls, 1)
    }

    func testProviderFailureDoesNotInvokeRPCOrFallback() async {
        let service = OHTTPGatewayService { _ in throw Failure.provider }
        service.latestBlockRPC = { _, _ in
            XCTFail("The RPC must not run after provider failure")
            return BlockID()
        }
        do {
            _ = try await service.latestBlock(mode: .direct)
            XCTFail("Expected provider failure")
        } catch Failure.provider {
        } catch {
            XCTFail("Unexpected error type")
        }
    }

    func testStreamCancellationCancelsProvider() async throws {
        let started = expectation(description: "Provider entered")
        let cancelled = expectation(description: "Provider cancelled")
        let service = OHTTPGatewayService { _ in
            started.fulfill()
            do {
                try await Task.sleep(nanoseconds: 60_000_000_000)
                throw Failure.provider
            } catch is CancellationError {
                cancelled.fulfill()
                throw CancellationError()
            }
        }
        let stream = try service.fetchUTXOs(for: ["fixture"], height: 1, mode: .direct)
        let consumer = Task {
            do {
                for try await _ in stream { }
            } catch { }
        }
        await fulfillment(of: [started], timeout: 2)
        consumer.cancel()
        await fulfillment(of: [cancelled], timeout: 2)
        await consumer.value
    }

    func testMempoolStreamDecodesFragmentedGRPCResponseThroughInjectedClient() async throws {
        OHTTPTestSupport.installExampleConfiguration()
        var transaction = RawTransaction()
        transaction.data = Data([0x01, 0x02])
        transaction.height = 123
        let payload = try transaction.serializedData()
        let length = UInt32(payload.count)
        var frame = Data([0, UInt8(length >> 24), UInt8((length >> 16) & 255), UInt8((length >> 8) & 255), UInt8(length & 255)])
        frame.append(payload)
        let chunks = [Data(frame.prefix(3)), Data(frame.dropFirst(3))]
        let transport = OHTTPTransport(
            gatewayHost: OHTTPTestSupport.testnetHost,
            relayURL: "https://testnet-operator-relay.example.invalid/relay",
            testKeyVerifier: OHTTPTestSupport.makeKeyVerifier(),
            streamSender: { _, _ in
                OHTTPOuterStream(
                    status: 200,
                    contentType: "message/ohttp-chunked-res",
                    retryAfter: nil,
                    body: AsyncThrowingStream { continuation in
                        for chunk in chunks { continuation.yield(chunk) }
                        continuation.finish()
                    }
                )
            },
            streamDecoderFactory: { _ in PlaintextStreamDecoder() },
            httpSender: { request, _ in
                (OHTTPTestSupport.stubEnvelope, OHTTPTestSupport.response(for: request.url, status: 200))
            }
        )
        let client = OHTTPGRPCClient(
            authority: OHTTPTestSupport.testnetHost,
            transport: transport,
            singleCallTimeoutMS: 1000,
            streamingCallTimeoutMS: 1000
        )
        let service = OHTTPGatewayService { mode in
            XCTAssertEqual(mode, .direct)
            return client
        }
        var received: [RawTransaction] = []
        for try await message in try service.getMempoolStream() { received.append(message) }
        XCTAssertEqual(received, [transaction])
    }

    /// Replaces OHTTP decryption so the test exercises gateway delegation and actual gRPC framing.
    private final class PlaintextStreamDecoder: OHTTPStreamDecoding {
        private var headSent = false

        func push(_ bytes: Data) throws -> OHTTPStreamEvents {
            var events = OHTTPStreamEvents()
            if !headSent {
                headSent = true
                events.head = (200, [("content-type", "application/grpc")])
            }
            events.body = bytes
            return events
        }

        func finish() throws -> OHTTPStreamEvents {
            var events = OHTTPStreamEvents()
            events.trailers = [("grpc-status", "0")]
            events.end = true
            return events
        }
    }
}
