import XCTest
@testable import WhiskApp

@MainActor
final class PlannerTests: XCTestCase {
    func testFilteredReviewCrossesPagesAndSeesEditsOnBothSides() async throws {
        let plan = try localPlan(mode: .mirror)
        let source = plan.source.dir, target = plan.destination.dir
        try createFolder(source + "/Code")
        for n in 0..<1050 { try write(source + "/Code/f-\(n)", "unchanged") }
        try FileManager.default.copyItem(atPath: source + "/Code", toPath: target + "/Code")
        let first = try await plan.preview()
        XCTAssertTrue(first.changes.isEmpty)
        try write(source + "/Code/f-101", "source changed")
        try write(target + "/Code/f-128", "target changed too")
        try write(target + "/Code/extra", "extra")
        let result = try await plan.preview()
        XCTAssertEqual(Set(result.changes.filter { $0.action == "Replace" }.map(\.path)), ["Code/f-101", "Code/f-128"])
        XCTAssertEqual(result.deletions, 1)
        let review = WhiskReview(job: result.job, plan: plan, intent: .preview, verify: true, leftRevision: UUID(),
                                 rightRevision: UUID(), summary: result.summary, firstPage: Array(result.rows.prefix(256)))
        for action in ["Skip", "Replace", "Delete", "Metadata", "Protect"] {
            let expected = result.rows.filter { $0.action == action }
            var seen = [WhiskRow]()
            var cursor: Int? = 0
            while let start = cursor {
                let page = try await review.filteredPage(action: action, search: "", offset: start)
                seen += page.rows
                XCTAssertEqual(page.next, seen.count < expected.count ? seen.count : nil)
                cursor = page.next
            }
            XCTAssertEqual(seen, expected)
        }
        var offset: Int? = 0
        var matches = [WhiskRow]()
        while let index = offset {
            let page = try await review.filteredPage(action: "Skip", search: "f-", offset: index)
            XCTAssertLessThanOrEqual(page.rows.count, 256)
            if let next = page.next { XCTAssertGreaterThan(next, index) }
            matches += page.rows
            offset = page.next
        }
        XCTAssertEqual(matches.count, 1048)
        XCTAssertEqual(matches, result.rows.filter { $0.action == "Skip" && $0.path.contains("f-") })
        try await apply(result)
        XCTAssertNil(try FileID.read(target + "/Code/extra"))
        let current = try await plan.preview()
        XCTAssertTrue(current.changes.isEmpty)
    }

    func testSearchCandidatesPreserveLocalizedMatchesAndActionOffsets() async throws {
        let plan = try localPlan(mode: .mirror)
        for n in 0..<1100 {
            let dir = n.isMultiple(of: 4) ? plan.destination.dir : plan.source.dir
            try write(dir + "/item-\(n)")
        }
        for name in ["z-Café", "z-Kelvin-K", "z-LINE\nBreak", "z-\\literal", "z-123ABC"] {
            try write(plan.source.dir + "/" + name)
        }
        let preview = try await plan.preview()
        let review = WhiskReview(job: preview.job, plan: plan, intent: .preview, verify: true,
                                 leftRevision: UUID(), rightRevision: UUID(), summary: preview.summary,
                                 firstPage: Array(preview.rows.prefix(WhiskReview.pageSize)))
        for action in ["", "Add", "Delete"] {
            for term in ["item", "ITEM-99", "no such path", "CAFÉ", "n-B", "in-K", #"E\nB"#, #"\\l"#, "123abc"] {
                var cursor: Int? = 0
                var matches: [WhiskRow] = []
                while let offset = cursor {
                    let page = try await review.filteredPage(action: action, search: term, offset: offset)
                    matches += page.rows
                    if let next = page.next { XCTAssertGreaterThan(next, offset) }
                    cursor = page.next
                }
                let expected = preview.rows.filter {
                    (action.isEmpty || action == $0.action) && $0.path.displayPath.localizedCaseInsensitiveContains(term)
                }
                XCTAssertEqual(matches, expected, "\(action) \(term)")
            }
        }
    }

    func testMillionRows() async throws {
        guard ProcessInfo.processInfo.environment["PAIRSYNC_PROFILE"] == "1" else { throw XCTSkip("Opt-in scale benchmark") }
        let plan = try localPlan()
        for i in 0..<1000 {
            let dir = plan.source.dir + "/group-\(i)"
            try createFolder(dir)
            for j in 0..<1000 { try write(dir + "/file-\(j)") }
        }
        let start = ContinuousClock.now
        let review = try await plan.preview(summaryOnly: true)
        XCTAssertEqual(review.summary.rows, 1_001_000)
        XCTAssertEqual(review.summary.changes, 1_001_000)
        var count = 0
        for offset in stride(from: 0, to: review.summary.rows, by: 1024) {
            let page = try await review.job.page(offset: offset, limit: 1024)
            count += page.filter { $0.path.contains("/file-") && $0.action == "Add" }.count
        }
        XCTAssertEqual(count, 1_000_000)
        var usage = rusage()
        getrusage(RUSAGE_SELF, &usage)
        print("MILLION seconds=\((ContinuousClock.now-start) / .seconds(1)) peakBytes=\(usage.ru_maxrss)")
    }
}
