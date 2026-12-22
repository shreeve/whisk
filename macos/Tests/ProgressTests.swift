import XCTest
@testable import WhiskApp

@MainActor
final class ProgressTests: XCTestCase {
    func testProgressNeverJumpsBackBetweenPhases() {
        for phase in [WhiskProgress.Phase.staging, .publishing] {
            let progress = WhiskProgress(phase: phase, entries: 1_001_101, published: 0,
                                         bytes: 6_000_000, processed: 6_000_000)
            XCTAssertNil(progress.displayFraction(streamingCopy: true))
            XCTAssertEqual(progress.displayFraction(streamingCopy: false) ?? 0, 0.9, accuracy: 0.0001)
        }
    }

    func testStreamingShowsWorkWithoutAPrematurePercentage() async throws {
        var rate = TransferRate()
        let first = WhiskProgress(phase: .streaming, entries: 2, published: 0, bytes: 100, processed: 100)
        let next = WhiskProgress(phase: .streaming, entries: 90, published: 0, bytes: 2_000_000, processed: 1_000_100)
        let start = ContinuousClock.now
        XCTAssertNil(first.fraction)
        XCTAssertNil(next.fraction)
        XCTAssertNil(rate.sample(first, at: start))
        XCTAssertEqual(rate.sample(next, at: start + .milliseconds(500)), "2.0MB/s")
        let pair = try localPlan()
        try createFolder(pair.source.dir + "/Code")
        try write(pair.source.dir + "/Code/file", "new")
        let plan = try SyncPlan(from: pair.source, to: pair.destination, mode: .update, scope: .selection(["Code"]))
        let review = try await plan.preview(intent: .copy, streamCopy: true)
        XCTAssertTrue(review.summary.streaming)
        XCTAssertEqual(review.rows.map(\.path), ["Code"])
        let receipt = try await apply(review)
        XCTAssertEqual(receipt.published, 2)
        XCTAssertEqual(receipt.bytes, 3)
        let occupied = try await plan.preview(intent: .copy, streamCopy: true)
        XCTAssertFalse(occupied.summary.streaming)
        XCTAssertEqual(occupied.summary.conflicts, 1)
    }

    func testLiveRateTracksRecentWorkAndResetsOnCorrectionsAndPhaseChanges() {
        var rate = TransferRate()
        let start = ContinuousClock.now
        func sample(_ ms: Int, _ done: Int64, total: Int64 = 15_000_000_000) -> String? {
            let progress = WhiskProgress(phase: .staging, entries: 100, published: 0, bytes: total, processed: done)
            return rate.sample(progress, at: start + .milliseconds(ms))
        }
        XCTAssertNil(sample(0, 0))
        XCTAssertNil(sample(125, 20_000_000))
        XCTAssertEqual(sample(500, 111_500_000), "223MB/s")
        XCTAssertEqual(sample(1000, 4_200_000_000), "4.2GB/s")
        XCTAssertEqual(sample(2000, 4_200_000_000), "2.1GB/s")
        XCTAssertEqual(sample(3000, 4_200_000_000), "0MB/s")
        XCTAssertNil(sample(3125, 4_100_000_000))
        XCTAssertEqual(sample(3625, 4_100_250_000), "0.5MB/s")
        XCTAssertNil(sample(3750, 4_100_250_000, total: 14_000_000_000))
        XCTAssertNil(sample(4000, 14_000_000_000, total: 14_000_000_000))
        XCTAssertNil(sample(4125, 0, total: 0))

        func publishing(_ count: Int) -> WhiskProgress {
            WhiskProgress(phase: .publishing, entries: 100, published: count, bytes: 100, processed: 100)
        }
        XCTAssertNil(rate.sample(publishing(10), at: start + .seconds(5)))
        XCTAssertEqual(rate.sample(publishing(52), at: start + .seconds(6)), "42 items/s")
        let checking = WhiskProgress(phase: .verifying, entries: 100, published: 100, bytes: 100, processed: 100)
        XCTAssertNil(rate.sample(checking, at: start + .seconds(7)))
    }

    func testVerifiedBridgeIsPreferredInNewProfiles() async throws {
        let plan = try localPlan()
        let suite = "PairSyncRoute.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let ws = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir, defaults: defaults)
        defer { ws.stop() }
        XCTAssertTrue(ws.useThunderboltData)
        ws.useThunderboltData = false
        let next = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir, defaults: defaults)
        defer { next.stop() }
        XCTAssertFalse(next.useThunderboltData)
    }

    func testProgressUsesAdjustedTotalsAndWaitsForReceipt() async throws {
        let plan = try localPlan()
        try write(plan.source.dir + "/a", "keep")
        try write(plan.source.dir + "/b", "gone")
        let review = try await plan.preview()
        XCTAssertEqual(review.summary.bytes, 8)
        XCTAssertEqual(review.job.progress()?.phase, .preparing)
        XCTAssertEqual(review.job.progress()?.entries, 2)
        XCTAssertEqual(review.job.progress()?.published, 0)
        try FileManager.default.removeItem(atPath: plan.source.dir + "/b")
        let receipt = try await apply(review)
        XCTAssertEqual(receipt.skipped.map(\.path), ["b"])
        let end = try XCTUnwrap(review.job.progress())
        XCTAssertEqual(end.phase, .verifying)
        XCTAssertNil(end.fraction)
        XCTAssertEqual(end.processed, 4)
        XCTAssertEqual(end.bytes, 4)
        XCTAssertEqual(end.published, 1)
        XCTAssertEqual(end.entries, 1)
        let recheck = WhiskProgress(phase: .preparing, entries: 3, published: 0, bytes: 10, processed: 0)
        XCTAssertNil(recheck.displayFraction(streamingCopy: false))
        XCTAssertEqual(recheck.displayFraction(streamingCopy: false, reviewed: 4) ?? 0, 0.0375, accuracy: 0.0001)
        XCTAssertEqual(recheck.displayFraction(streamingCopy: false, reviewed: 2), 0.05)
        XCTAssertEqual(WhiskProgress(phase: .staging, entries: 8, published: 0, bytes: 10, processed: 3).fraction, 0.3)
        XCTAssertEqual(WhiskProgress(phase: .publishing, entries: 8, published: 6, bytes: 10, processed: 10).fraction, 0.75)
    }
}
