import XCTest
@testable import WhiskApp

@MainActor
final class RecoveryManagementTests: XCTestCase {
    private let fm = FileManager.default

    private func refused(_ action: () async throws -> Void, line: UInt = #line) async {
        do {
            try await action()
            XCTFail("Unexpected recovery authorization", line: line)
        } catch {
            XCTAssertTrue(error is UserError, error.localizedDescription, line: line)
        }
    }

    func testLocalRecovery() async throws {
        try await exercise(nil)
    }

    func testInterruptedScanDoesNotPresentAnEmptySourceTotal() throws {
        let receipt = WhiskReceipt(planned: 1, published: 0, staged: 0, uncertain: 1,
                                   bytes: 0, publishedBytes: 0, skippedCount: 0, skippedConflicts: 0,
                                   sourceChanged: false, skipped: [], complete: false, pending: false)
        let target = try localPlan().destination
        let storage = try privateStore()
        let record = WhiskRecord(id: String(repeating: "a", count: 32), target: target, recovery: storage)
        let info = WhiskRecoveryInfo(path: storage + "/.whisk-preparing-" + record.id, archive: nil,
                                     archived: false, disposable: false, journalBytes: 128,
                                     retainedBytes: 524_288, retainedCount: 2, entries: 1)
        let review = try InterruptionReview(job: WhiskJob(), record: record, target: target, receipt: receipt, info: info)
        XCTAssertEqual(review.receipt.publicationSummary, "0 items changed · 0 bytes")
        XCTAssertNil(review.operation)
    }

