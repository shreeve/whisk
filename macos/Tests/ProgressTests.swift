import XCTest
@testable import WhiskApp

@MainActor
final class ProgressTests: XCTestCase {
    func testProgressCountsItemsAndDataAndNeverGoesBack() async throws {
        func progress(_ items: Int, _ bytes: Int64) -> WhiskProgress {
            WhiskProgress(phase: .syncing, items: 100, bytes: 6_553_600, itemsDone: items, bytesDone: bytes)
        }
        XCTAssertEqual(progress(0, 0).fraction, 0)
        XCTAssertEqual(progress(50, 0).fraction, 0.25)
        XCTAssertEqual(progress(100, 6_553_600).fraction, 1)
        XCTAssertEqual(progress(0, 0).percent, "0.0%")
        XCTAssertEqual(progress(50, 2_910_000).percent, "47.2%")
        XCTAssertEqual(progress(100, 6_553_599).percent, "99.9%")
        XCTAssertEqual(progress(100, 6_553_600).percent, "100.0%")
        XCTAssertNil(WhiskProgress(phase: .preparing, items: 9, bytes: 10, itemsDone: 0, bytesDone: 0).fraction)
        let plan = try localPlan()
        try write(plan.source.dir + "/a", "keep")
        try write(plan.source.dir + "/b", "gone")
        let found = try await plan.compared()
        XCTAssertEqual(found.job.progress()?.phase, .preparing)
        XCTAssertEqual(found.job.progress()?.items, 2)
        try FileManager.default.removeItem(atPath: plan.source.dir + "/b")
        let outcome = try await found.apply()
        XCTAssertEqual(outcome.skipped, [SkippedItem(path: "b", kind: "no longer there")])
        XCTAssertFalse(outcome.needsAttention)
        let end = try XCTUnwrap(found.job.progress())
        XCTAssertEqual(end.phase, .syncing)
        XCTAssertEqual([end.itemsDone, end.items, Int(end.bytesDone)], [1, 2, 4])
    }

    func testLiveRateTracksRecentWorkAndResetsOnCorrections() {
        var rate = TransferRate()
        let start = ContinuousClock.now
        func sample(_ ms: Int, _ done: Int64, total: Int64 = 15_000_000_000) -> String? {
            rate.sample(WhiskProgress(phase: .syncing, items: 100, bytes: total, itemsDone: 0, bytesDone: done),
                        at: start + .milliseconds(ms))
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
        // Once all data is there, count the items that are left.
        func finishing(_ count: Int) -> WhiskProgress {
            WhiskProgress(phase: .syncing, items: 100, bytes: 100, itemsDone: count, bytesDone: 100)
        }
        XCTAssertNil(rate.sample(finishing(10), at: start + .seconds(5)))
        XCTAssertEqual(rate.sample(finishing(52), at: start + .seconds(6)), "42 items/s")
        XCTAssertNil(rate.sample(finishing(100), at: start + .seconds(7)))
    }

    func testThunderboltIsOnUntilTurnedOff() async throws {
        let plan = try localPlan()
        let suite = "WhiskTestRoute.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let ws = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir, defaults: defaults)
        defer { ws.stop() }
        XCTAssertTrue(ws.useThunderbolt)
        ws.useThunderbolt = false
        let next = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir, defaults: defaults)
        defer { next.stop() }
        XCTAssertFalse(next.useThunderbolt)
    }
}
