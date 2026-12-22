import XCTest
@testable import WhiskApp

/// A comparison through the app's own bridge, with every row.
struct Comparison {
    let plan: SyncPlan
    let job: WhiskJob
    let request: WhiskRequest
    let summary: WhiskSummary
    let rows: [WhiskRow]

    func paths(_ action: String) -> [String] { rows.filter { $0.action == action }.map(\.path) }

    @discardableResult
    func apply() async throws -> WhiskReceipt {
        try await job.apply(request, consent: WhiskConsent(deletions: summary.deletions,
                                                           confirmEmpty: summary.requiresEmptyConfirmation,
                                                           skippedConflicts: summary.skippedConflicts))
    }

    @MainActor
    var review: WhiskReview {
        WhiskReview(job: job, plan: plan, intent: .preview, verify: false, leftRevision: UUID(), rightRevision: UUID(),
                    summary: summary, firstPage: Array(rows.prefix(WhiskReview.pageSize)))
    }
}

extension SyncPlan {
    func request(intent: SyncIntent = .preview, verify: Bool = false, thunderbolt: Bool = false) throws -> WhiskRequest {
        try WhiskRequest(self, intent: intent, verify: verify,
                         helper: ProcessInfo.processInfo.environment["WHISK_TEST_ENGINE"] ?? WhiskJob.installed,
                         thunderbolt: thunderbolt)
    }

    func compared(verify: Bool = false, thunderbolt: Bool = false) async throws -> Comparison {
        let request = try request(verify: verify, thunderbolt: thunderbolt), job = try WhiskJob()
        let summary = try await job.compare(request)
        var rows = [WhiskRow]()
        while rows.count < summary.rows {
            let page = try await job.page(offset: rows.count, limit: WhiskReview.pageSize)
            guard !page.isEmpty else { throw UserError("The review ended early.") }
            rows += page
        }
        return Comparison(plan: self, job: job, request: request, summary: summary, rows: rows)
    }

    func copied(verify: Bool = false, thunderbolt: Bool = false) async throws -> WhiskReceipt {
        try await WhiskJob().copy(request(intent: .copy, verify: verify, thunderbolt: thunderbolt))
    }
}

@MainActor
extension XCTestCase {
    func localPlan(mode: SyncMode = .update, scope: SyncScope = .folder, checksum: Bool = false) throws -> SyncPlan {
        let base = try temporaryDirectory()
        try createFolder(base + "/source")
        try createFolder(base + "/target")
        return try SyncPlan(from: .init(dir: base + "/source"), to: .init(dir: base + "/target"),
                            mode: mode, scope: scope, checksum: checksum)
    }

    func text(_ path: String) throws -> String { try String(contentsOfFile: path, encoding: .utf8) }
    func names(_ path: String) throws -> [String] { try FileManager.default.contentsOfDirectory(atPath: path).sorted() }

    func assertFails(_ words: String, file: StaticString = #filePath, line: UInt = #line,
                     _ body: () async throws -> Void) async {
        do {
            try await body()
            XCTFail("Expected a failure", file: file, line: line)
        } catch {
            XCTAssertTrue(error.localizedDescription.contains(words), error.localizedDescription, file: file, line: line)
        }
    }
}

/// The bridge between the app and the engine. The engine's own rules are
/// tested in Rust, in tests/engine.
@MainActor
final class EngineTests: XCTestCase {
    func testCopyReportsWhatItDidAndLeft() async throws {
        let plan = try localPlan(scope: .selection(["album", "taken", "gone"]))
        let from = plan.source.dir, to = plan.destination.dir
        try createFolder(from + "/album")
        try write(from + "/album/photo", "12345")
        XCTAssertEqual(mkfifo(from + "/album/pipe", 0o600), 0)
        try write(from + "/taken", "new")
        try write(to + "/taken", "keep")
        for verify in [false, true] {
            let receipt = try await plan.copied(verify: verify)
            XCTAssertEqual([receipt.items, Int(receipt.bytes), receipt.skippedCount], [2, 5, 3])
            XCTAssertEqual(Set(receipt.skipped.map(\.description)),
                           ["special file (named pipe)  ·  album/pipe", "already at the destination  ·  taken", "no longer there  ·  gone"])
            XCTAssertTrue(receipt.needsAttention)
            XCTAssertFalse(receipt.ssh)
            XCTAssertEqual(try text(to + "/album/photo"), "12345")
            XCTAssertEqual(try text(to + "/taken"), "keep")
            try FileManager.default.removeItem(atPath: to + "/album")
        }
    }

