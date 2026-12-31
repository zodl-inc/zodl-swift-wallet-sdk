import Foundation
import XCTest
@testable import TestUtils
@testable import ZODLSwiftWalletSDK

/// The range `BlockDownloaderImpl` asks the server for must stay inside the sync range, whose upper bound is the
/// chain tip. The service here behaves like a server that refuses a whole range ending above its latest block.
final class BlockDownloaderStreamRangeTests: XCTestCase {
    func testStreamNearTheTipEndsAtTheLastBlockOfTheSyncRange() async throws {
        let tip: BlockHeight = 1_005
        let requests = StreamRequests()
        let downloader = makeDownloader(tip: tip, requests: requests)

        try await downloader.setSyncRange(1_000...tip, batchSize: 100)
        await downloader.setDownloadLimit(tip)
        await downloader.startDownload(maxBlockBufferSize: 10)
        try await downloader.waitUntilRequestedBlocksAreDownloaded(in: 1_000...tip)

        XCTAssertEqual(requests.ranges, [1_000...tip])
        let downloadedHeight = await downloader.latestDownloadedBlockHeight()
        XCTAssertEqual(downloadedHeight, tip)
    }

    func testStreamForASingleNewBlockAsksForThatBlockOnly() async throws {
        let tip: BlockHeight = 1_005
        let requests = StreamRequests()
        let downloader = makeDownloader(tip: tip, requests: requests)

        await downloader.update(latestDownloadedBlockHeight: tip - 1, force: true)
        try await downloader.setSyncRange(tip - 1...tip, batchSize: 100)
        await downloader.setDownloadLimit(tip)
        await downloader.startDownload(maxBlockBufferSize: 10)
        try await downloader.waitUntilRequestedBlocksAreDownloaded(in: tip...tip)

        XCTAssertEqual(requests.ranges, [tip...tip])
    }

    func testStreamFarFromTheTipStillSpansThreeBatches() async throws {
        let tip: BlockHeight = 2_000
        let requests = StreamRequests()
        let downloader = makeDownloader(tip: tip, requests: requests)

        try await downloader.setSyncRange(1_000...tip, batchSize: 100)
        await downloader.setDownloadLimit(1_100)
        await downloader.startDownload(maxBlockBufferSize: 10)
        try await downloader.waitUntilRequestedBlocksAreDownloaded(in: 1_000...1_100)

        XCTAssertEqual(requests.ranges, [1_000...1_300])
    }

    private func makeDownloader(tip: BlockHeight, requests: StreamRequests) -> BlockDownloaderImpl {
        let service = LightWalletServiceMock()
        service.blockStreamStartHeightEndHeightModeClosure = { start, end, _ in
            requests.append(start...end)
            return AsyncThrowingStream<ZcashCompactBlock, Error> { continuation in
                guard end <= tip else {
                    continuation.finish(throwing: RangeAboveTipError())
                    return
                }
                for height in start...end {
                    continuation.yield(ZcashCompactBlock(
                        height: height,
                        data: Data(),
                        meta: ZcashCompactBlock.Meta(hash: Data(), time: 0, saplingOutputs: 0, orchardOutputs: 0)
                    ))
                }
                continuation.finish()
            }
        }
        let logger = LoggerMock()
        logger.debugFileFunctionLineClosure = { _, _, _, _ in }
        logger.errorFileFunctionLineClosure = { _, _, _, _ in }
        let storage = DiscardingStorage()
        return BlockDownloaderImpl(
            service: service,
            downloaderService: BlockDownloaderServiceImpl(service: service, storage: storage),
            storage: storage,
            metrics: SDKMetricsImpl(),
            logger: logger
        )
    }
}

private struct RangeAboveTipError: Error {}

private final class StreamRequests: @unchecked Sendable {
    private let lock = NSLock()
    private var recorded: [CompactBlockRange] = []

    var ranges: [CompactBlockRange] {
        lock.lock()
        defer { lock.unlock() }
        return recorded
    }

    func append(_ range: CompactBlockRange) {
        lock.lock()
        recorded.append(range)
        lock.unlock()
    }
}

private final class DiscardingStorage: CompactBlockRepository {
    func write(blocks: [ZcashCompactBlock]) async throws {}
    func create() async throws {}
    func latestHeight() async throws -> BlockHeight { -1 }
    func rewind(to height: BlockHeight) async throws {}
    func clear(upTo height: BlockHeight) async throws {}
    func clear() async throws {}
}
