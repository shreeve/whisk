import XCTest
@testable import WhiskUpdater

final class FolderTests: XCTestCase {
    private let pair = FolderPair(left: URL(fileURLWithPath: "/left side", isDirectory: true),
                                  right: URL(fileURLWithPath: "/right:'$()", isDirectory: true))
    private let add = #"{"event":"change","action":"add","path":"a\nb","bytes":12}"#
    private let delete = #"{"event":"change","action":"delete","path":"extra","bytes":0}"#
    private let id = String(repeating: "0f", count: 32)
    private var plan: String { #"{"event":"plan","id":"\#(id)","changes":1,"bytes":12,"blocked":false,"skipped":0}"# }
    private var binary: URL {
        URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("target/release/whisk")
    }

    private func folders() throws -> (URL, URL) {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString, isDirectory: true)
        let left = root.appendingPathComponent("input ' data", isDirectory: true)
        let right = root.appendingPathComponent("copy", isDirectory: true)
        try files.createDirectory(at: left, withIntermediateDirectories: true)
        addTeardownBlock { try files.removeItem(at: root) }
        try files.createDirectory(at: right, withIntermediateDirectories: false)
        return (left, right)
    }

    @MainActor private func wait(_ model: TransferModel) async throws {
        for _ in 0..<500 where model.running { try await Task.sleep(nanoseconds: 10_000_000) }
        if model.running {
            model.stop()
            XCTFail("Whisk did not finish")
        }
    }

    func testListingIncludesHiddenFilesAndDoesNotOpenLinksOrPipes() async throws {
        let (left, right) = try folders()
        try FileManager.default.createSymbolicLink(at: left.appendingPathComponent("link"), withDestinationURL: right)
        try Data([1, 2]).write(to: left.appendingPathComponent(".hidden"))
        XCTAssertEqual(mkfifo(left.appendingPathComponent("pipe").path, 0o600), 0)
        let rows = try await FolderItem.list(left)
        XCTAssertEqual(rows.count, 3)
        XCTAssertTrue(rows.allSatisfy { !$0.folder })
        XCTAssertEqual(rows.first(where: \.link)?.name, "link")
        XCTAssertEqual(rows.first { $0.name == ".hidden" }?.size, 2)
        XCTAssertNotEqual("a\\u{a}b".displayPath, "a\nb".displayPath)
    }

    @MainActor func testReviewedSyncMirrorAndVerifyWithCLI() async throws {
        let (left, right) = try folders()
        let model = TransferModel()
        model.pair = FolderPair(left: left, right: right, checksum: true)
        let name = "one\u{2028}two\nthree"
        let src = left.appendingPathComponent(name)
        let dst = right.appendingPathComponent(name)
        let extra = right.appendingPathComponent("extra")
        let payload = Data([1, 2, 3])
        try payload.write(to: src)
        try payload.write(to: extra)
        model.preview(.sync, binary: binary)
        try await wait(model)
        let sync = try XCTUnwrap(model.review, model.status)
        XCTAssertEqual(sync.changes, 1)
        XCTAssertEqual(sync.counts[.extra], 1)
        XCTAssertTrue(sync.rows.contains { $0.path == name })
        XCTAssertFalse(FileManager.default.fileExists(atPath: dst.path))
        model.apply(sync.id, confirmed: false, binary: binary)
        try await wait(model)
        XCTAssertTrue(model.success, model.status)
        XCTAssertNil(model.review)
        XCTAssertEqual(try Data(contentsOf: dst), payload)
        XCTAssertEqual(try Data(contentsOf: extra), payload)
        model.pair.reversed = true
        model.preview(.compare, binary: binary)
        try await wait(model)
        XCTAssertEqual(model.review?.counts[.add], 1)
        model.pair.reversed = false
        XCTAssertNil(model.review)
        model.preview(.mirror, binary: binary)
        try await wait(model)
        let mirror = try XCTUnwrap(model.review, model.status)
        XCTAssertEqual(mirror.deletions.map(\.path), ["extra"])
        model.apply(mirror.id, confirmed: false, binary: binary)
        XCTAssertFalse(model.running)
        model.apply(sync.id, confirmed: true, binary: binary)
        XCTAssertFalse(model.running)
        model.apply(mirror.id, confirmed: true, binary: binary)
        try await wait(model)
        XCTAssertTrue(model.success, model.status)
        XCTAssertFalse(FileManager.default.fileExists(atPath: extra.path))
        model.pair.checksum = false
        model.preview(.verify, binary: binary)
        try await wait(model)
        XCTAssertTrue(model.success, model.status)
        XCTAssertEqual(model.review?.rows.count, 0)
        XCTAssertEqual(model.review?.job.checksum, true)
    }

