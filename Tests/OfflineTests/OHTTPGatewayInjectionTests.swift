import Foundation
import XCTest
@testable import ZODLSwiftWalletSDK

final class OHTTPGatewayInjectionTests: XCTestCase {
    override func setUp() {
        super.setUp()
        OHTTPTestSupport.installExampleConfiguration()
    }

    func testFactoryReturnsConfiguredGatewayWithSharedClient() async throws {
        let flags = SDKFlags(torEnabled: true, exchangeRateEnabled: false)
        let service = try XCTUnwrap(Dependencies.makeLightWalletService(
            endpoint: LightWalletEndpoint(address: OHTTPTestSupport.testnetHost, port: 443, secure: true),
            torClient: TorClient(torDir: FileManager.default.temporaryDirectory),
            sdkFlags: flags,
            networkType: .testnet
        ) as? OHTTPGatewayService)
        var clients: [OHTTPGRPCClient] = []
        service.latestBlockRPC = { client, _ in
            clients.append(client)
            var block = BlockID()
            block.height = 123
            return block
        }
        // The provider must observe the shared flags, including changes after construction.
        await flags.torFlagUpdate(false)
        let firstHeight = try await service.latestBlockHeight(mode: .direct)
        let secondHeight = try await service.latestBlockHeight(mode: .direct)
        XCTAssertEqual(firstHeight, 123)
        XCTAssertEqual(secondHeight, 123)
        XCTAssertEqual(clients.count, 2)
        if clients.count == 2 { XCTAssertTrue(clients[0] === clients[1]) }
        await service.closeConnections()
    }
}
