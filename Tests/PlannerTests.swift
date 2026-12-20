import XCTest
@testable import PairSync

@MainActor
final class PlannerTests: XCTestCase {
    func testPruningIsPrefixFreeAndRejectsUnsafeSpellings() throws {
        let names = ["Code", "Code/a", "Code/a/nested", "Code/b", "copy", "copy/a", "a*", "a?/b"]
        XCTAssertEqual(try ComparisonIndex.unaffected(names, dirty: ["Code/b/item"]), ["Code/a", "copy"])
        XCTAssertEqual(try ComparisonIndex.unaffected(names, dirty: ["Code"]), ["copy"])
        XCTAssertEqual(try ComparisonIndex.unaffected(names, dirty: ["code/B/ITEM"]), ["Code/a", "copy"])
        XCTAssertEqual(try ComparisonIndex.unaffected(names, dirty: [".."]), [])
    }

    func testDiskSpellingCheck() throws {
        var guardNames = DestinationNames(directory: SyncEndpoint(host: RemoteHost("other"), dir: "/tmp"))
        for n in 0...33_000 { try guardNames.insert("item-\(n)") }
        try guardNames.insert("item-32900")
        XCTAssertThrowsError(try guardNames.insert("ITEM-32900"))
        XCTAssertThrowsError(try guardNames.insert("ITEM-1"))
        try guardNames.insert("café")
        XCTAssertThrowsError(try guardNames.insert("cafe\u{301}"))
    }

    func testScanRatesAndEstimates() {
        let scan = ScanProgress(phase: "Checking", count: 2_400_000, total: 3_400_000, path: nil, elapsed: 120)
        XCTAssertEqual(scan.label, "2.4M of 3.4M items  ·  70%  ·  20k/s  ·  ~0:50 left")
        let unknown = ScanProgress(phase: "Planning", count: 78_000, total: nil, path: nil, elapsed: 0.3)
        XCTAssertNil(unknown.fraction)
        XCTAssertEqual(unknown.label, "78k items")
    }

    func testMillionRows() async throws {
        guard ProcessInfo.processInfo.environment["PAIRSYNC_PROFILE"] == "1" else { throw XCTSkip("Opt-in scale benchmark") }
        let plan = try SyncPlan(from: .init(dir: "/src"), to: .init(host: RemoteHost("other"), dir: "/target"), mode: .update, scope: .folder)
        let rows = ComparisonRows(plan: plan, meter: nil)
        let start = ContinuousClock.now
        for dir in 0..<1000 {
            let batch = (0..<1000).map { "PS|.f         |1000|2026/01/01 12:10:00|Code/group-\(dir)/file-\($0)" }
            await rows.consume(batch)
        }
        let result = try await rows.finish()
        XCTAssertTrue(result.changes.isEmpty)
        XCTAssertEqual(result.summary.files, 1_000_000)
        XCTAssertEqual(result.summary.bytes, 1_000_000_000)
        var usage = rusage()
        getrusage(RUSAGE_SELF, &usage)
        print("MILLION seconds=\((ContinuousClock.now-start) / .seconds(1)) peakBytes=\(usage.ru_maxrss)")
    }

    func testEventsOnBothSides() async throws {
        let base = try temporaryDirectory()
        let source = base + "/source", target = base + "/target"
        try createFolder(source)
        try createFolder(target)
        try createFolder(source + "/Code")
        for n in 0..<1050 { try write(source + "/Code/f-\(n)", "unchanged") }
        try FileManager.default.copyItem(atPath: source + "/Code", toPath: target + "/Code")
        let plan = try SyncPlan(from: .init(dir: source), to: .init(dir: target), mode: .mirror, scope: .selection(["Code"]))
        let store = RecoveryStore(root: URL(fileURLWithPath: base + "/recovery"))
        let first = try await store.preview(plan)
        XCTAssertTrue(first.changes.isEmpty)
        var reused = await ComparisonIndex.prepare(plan, store: store)
        // Fixture creation events may be delivered after the first checkpoint.
        // A conservative miss must repopulate the cache on a subsequent scan.
        for _ in 0..<5 where reused?.pruning.isEmpty != false {
            let refreshed = try await store.preview(plan)
            XCTAssertTrue(refreshed.changes.isEmpty)
            reused = await ComparisonIndex.prepare(plan, store: store)
        }
        XCTAssertEqual(reused?.pruning, ["Code"])
        try write(source + "/Code/f-101", "source changed")
        try write(target + "/Code/f-128", "target changed too")
        try write(target + "/Code/extra", "extra")
        let review = try await store.preview(plan)
        XCTAssertEqual(Set(review.changes.filter(\.transfersFile).map(\.name)), ["Code/f-101", "Code/f-128"])
        XCTAssertEqual(review.deletions, 1)
    }
}