    func testReviewThenApply() async throws {
        let plan = try localPlan(mode: .mirror)
        let from = plan.source.dir, to = plan.destination.dir
        try write(from + "/line\nbreak", "new")
        try write(from + "/changed", "longer text")
        try write(to + "/changed", "old")
        try write(to + "/extra", "old")
        let found = try await plan.compared()
        XCTAssertEqual(found.rows.map { [$0.action, $0.path] }, [["Replace", "changed"], ["Delete", "extra"], ["Add", "line\nbreak"]])
        XCTAssertEqual([found.summary.changes, found.summary.deletions, Int(found.summary.bytes)], [3, 1, 14])
        XCTAssertEqual(found.summary.outcome, "1 added, 1 replaced, 1 deleted")
        XCTAssertTrue(found.summary.changesExisting)
        XCTAssertEqual(try names(to), ["changed", "extra"], "A comparison changes nothing")
        await assertFails("Whisk: ") { _ = try await found.job.apply(found.request, consent: WhiskConsent()) }
        XCTAssertEqual(try names(to), ["changed", "extra"], "Deletions need the exact number")

        let receipt = try await plan.compared().apply()
        XCTAssertEqual([receipt.items, Int(receipt.bytes), receipt.skippedCount], [3, 14, 0])
        XCTAssertEqual(try names(to), ["changed", "line\nbreak"])
        let again = try await plan.compared()
        XCTAssertEqual([again.summary.changes, again.summary.counts["Skip"]], [0, 2])
    }

    func testAnEmptySourceNeedsItsOwnConfirmation() async throws {
        let plan = try localPlan(mode: .mirror)
        try write(plan.destination.dir + "/last", "copy")
        let found = try await plan.compared()
        XCTAssertTrue(found.summary.requiresEmptyConfirmation)
        await assertFails("Whisk: ") { _ = try await found.job.apply(found.request, consent: WhiskConsent(deletions: 1)) }
        XCTAssertEqual(try names(plan.destination.dir), ["last"])
        try await plan.compared().apply()
        XCTAssertEqual(try names(plan.destination.dir), [])
    }

    func testConflictsStayUntilSkipped() async throws {
        let plan = try localPlan()
        try write(plan.source.dir + "/item", "file")
        try write(plan.source.dir + "/new", "copy")
        try createFolder(plan.destination.dir + "/item")
        try write(plan.destination.dir + "/item/inside", "keep")
        let found = try await plan.compared()
        XCTAssertEqual(found.summary.conflicts, 1)
        await assertFails("Whisk: ") { try await found.apply() }
        let reduced = try await plan.compared()
        let summary = try await reduced.job.skipConflicts(reduced.request, count: 1)
        XCTAssertEqual([summary.conflicts, summary.skippedConflicts, summary.changes], [0, 1, 1])
        let receipt = try await reduced.job.apply(reduced.request, consent: WhiskConsent(skippedConflicts: 1))
        XCTAssertEqual(receipt.skipped, [SkippedItem(path: "item", kind: "conflict")])
        XCTAssertEqual([receipt.items, receipt.skippedConflicts], [1, 1])
        XCTAssertEqual(receipt.completionTitle(for: .syncNow), "Sync completed • Conflicts skipped")
        XCTAssertEqual(try text(plan.destination.dir + "/item/inside"), "keep")
        XCTAssertEqual(try text(plan.destination.dir + "/new"), "copy")
    }

    /// The command that the app shows really does the same.
    func testTheShownCommandWorks() async throws {
        guard let engine = ProcessInfo.processInfo.environment["WHISK_TEST_ENGINE"] else { throw XCTSkip("Run Scripts/test-remote.sh") }
        let program = shellQuote(URL(fileURLWithPath: engine).deletingLastPathComponent().path + "/whisk")
        let odd = ["it's $HOME", "-n", "line\nbreak", "a:b", "*"]
        for copying in [true, false] {
            let plan = try localPlan(mode: .mirror, scope: .selection(odd), checksum: true)
            for name in odd { try write(plan.source.dir + "/" + name, name) }
            try write(plan.source.dir + "/other")
            let command = plan.command(copying: copying, verify: true, thunderbolt: false)
            XCTAssertTrue(command.hasPrefix("whisk "))
            let result = try await Command("/bin/sh", ["-c", program + command.dropFirst(5) + (copying ? "" : " --yes")]).run()
            XCTAssertEqual(result.status, 0, result.failure)
            XCTAssertEqual(try names(plan.destination.dir), odd.sorted())
        }
    }

    func testUnsafeFoldersAreRefused() async throws {
        let root = try temporaryDirectory()
        try createFolder(root + "/app/inside")
        for (from, to) in [(root, root), (root, root + "/app"), (root + "/app", root)] {
            for mode in SyncMode.allCases {
                let plan = try SyncPlan(from: .init(dir: from), to: .init(dir: to), mode: mode, scope: .folder)
                await assertFails("Whisk: ") { _ = try await plan.compared() }
            }
        }
        let into = try SyncPlan(from: .init(dir: root), to: .init(dir: root + "/app/inside"), mode: .update, scope: .selection(["app"]))
        await assertFails("Whisk: ") { _ = try await into.copied() }
        XCTAssertEqual(try names(root + "/app/inside"), [])
    }