    func testSSHRecovery() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_HOST"] else { throw XCTSkip("Use Scripts/test-remote.sh") }
        let ssh = SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"], helper: try XCTUnwrap(env["PAIRSYNC_TEST_ENGINE"]))
        var host = try XCTUnwrap(RemoteHost(name, ssh: ssh))
        let home = try await host.connect()
        guard host.isThisMac, home == env["PAIRSYNC_TEST_HOME"], host.master?.address == "127.0.0.1"
        else { throw UserError("Expected a disposable loopback SSH fixture.") }
        try await exercise(host)
    }

    private func exercise(_ host: RemoteHost?) async throws {
        let base = try localPlan()
        let target = SyncEndpoint(host: host, dir: base.destination.dir)
        let plan = try SyncPlan(from: base.source, to: target, mode: .update, scope: .folder)
        let storage = try privateStore()
        let sentinel = storage + "/dated archive"
        try write(sentinel, "untouched")
        let file = "two\n☂"
        try write(plan.source.dir + "/one", "ok")
        try write(plan.source.dir + "/" + file, "kept")
        let review = try await plan.preview()
        let id = try await review.approve()
        let complete = storage + "/.whisk-complete-" + id
        let pending = storage + "/.whisk-transaction"
        let archive = storage + "/.whisk-interrupted-" + id
        let receipt = try await review.job.execute(review.request, recovery: storage)
        XCTAssertTrue(receipt.complete)
        let check = try WhiskJob()
        let recovered = try await check.checkReceipt(target, recovery: storage, id: id, helper: host?.ssh.helper ?? "")
        XCTAssertEqual(recovered, receipt)
        await refused { try await check.disposeCompleted(id: id, confirmed: true) }
        func inspect() async throws -> WhiskJob {
            let job = try WhiskJob()
            _ = try await job.inspect(target, recovery: storage, id: id, helper: host?.ssh.helper ?? "")
            return job
        }
        let unconfirmed = try await inspect()
        await refused { try await unconfirmed.disposeCompleted(id: id, confirmed: false) }
        await refused { try await unconfirmed.disposeCompleted(id: id, confirmed: true) }
        let stale = try await inspect()
        try fm.moveItem(atPath: complete, toPath: pending)
        let live = target.dir + "/" + file
        try fm.moveItem(atPath: live, toPath: pending + "/1")
        try write(live, "later")
        let incomplete = try WhiskJob()
        let pendingReceipt = try await incomplete.checkReceipt(target, recovery: storage, id: id, helper: host?.ssh.helper ?? "")
        XCTAssertFalse(pendingReceipt.complete)
        XCTAssertTrue(pendingReceipt.pending)
        XCTAssertEqual(pendingReceipt.uncertain, 1)
        XCTAssertEqual(pendingReceipt.publicationSummary, "1 of 2 items changed · 2 bytes of 6 bytes")
        await refused { try await incomplete.archiveUncertain(id: id, confirmed: true) }
        await refused { try await stale.disposeCompleted(id: id, confirmed: true) }
        let job = try await inspect()
        let info = try await job.recoveryInfo()
        XCTAssertEqual(info.path, pending)
        XCTAssertFalse(info.archived)
        XCTAssertFalse(info.disposable)
        XCTAssertEqual(info.archive, archive)
        XCTAssertEqual(info.retainedBytes, 4)
        XCTAssertEqual(info.retainedCount, 1)
        XCTAssertEqual(info.entries, 2)
        XCTAssertGreaterThan(info.journalBytes, 0)
        let page = try await job.recoveryPage(offset: 0, limit: 1)
        let entry = try XCTUnwrap(page.first)
        XCTAssertEqual(entry.path, file)
        XCTAssertEqual(entry.action, "Add")
        XCTAssertEqual(entry.state, "Uncertain")
        XCTAssertEqual(entry.slot, "1")
        XCTAssertEqual(entry.retained, 4)
        XCTAssertEqual(entry.live, 5)
        XCTAssertTrue(entry.expected.contains("4 bytes"))
        XCTAssertTrue(try XCTUnwrap(entry.observed).contains("5 bytes"))
        XCTAssertTrue(try XCTUnwrap(entry.private).contains("4 bytes"))
        XCTAssertTrue(entry.installed)
        let next = try await job.recoveryPage(offset: 1, limit: 256)
        XCTAssertEqual(next.map(\.path), ["one"])
        await refused { try await job.archiveUncertain(id: id, confirmed: false) }
        await refused { try await job.archiveUncertain(id: id, confirmed: true) }
        let changed = try await inspect()
        try write(live, "other")
        await refused { try await changed.archiveUncertain(id: id, confirmed: true) }
        let protected = try await inspect()
        let marker = pending + "/restore-delete-acl-1"
        try createFolder(marker)
        await refused { try await protected.archiveUncertain(id: id, confirmed: true) }
        await refused { _ = try await inspect() }
        XCTAssertNotNil(try FileID.read(marker))
        try fm.removeItem(atPath: marker)
        let permission = try await inspect()
        XCTAssertEqual(chmod(pending + "/1", 0o400), 0)
        await refused { try await permission.archiveUncertain(id: id, confirmed: true) }
        let valid = try await inspect()
        let old = try XCTUnwrap(FileID.read(pending + "/1"))
        try await valid.archiveUncertain(id: id, confirmed: true)
        XCTAssertNil(try FileID.read(pending))
        XCTAssertEqual(try FileID.read(archive + "/1"), old)
        XCTAssertEqual(try String(contentsOfFile: live, encoding: .utf8), "other")
        XCTAssertEqual(try String(contentsOfFile: archive + "/1", encoding: .utf8), "kept")
        let archived = try await inspect()
        let archiveInfo = try await archived.recoveryInfo()
        XCTAssertTrue(archiveInfo.archived)
        XCTAssertFalse(archiveInfo.disposable)
        XCTAssertEqual(archiveInfo.path, archive)
        await refused { try await archived.disposeCompleted(id: id, confirmed: true) }

        try write(plan.source.dir + "/three", "new")
        let fresh = try await plan.preview()
        let key = try await fresh.approve()
        _ = try await fresh.job.execute(fresh.request, recovery: storage)
        let disposal = try WhiskJob()
        let checked = try await disposal.inspect(target, recovery: storage, id: key, helper: host?.ssh.helper ?? "")
        XCTAssertTrue(checked.complete)
        let eligible = try await disposal.recoveryInfo()
        XCTAssertTrue(eligible.disposable)
        try await disposal.disposeCompleted(id: key, confirmed: true)
        XCTAssertNil(try FileID.read(storage + "/.whisk-complete-" + key))
        XCTAssertEqual(try FileID.read(archive + "/1"), old)
        XCTAssertEqual(try String(contentsOfFile: sentinel, encoding: .utf8), "untouched")
        XCTAssertEqual(try String(contentsOfFile: target.dir + "/three", encoding: .utf8), "new")
    }

    func testWorkspaceDisposalRequiresCurrentSheetAndSeparateConsent() async throws {
        let plan = try localPlan()
        try write(plan.source.dir + "/item", "payload")
        let domain = "RecoveryReview.\(UUID())"
        defer { UserDefaults.standard.removePersistentDomain(forName: domain) }
        let ws = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir,
                           defaults: try XCTUnwrap(UserDefaults(suiteName: domain)),
                           recovery: RecoveryStore(root: URL(fileURLWithPath: try privateStore())))
        defer { ws.stop() }
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.verifyContents = true
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let record = try XCTUnwrap(ws.lastJob)
        ws.requestInspection()
        ws.manageLastJob(try XCTUnwrap(ws.inspectionPrompt))
        try await waitFor { !ws.isWorking }
        let first = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
        XCTAssertEqual(first.operation, .dispose)
        ws.manage(first, operation: .dispose, confirmed: false)
        ws.manage(first, operation: .archive, confirmed: true)
        XCTAssertEqual(ws.interruption?.id, first.id)
        ws.dismissSheet(id: first.id)
        ws.requestInspection()
        ws.inspectJob(id: record.id, prompt: try XCTUnwrap(ws.inspectionPrompt))
        try await waitFor { !ws.isWorking }
        let second = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
        ws.manage(first, operation: .dispose, confirmed: true)
        XCTAssertEqual(ws.interruption?.id, second.id)
        ws.manage(second, operation: .dispose, confirmed: true)
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.error)
        XCTAssertNil(ws.lastJob)
        XCTAssertNil(try FileID.read(second.info.path))
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/item", encoding: .utf8), "payload")
    }

    func testWorkspaceReinspectsLostArchiveReplyWithoutReplaying() async throws {
        let plan = try localPlan()
        let storage = try privateStore()
        try write(plan.source.dir + "/item", "original")
        let review = try await plan.preview()
        let id = try await review.approve()
        _ = try await review.job.execute(review.request, recovery: storage)
        let record = WhiskRecord(id: id, target: plan.destination, recovery: storage)
        let pending = storage + "/.whisk-transaction"
        try fm.moveItem(atPath: storage + "/.whisk-complete-" + id, toPath: pending)
        let live = plan.destination.dir + "/item"
        try write(live, "newer work")
        let domain = "ArchiveReview.\(UUID())"
        defer { UserDefaults.standard.removePersistentDomain(forName: domain) }
        let defaults = try XCTUnwrap(UserDefaults(suiteName: domain))
        defaults.set(record.saved, forKey: "lastWhiskJob")
        let ws = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir,
                           defaults: defaults, recovery: RecoveryStore(root: URL(fileURLWithPath: storage)))
        defer { ws.stop() }
        try await waitFor { ws.canPreview }
        ws.inspectLastJob()
        try await waitFor { !ws.isWorking }
        let first = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
        XCTAssertEqual(first.operation, .archive)
        XCTAssertEqual(ws.outstandingJobs, [record])
        ws.manage(first, operation: .archive, confirmed: false)
        XCTAssertEqual(ws.interruption?.id, first.id)
        XCTAssertNotNil(try FileID.read(pending))
        try write(live, "other work")
        ws.manage(first, operation: .archive, confirmed: true)
        try await waitFor { !ws.isWorking }
        XCTAssertNotNil(ws.error)
        XCTAssertEqual(ws.outstandingJobs, [record])
        XCTAssertNotNil(try FileID.read(pending))
        ws.error = nil

        // The receiver completes the action while the workspace has no reply.
        let receiver = try WhiskJob()
        _ = try await receiver.inspect(destination: record.destination, recovery: storage, id: id)
        try await receiver.archiveUncertain(id: id, confirmed: true)
        XCTAssertEqual(ws.outstandingJobs, [record])
        ws.inspectJob(record)
        try await waitFor { !ws.isWorking }
        let archived = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
        XCTAssertTrue(archived.info.archived)
        XCTAssertNil(archived.operation)
        XCTAssertFalse(archived.receipt.complete)
        XCTAssertTrue(ws.outstandingJobs.isEmpty)
        XCTAssertNil(try FileID.read(pending))
        XCTAssertNotNil(try FileID.read(archived.info.path + "/intent"))
        XCTAssertEqual(try String(contentsOfFile: live, encoding: .utf8), "other work")
    }
}
