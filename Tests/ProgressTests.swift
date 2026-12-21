import XCTest
@testable import PairSync

@MainActor
final class ProgressTests: XCTestCase {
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
        XCTAssertEqual(WhiskProgress(phase: .staging, entries: 8, published: 0, bytes: 10, processed: 3).fraction, 0.3)
        XCTAssertEqual(WhiskProgress(phase: .publishing, entries: 8, published: 6, bytes: 10, processed: 10).fraction, 0.75)
    }
}