    func testCancellingStopsAJobForGood() async throws {
        let plan = try localPlan()
        try write(plan.source.dir + "/file", "new")
        let found = try await plan.compared()
        found.job.cancel()
        do {
            try await found.apply()
            XCTFail("A cancelled job ran")
        } catch { XCTAssertTrue(error is CancellationError, error.localizedDescription) }
        XCTAssertEqual(try names(plan.destination.dir), [])
    }

    func testEveryOmissionCanBeRead() async throws {
        let plan = try localPlan(scope: .selection(["pipes"]))
        try createFolder(plan.source.dir + "/pipes")
        for n in 0..<300 { XCTAssertEqual(mkfifo(plan.source.dir + "/pipes/\(n)", 0o600), 0) }
        let job = try WhiskJob()
        let receipt = try await job.copy(plan.request(intent: .copy))
        XCTAssertEqual([receipt.skippedCount, receipt.skipped.count], [300, 256])
        XCTAssertFalse(receipt.needsAttention, "Pipes are never worth copying")
        let all = try await job.skippedPage(offset: 0, limit: 256) + job.skippedPage(offset: 256, limit: 256)
        XCTAssertEqual(Set(all.map(\.path)).count, 300)
        XCTAssertEqual(Array(all.suffix(256)), receipt.skipped)
    }

    func testFiltersAndSearchFindTheSameRowsAsAFullRead() async throws {
        let plan = try localPlan(mode: .mirror)
        for n in 0..<1100 { try write((n.isMultiple(of: 4) ? plan.destination : plan.source).dir + "/item-\(n)") }
        for name in ["z-Café", "z-Kelvin-K", "z-LINE\nBreak", "z-\\literal", "z-123ABC"] { try write(plan.source.dir + "/" + name) }
        let found = try await plan.compared(), review = found.review
        for action in ["", "Add", "Delete", "Skip"] {
            for term in ["", "item", "ITEM-99", "no such path", "CAFÉ", "n-B", "in-K", #"E\nB"#, #"\\l"#, "123abc"] {
                var next: Int? = 0
                var matches: [WhiskRow] = []
                while let offset = next {
                    let page = try await review.filteredPage(action: action, search: term, offset: offset)
                    XCTAssertLessThanOrEqual(page.rows.count, WhiskReview.pageSize)
                    matches += page.rows
                    if let next = page.next { XCTAssertGreaterThan(next, offset) }
                    next = page.next
                }
                XCTAssertEqual(matches, found.rows.filter {
                    (action.isEmpty || action == $0.action) &&
                        (term.isEmpty || $0.path.displayPath.localizedCaseInsensitiveContains(term))
                }, "\(action) \(term)")
            }
        }
        let stopped = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await review.filteredPage(action: "", search: "line", offset: 0)
        }
        do {
            _ = try await stopped.value
            XCTFail("An outdated search should stop")
        } catch is CancellationError {}
    }

    /// Scripts/test-volume.sh provides a disposable disk image.
    func testCopyToAnotherDisk() async throws {
        guard let mount = ProcessInfo.processInfo.environment["WHISK_TEST_VOLUME"] else { throw XCTSkip("Run Scripts/test-volume.sh") }
        let base = try temporaryDirectory()
        guard mount.hasPrefix("/private/"), mount.hasSuffix("/test-volume"),
              try FileID.read(mount)?.device != FileID.read(base)?.device else { throw UserError("Expected a disposable disk image.") }
        let folder = base + "/Desktop", to = mount + "/copies"
        try createFolder(folder)
        try createFolder(to)
        try Data(repeating: 7, count: 3_000_000).write(to: URL(fileURLWithPath: folder + "/movie"))
        try write(folder + "/note", "text")
        _ = try await Command("/bin/chmod", ["+a", "everyone deny delete", folder]).run().output()
        addTeardownBlock { _ = try await Command("/bin/chmod", ["-N", folder]).run().output() }
        let plan = try SyncPlan(from: .init(dir: base), to: .init(dir: to), mode: .update, scope: .selection(["Desktop"]))
        let receipt = try await plan.copied()
        XCTAssertEqual([receipt.items, Int(receipt.bytes), receipt.skippedCount], [3, 3_000_004, 0])
        XCTAssertTrue(FileManager.default.contentsEqual(atPath: folder, andPath: to + "/Desktop"))
        let listing = try await Command("/bin/ls", ["-lde", to + "/Desktop"]).run().output()
        XCTAssertTrue(listing.contains("everyone deny delete"), listing)
        let again = try await plan.compared()
        XCTAssertEqual(again.summary.changes, 0)
    }
}
