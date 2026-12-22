import XCTest
@testable import WhiskApp

@MainActor
final class RecoveryTests: XCTestCase {
    private let fm = FileManager.default

    func testPrivateStorageAndNestedSelections() async throws {
        let plan = try localPlan(mode: .mirror)
        let store = RecoveryStore(root: URL(fileURLWithPath: try temporaryDirectory() + "/private"))
        try write(plan.source.dir + "/file", "new")
        try write(plan.destination.dir + "/file", "original")
        let path = try store.openFolder().path
        XCTAssertEqual(try fm.attributesOfItem(atPath: path)[.posixPermissions] as? Int, 0o700)
        XCTAssertEqual(chmod(path, 0o755), 0)
        XCTAssertThrowsError(try store.openFolder())
        let alias = path + "-link"
        try fm.createSymbolicLink(atPath: alias, withDestinationPath: plan.source.dir)
        XCTAssertThrowsError(try RecoveryStore(root: URL(fileURLWithPath: alias)).openFolder())
        for endpoint in [plan.source, plan.destination] {
            let nested = RecoveryStore(root: URL(fileURLWithPath: endpoint.dir + "/Library/Recovery"))
            XCTAssertThrowsError(try nested.checkPlacement(plan))
            XCTAssertFalse(fm.fileExists(atPath: endpoint.dir + "/Library"))
            let selected = try SyncPlan(from: plan.source, to: plan.destination, mode: .mirror, scope: .selection(["Library"]))
            XCTAssertThrowsError(try nested.checkPlacement(selected))
        }
        for unsafe in [path, alias] {
            await assertStale(try await plan.preview(), recovery: whiskRoot(unsafe))
        }
        XCTAssertEqual(try String(contentsOfFile: plan.destination.dir + "/file", encoding: .utf8), "original")
    }

    func testSparseFileReplacementPreservesHolesAndExistingArchives() async throws {
        let plan = try localPlan()
        let storage = try privateStore()
        try createFolder(storage + "/Dated Archive")
        try write(storage + "/Dated Archive/file", "archive")
        try write(storage + "/Latest.json", "existing record")
        let src = plan.source.dir + "/test.db", dst = plan.destination.dir + "/test.db"
        let expected = try makeSparseFile(src, length: 64 << 20, seed: 0x42)
        try write(dst, "original")
        let handle = try FileHandle(forWritingTo: URL(fileURLWithPath: dst))
        defer { try? handle.close() }
        let receipt = try await apply(plan.preview(), recovery: storage)
        XCTAssertEqual(receipt.publishedBytes, Int64(expected.count))
        try handle.write(contentsOf: Data("later edit".utf8))
        try assertSparseCopy(dst, bytes: expected)
        XCTAssertEqual(try String(contentsOfFile: storage + "/Dated Archive/file", encoding: .utf8), "archive")
        XCTAssertEqual(try String(contentsOfFile: storage + "/Latest.json", encoding: .utf8), "existing record")
    }

    func testPendingJournalBlocksSecondJobAndTamperingBlocksInspection() async throws {
        let plan = try localPlan()
        let storage = try privateStore()
        try write(plan.source.dir + "/one", "content")
        let first = try await plan.preview()
        let id = try await first.approve()
        let receipt = try await first.job.execute(first.request, recovery: storage)
        XCTAssertTrue(receipt.complete)
        let pending = storage + "/.whisk-transaction"
        try fm.moveItem(atPath: storage + "/.whisk-complete-" + id, toPath: pending)
        let identity = try XCTUnwrap(FileID.read(pending))
        let inspected = try await WhiskJob().inspect(destination: plan.destination.dir, recovery: storage, id: id)
        XCTAssertFalse(inspected.complete)
        try write(plan.source.dir + "/two", "new")
        let second = try await plan.preview()
        _ = try await second.approve()
        await assertStale(second, approved: true, recovery: storage)
        XCTAssertNil(try FileID.read(plan.destination.dir + "/two"))
        XCTAssertEqual(try FileID.read(pending), identity)
        try write(pending + "/unaccounted", "unrelated")
        do {
            _ = try await WhiskJob().inspect(destination: plan.destination.dir, recovery: storage, id: id)
            XCTFail("Unexpected private entry escaped inspection")
        } catch { XCTAssertTrue(error is UserError) }
        XCTAssertEqual(try String(contentsOfFile: pending + "/unaccounted", encoding: .utf8), "unrelated")
        XCTAssertEqual(try String(contentsOfFile: plan.destination.dir + "/one", encoding: .utf8), "content")
    }

    func testRecreatedDeletionIsUncertainAndInspectionDoesNotTouchLaterWork() async throws {
        let plan = try localPlan(mode: .mirror)
        let storage = try privateStore()
        try write(plan.destination.dir + "/gone", "old")
        try write(plan.source.dir + "/new", "payload")
        let review = try await plan.preview()
        let id = try await review.approve()
        let receipt = try await review.job.execute(review.request, recovery: storage)
        XCTAssertTrue(receipt.complete)
        XCTAssertNil(try FileID.read(plan.destination.dir + "/gone"))
        try write(plan.destination.dir + "/gone", "recreated")
        try write(plan.destination.dir + "/extra", "keep")
        let checked = try await WhiskJob().inspect(destination: plan.destination.dir, recovery: storage, id: id)
        XCTAssertFalse(checked.complete)
        XCTAssertEqual(checked.uncertain, 1)
        XCTAssertEqual(try String(contentsOfFile: plan.destination.dir + "/gone", encoding: .utf8), "recreated")
        XCTAssertEqual(try String(contentsOfFile: plan.destination.dir + "/extra", encoding: .utf8), "keep")
    }

    func testInspectionRequiresExactIDAndCurrentDestination() async throws {
        let plan = try localPlan()
        let key = "PairSyncInspection.\(UUID())"
        defer { UserDefaults.standard.removePersistentDomain(forName: key) }
        let ws = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir,
                           defaults: try XCTUnwrap(UserDefaults(suiteName: key)),
                           recovery: RecoveryStore(root: URL(fileURLWithPath: try privateStore())))
        defer { ws.stop() }
        try await waitFor { ws.canPreview }
        let id = String(repeating: "b", count: 32)
        for invalid in ["", "../" + id, String(id.dropLast()), id + "\0", "g" + id.dropLast(), "a/\u{301}../b"] {
            ws.requestInspection()
            let prompt = try XCTUnwrap(ws.inspectionPrompt)
            XCTAssertTrue(ws.locked)
            ws.inspectJob(id: invalid, prompt: prompt)
            XCTAssertNotNil(ws.error)
            XCTAssertFalse(ws.isWorking)
            ws.error = nil
        }
        ws.requestInspection()
        let prompt = try XCTUnwrap(ws.inspectionPrompt)
        ws.right.open(try temporaryDirectory())
        try await waitFor { ws.right.isReady }
        ws.inspectJob(id: id, prompt: prompt)
        XCTAssertNotNil(ws.error)
        XCTAssertFalse(ws.isWorking)
        XCTAssertTrue(ws.outstandingJobs.isEmpty)
        XCTAssertNil(ws.interruption)
    }
}
