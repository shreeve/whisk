import XCTest
@testable import WhiskApp

/// The whole window with one pane on another computer. Scripts/test-remote.sh
/// provides a private SSH server on this Mac.
@MainActor
final class RemoteWorkspaceTests: XCTestCase {
    private func fixture(helper: String? = nil) async throws -> (Workspace, String) {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["WHISK_TEST_HOST"] else { throw XCTSkip("Use Scripts/test-remote.sh") }
        let binary = try XCTUnwrap(env["WHISK_TEST_ENGINE"])
        let base = try temporaryDirectory()
        for dir in ["left", "right", "back"] { try createFolder(base + "/" + dir) }
        let domain = "WhiskTestNative.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: domain))
        addTeardownBlock { UserDefaults.standard.removePersistentDomain(forName: domain) }
        let ws = Workspace(leftPath: base + "/left", rightPath: base + "/back", defaults: defaults,
                           whiskExecutable: helper ?? binary)
        try await waitFor { ws.canPreview }
        ws.right.hostInput = name
        ws.right.connect(ssh: SSH(config: env["WHISK_TEST_SSH_CONFIG"], helper: binary))
        try await waitFor { !ws.right.isConnecting && !ws.right.isLoading }
        let host = try XCTUnwrap(ws.right.remote)
        let master = try XCTUnwrap(host.master)
        guard host.isThisMac, ws.right.path == env["WHISK_TEST_HOME"],
              master.home == (ws.right.path as NSString).deletingLastPathComponent + "/engine-home",
              master.address == "127.0.0.1" else { throw UserError("Expected disposable loopback SSH fixture.") }
        try master.check()
        ws.right.open(base + "/right")
        try await waitFor { ws.canPreview }
        return (ws, base)
    }

