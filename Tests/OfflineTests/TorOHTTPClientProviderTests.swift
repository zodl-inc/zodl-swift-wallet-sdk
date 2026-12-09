import Foundation
import XCTest
@testable import ZODLSwiftWalletSDK

final class TorOHTTPClientProviderTests: XCTestCase {
    override func setUp() {
        super.setUp()
        OHTTPTestSupport.installExampleConfiguration()
    }

    func testRoutesKeepSeparateClientsAcrossFlagChanges() async throws {
        let runtimes = TorTestRuntimes()
        let native = TorHTTPGetNative(
            isolateRuntime: { runtimes.clone($0) },
            freeRuntime: { runtimes.free($0) }
        )
        let tor = TorClient(runtimePtr: runtimes.parent, torDir: FileManager.default.temporaryDirectory, httpGetNative: native)
        let flags = SDKFlags(torEnabled: false, exchangeRateEnabled: false)
        let factory = OHTTPClientFactory(
            endpoint: LightWalletEndpoint(address: OHTTPTestSupport.testnetHost, port: 443, secure: true),
            networkType: .testnet
        )
        let provider = TorOHTTPClientProvider(factory: factory, tor: tor, sdkFlags: flags)
        let direct = try await provider.client(mode: .direct)
        let shared = try await provider.client(mode: .defaultTor)
        XCTAssertFalse(direct === shared)

        await flags.torFlagUpdate(true)
        let promoted = try await provider.client(mode: .direct)
        XCTAssertTrue(promoted === shared)
        let group = try await provider.client(mode: .torInGroup("addresses"))
        let sameGroup = try await provider.client(mode: .torInGroup("addresses"))
        let otherGroup = try await provider.client(mode: .torInGroup("transactions"))
        XCTAssertTrue(group === sameGroup)
        XCTAssertFalse(group === shared)
        XCTAssertFalse(group === otherGroup)
        let unique = try await provider.client(mode: .uniqueTor)
        let nextUnique = try await provider.client(mode: .uniqueTor)
        XCTAssertFalse(unique === nextUnique)
        XCTAssertFalse(unique === shared)

        await flags.torFlagUpdate(false)
        let restored = try await provider.client(mode: .direct)
        XCTAssertTrue(restored === direct)
        // An explicitly Tor-routed call must remain on Tor even when the default flag is off.
        let explicitTor = try await provider.client(mode: .defaultTor)
        XCTAssertTrue(explicitTor === shared)
    }

    func testTorIsolationFailureDoesNotReturnDirectClient() async throws {
        let runtimes = TorTestRuntimes()
        let native = TorHTTPGetNative(
            isolateRuntime: { _ in nil },
            freeRuntime: { runtimes.free($0) }
        )
        let tor = TorClient(runtimePtr: runtimes.parent, torDir: FileManager.default.temporaryDirectory, httpGetNative: native)
        let factory = OHTTPClientFactory(
            endpoint: LightWalletEndpoint(address: OHTTPTestSupport.testnetHost, port: 443, secure: true),
            networkType: .testnet
        )
        let provider = TorOHTTPClientProvider(factory: factory, tor: tor)
        // Prime the direct pool: it must never serve as a fallback for a failed Tor route.
        _ = try await provider.client(mode: .direct)
        do {
            _ = try await provider.client(mode: .defaultTor)
            XCTFail("A failed Tor circuit must fail the call")
        } catch ZcashError.rustTorIsolatedClient {
        }
    }

    func testSubmissionClientsDoNotEnterOrdinaryPool() async throws {
        let factory = OHTTPClientFactory(
            endpoint: LightWalletEndpoint(address: OHTTPTestSupport.testnetHost, port: 443, secure: true),
            networkType: .testnet
        )
        let provider = TorOHTTPClientProvider(factory: factory, tor: TorClient(torDir: FileManager.default.temporaryDirectory))
        let ordinary = try await provider.client(mode: .direct)
        try await SubmissionBudget.withBudget(milliseconds: 10_000) {
            let first = try await provider.client(mode: .direct)
            let second = try await provider.client(mode: .direct)
            XCTAssertFalse(first === ordinary)
            XCTAssertFalse(first === second)
        }
        let afterSubmission = try await provider.client(mode: .direct)
        XCTAssertTrue(afterSubmission === ordinary)
    }
}