    @MainActor func testCancellationAndStaleApprovalWithCLI() async throws {
        let (left, right) = try folders()
        let model = TransferModel()
        model.pair = FolderPair(left: left, right: right)
        let target = right.appendingPathComponent("keep")
        try Data([4]).write(to: target)
        var quitReplied = false
        model.preview(.mirror, binary: binary)
        model.afterTransfer = { quitReplied = true }
        model.stop()
        XCTAssertTrue(model.stopping)
        try await wait(model)
        XCTAssertTrue(quitReplied)
        XCTAssertFalse(model.success)
        XCTAssertNil(model.review)
        model.preview(.mirror, binary: binary)
        try await wait(model)
        let before = try XCTUnwrap(model.review, model.status)
        try Data([4, 5]).write(to: target)
        model.apply(before.id, confirmed: true, binary: binary)
        try await wait(model)
        XCTAssertFalse(model.success)
        XCTAssertTrue(model.status.contains("stale"), model.status)
        XCTAssertEqual(try Data(contentsOf: target), Data([4, 5]))
        XCTAssertNil(model.review)
    }

    func testLiteralOperandsAndDirection() throws {
        var pair = pair
        XCTAssertNil(FolderPair().job(.compare))
        XCTAssertEqual(pair.job(.compare)?.arguments, ["compare", "--json", "--", "/left side", "/right:'$()"])
        pair.reversed = true
        XCTAssertEqual(pair.job(.verify)?.arguments, ["compare", "--json", "--checksum", "--", "/right:'$()", "/left side"])
        pair.checksum = true
        XCTAssertEqual(pair.job(.sync)?.arguments, ["sync", "--dry-run", "--json", "--checksum", "--", "/right:'$()", "/left side"])
        pair.right = pair.left
        XCTAssertNil(pair.job(.mirror))
        pair.right = URL(string: "ssh://example/path")
        XCTAssertNil(pair.job(.sync))
    }

    func testAuthorizationNeedsWritableUnblockedPreview() throws {
        for mode in [FolderAction.compare, .verify, .sync, .mirror] {
            let job = try XCTUnwrap(pair.job(mode))
            var stream = FolderStream(job: job)
            try stream.receive(Data(add.utf8))
            try stream.receive(Data(plan.utf8))
            let review = try XCTUnwrap(stream.review)
            XCTAssertEqual(review.rows.first?.path, "a\nb")
            XCTAssertEqual(review.canApply, mode == .sync || mode == .mirror)
            XCTAssertThrowsError(try stream.receive(Data(add.utf8)))
            var blocked = FolderStream(job: job)
            try blocked.receive(Data(add.utf8))
            try blocked.receive(Data(plan.replacingOccurrences(of: "false", with: "true").utf8))
            XCTAssertEqual(blocked.review?.canApply, false)
        }
    }