    func testCopiesBothWaysWithNamesLinksAndPermissions() async throws {
        let (ws, base) = try await fixture()
        defer { ws.stop() }
        let name = "# café ' [a]*\n☂"
        let source = ws.left.path + "/" + name
        try createFolder(source)
        try write(source + "/data", "payload")
        XCTAssertEqual(chmod(source + "/data", 0o640), 0)
        try FileManager.default.createSymbolicLink(atPath: source + "/dangling", withDestinationPath: "../absent")
        XCTAssertEqual(mkfifo(source + "/pipe", 0o600), 0)
        try write(ws.left.path + "/unselected")
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        for push in [true, false] {
            if !push {
                ws.left.open(base + "/back")
                try await waitFor { ws.canPreview }
                ws.chooseDirection(.rightToLeft)
            }
            ws.verifyContents = push
            ws.source.toggle(try XCTUnwrap(ws.source.items.first { $0.name == name }))
            let target = ws.destination.path
            ws.copySelection()
            try await waitFor(seconds: 30) { !ws.isWorking && ws.destination.isReady }
            XCTAssertNil(ws.error)
            let result = try XCTUnwrap(ws.transferResult, ws.status)
            XCTAssertEqual(result.receipt.skipped, push ? [.init(path: name + "/pipe", kind: "named pipe")] : [])
            XCTAssertTrue(result.receipt.ssh)
            XCTAssertTrue(result.detail.hasPrefix("3 items copied to "), result.detail)
            XCTAssertTrue(ws.source.selection.isEmpty)
            XCTAssertEqual(ws.destination.items.map(\.name), [name])
            XCTAssertEqual(try names(target), [name])
            let folder = target + "/" + name
            XCTAssertEqual(try text(folder + "/data"), "payload")
            XCTAssertEqual(try FileManager.default.attributesOfItem(atPath: folder + "/data")[.posixPermissions] as? Int, 0o640)
            XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: folder + "/dangling"), "../absent")
        }
    }

    /// The other computer's home folder is a natural place to send things.
    func testSyncsAFolderIntoTheHomeFolderAndBack() async throws {
        let (ws, base) = try await fixture()
        defer { ws.stop() }
        let home = whiskRoot(try XCTUnwrap(ws.right.remote?.master).home), name = "home-\(UUID())"
        defer { try? FileManager.default.removeItem(atPath: home + "/" + name) }
        try createFolder(ws.left.path + "/" + name)
        try write(ws.left.path + "/\(name)/file", "from here")
        ws.right.open(home)
        ws.left.refresh()
        try await waitFor { ws.canPreview && ws.right.path == home }
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review, ws.error ?? ws.status))
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
        XCTAssertEqual(try text(home + "/\(name)/file"), "from here")
        let pull = try SyncPlan(from: ws.right.endpoint, to: .init(dir: base + "/back"), mode: .update, scope: .selection([name]))
        try await pull.compared().apply()
        XCTAssertEqual(try text(base + "/back/\(name)/file"), "from here")
    }

    func testStoppingACopyLeavesTheLoginUsable() async throws {
        let (ws, base) = try await fixture()
        defer { ws.stop() }
        let master = try XCTUnwrap(ws.right.remote?.master)
        for push in [true, false] {
            let tree = (push ? ws.left : ws.right).path + "/Code-\(push)"
            try createFolder(tree)
            for n in 0..<4 { try Data(repeating: 0x42, count: 64_000_000).write(to: URL(fileURLWithPath: tree + "/\(n)")) }
            if !push { ws.left.open(base + "/back"); ws.chooseDirection(.rightToLeft) }
            ws.source.refresh()
            try await waitFor { ws.canPreview && ws.source.items.contains { $0.path == tree } }
            ws.source.toggle(try XCTUnwrap(ws.source.items.first { $0.path == tree }))
            ws.copySelection()
            try await waitFor { (ws.transferProgress?.bytesDone ?? 0) > 0 }
            let start = ContinuousClock.now
            ws.cancel()
            try await waitFor { !ws.isWorking }
            XCTAssertLessThan(ContinuousClock.now - start, .seconds(2))
            XCTAssertEqual(ws.status, "Copy stopped • Sync to finish")
            XCTAssertNil(ws.error)
            try master.check()
            // A file is complete or absent, and a sync finishes the rest.
            try await waitFor { ws.canPreview }
            for name in (try? names(ws.destination.path + "/Code-\(push)")) ?? [] {
                XCTAssertEqual(try FileVersion(ws.destination.path + "/Code-\(push)/" + name).size, 64_000_000, name)
            }
            ws.syncNow()
            try await waitFor(seconds: 60) { !ws.isWorking && ws.destination.isReady }
            if let review = ws.review { ws.apply(review) }
            try await waitFor(seconds: 60) { !ws.isWorking && ws.destination.isReady }
            XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
            XCTAssertEqual(try names(ws.destination.path + "/Code-\(push)"), ["0", "1", "2", "3"])
        }
    }

    func testQuickSyncRequiresReviewBeforeOverwritingInEitherSSHDirection() async throws {
        let (ws, _) = try await fixture()
        defer { ws.stop() }
        let local = ws.left.path + "/item", remote = ws.right.path + "/item"
        try write(local, "local")
        try write(remote, "remote")
        ws.left.refresh()
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        for direction in SyncDirection.allCases {
            ws.chooseDirection(direction)
            ws.source.selectAll()
            ws.syncNow()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review, ws.error ?? ws.status)
            XCTAssertEqual(review.firstPage.map(\.action), ["Replace"])
            XCTAssertTrue(review.summary.changesExisting)
            XCTAssertEqual(try String(contentsOfFile: local, encoding: .utf8), "local")
            XCTAssertEqual(try String(contentsOfFile: remote, encoding: .utf8), "remote")
            ws.dismissSheet(id: review.id)
        }
    }

    func testRemoteMirrorRequiresFreshReviewAndExactApproval() async throws {
        let (ws, _) = try await fixture()
        defer { ws.stop() }
        let target = ws.right.path
        try write(ws.left.path + "/file", "new")
        try write(target + "/file", "old contents")
        try write(target + "/extra", "keep")
        for deleting in [false, true] {
            ws.preview()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review, ws.error ?? "")
            XCTAssertTrue(review.summary.changesExisting)
            XCTAssertEqual(review.summary.deletions, deleting ? 1 : 0)
            XCTAssertEqual(review.firstPage.first { $0.path == "extra" }?.action, deleting ? "Delete" : "Keep")
            if !deleting { ws.deleteExtras = true }
            ws.apply(review)
            XCTAssertFalse(ws.isWorking)
            XCTAssertEqual(try String(contentsOfFile: target + "/extra", encoding: .utf8), "keep")
            XCTAssertEqual(try String(contentsOfFile: target + "/file", encoding: .utf8), "old contents")
            if deleting { ws.apply(review, consent: WhiskConsent(deletions: 1)) }
        }
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
        XCTAssertEqual(try String(contentsOfFile: target + "/file", encoding: .utf8), "new")
        XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/extra"))
    }

    func testRemotePreviewCanDeleteExtrasInPlace() async throws {
        let (ws, _) = try await fixture()
        defer { ws.stop() }
        let target = ws.right.path
        try write(ws.left.path + "/file", "new")
        try write(target + "/extra", "remove")
        ws.preview()
        try await waitFor { !ws.isWorking }
        let kept = try XCTUnwrap(ws.review, ws.error ?? "")
        ws.reviewExtras(kept, deleting: true)
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.presentation, kept.presentation)
        XCTAssertEqual(review.summary.deletions, 1)
        XCTAssertTrue(FileManager.default.fileExists(atPath: target + "/extra"))
        ws.apply(review, consent: WhiskConsent(deletions: 1))
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: target), ["file"])
    }

    func testRejectedHelperCannotFallBackOrClearSelection() async throws {
        let (ws, _) = try await fixture(helper: "/usr/bin/true")
        defer { ws.stop() }
        try write(ws.left.path + "/one")
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking }
        XCTAssertTrue(ws.error?.contains("helper") == true)
        XCTAssertEqual(ws.left.selection.count, 1)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), [])
    }
}
