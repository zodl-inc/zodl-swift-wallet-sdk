import XCTest
@testable import TestUtils
@testable import ZODLSwiftWalletSDK

final class ConsensusBranchIDTests: XCTestCase {
    /// The constants are what the Rust core reports on either side of the real testnet NU7 activation height.
    func testNU7ConsensusBranchIDIsTheBranchTheCoreReportsFromActivation() throws {
        let backend = ZcashRustBackend.makeForTests(fsBlockDbRoot: Environment.uniqueTestTempDirectory, networkType: .testnet)

        XCTAssertEqual(try backend.consensusBranchIdFor(height: 4_465_026), ZcashSDK.nu7ConsensusBranchID)
        XCTAssertEqual(try backend.consensusBranchIdFor(height: 4_465_025), ZcashSDK.nu63ConsensusBranchID)
        XCTAssertEqual(ZcashSDK.nu7ConsensusBranchID.toString(), "77190ad9")
    }

    /// The NU8 constant is what the Rust core reports on either side of the activation height of each network.
    func testNU8ConsensusBranchIDIsTheBranchTheCoreReportsFromMainnetActivation() throws {
        let mainnet = ZcashRustBackend.makeForTests(fsBlockDbRoot: Environment.uniqueTestTempDirectory, networkType: .mainnet)

        XCTAssertEqual(try mainnet.consensusBranchIdFor(height: 3_684_999), ZcashSDK.nu7ConsensusBranchID)
        XCTAssertEqual(try mainnet.consensusBranchIdFor(height: 3_685_000), ZcashSDK.nu8ConsensusBranchID)
        XCTAssertEqual(ZcashSDK.nu8ConsensusBranchID.toString(), "42e13092")

        let testnet = ZcashRustBackend.makeForTests(fsBlockDbRoot: Environment.uniqueTestTempDirectory, networkType: .testnet)

        XCTAssertEqual(try testnet.consensusBranchIdFor(height: 4_725_999), ZcashSDK.nu7ConsensusBranchID)
        XCTAssertEqual(try testnet.consensusBranchIdFor(height: 4_726_000), ZcashSDK.nu8ConsensusBranchID)
    }
}