    func testRejectUnexpectedOrIncompleteReceipts() throws {
        let job = try XCTUnwrap(pair.job(.sync))
        for line in [delete, plan, #"{"event":"change","path":"x","bytes":0,"action":"unknown"}"#,
                     #"{"event":"complete","bytes":0,"entries":0,"skipped":0}"#, "bad json"] {
            var stream = FolderStream(job: job)
            XCTAssertThrowsError(try stream.receive(Data(line.utf8)), line)
        }
        var stream = FolderStream(job: job)
        try stream.receive(Data(add.utf8))
        XCTAssertThrowsError(try stream.receive(Data(plan.replacingOccurrences(of: id, with: "bad").utf8)))
        XCTAssertNil(stream.review)
        XCTAssertThrowsError(try stream.receive(Data(#"{"event":"error","message":"stale plan"}"#.utf8))) {
            XCTAssertEqual($0.localizedDescription, "stale plan")
        }
    }

    func testOnlyWritesCountAndSkipsProtectDeletions() throws {
        let job = try XCTUnwrap(pair.job(.mirror))
        var stream = FolderStream(job: job)
        for action in ["extra", "skip", "delete"] {
            try stream.receive(Data(delete.replacingOccurrences(of: "delete", with: action).utf8))
        }
        XCTAssertThrowsError(try stream.receive(Data(plan.utf8)))
        try stream.receive(Data(plan.replacingOccurrences(of: #""skipped":0"#, with: #""skipped":1"#).utf8))
        XCTAssertEqual(stream.review?.changes, 1)
        XCTAssertEqual(stream.review?.skipped, 1)
        XCTAssertEqual(stream.review?.blocked, true)
        XCTAssertNil(stream.review?.apply(confirmed: true))
        var conflict = FolderStream(job: job)
        try conflict.receive(Data(add.utf8))
        try conflict.receive(Data(delete.replacingOccurrences(of: "delete", with: "conflict").utf8))
        try conflict.receive(Data(plan.utf8))
        XCTAssertEqual(conflict.review?.blocked, true)
    }

    func testLargePlanAndMirrorAuthorization() async throws {
        var pair = pair
        pair.checksum = true
        let job = try XCTUnwrap(pair.job(.mirror))
        let (left, _) = try folders()
        let file = left.appendingPathComponent("plan.jsonl")
        let header = String(repeating: add + "\n", count: 10000) + delete + "\n"
        let trailer = plan.replacingOccurrences(of: #""changes":1"#, with: #""changes":10001"#)
            .replacingOccurrences(of: #""bytes":12"#, with: #""bytes":120000"#)
        try Data((header + trailer).utf8).write(to: file)
        let handle = try FileHandle(forReadingFrom: file)
        defer { try? handle.close() }
        let stream = try await FolderStream.read(handle, job: job) { _ in XCTFail("Unexpected progress") }
        let review = try XCTUnwrap(stream.review)
        XCTAssertEqual(review.rows.count, 10001)
        XCTAssertEqual(review.deletions.map(\.path), ["extra"])
        XCTAssertNil(review.apply(confirmed: false))
        let apply = try XCTUnwrap(review.apply(confirmed: true))
        XCTAssertEqual(apply.arguments, ["mirror", "--apply", id, "--json", "--checksum", "--", "/left side", "/right:'$()"])
        var result = FolderStream(job: apply)
        XCTAssertThrowsError(try result.receive(Data(plan.utf8)))
        try result.receive(Data(#"{"event":"progress","bytes":42,"files":1,"path":"first"}"#.utf8))
        try result.receive(Data(#"{"event":"complete","bytes":42,"entries":1,"skipped":2}"#.utf8))
        XCTAssertEqual(result.completion?.skipped, 2)
    }

    func testProgressBeforeEOFAndMissingCompletion() async throws {
        var stream = FolderStream(job: try XCTUnwrap(pair.job(.sync)))
        try stream.receive(Data(add.utf8))
        try stream.receive(Data(plan.utf8))
        let job = try XCTUnwrap(stream.review?.apply(confirmed: false))
        let pipe = Pipe()
        let update = expectation(description: "Progress while the writer is still running")
        let reader = Task {
            try await FolderStream.read(pipe.fileHandleForReading, job: job) { progress in
                XCTAssertEqual(progress.path, "first")
                update.fulfill()
            }
        }
        let line = #"{"event":"progress","bytes":42,"files":1,"path":"first"}"#
        try pipe.fileHandleForWriting.write(contentsOf: Data((line + "\n").utf8))
        await fulfillment(of: [update], timeout: 2)
        try pipe.fileHandleForWriting.close()
        do {
            _ = try await reader.value
            XCTFail("Progress alone must not indicate success")
        } catch {
            XCTAssertTrue(error is FolderFailure)
        }
    }
}
