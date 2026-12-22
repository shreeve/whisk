import XCTest
@testable import WhiskApp

@MainActor
final class QuickCopyTests: XCTestCase {
    func testThunderboltSelection() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Requires a verified Thunderbolt peer and Whisk.")
        }
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: binary)))
        _ = try await host.connect()
        let peer = host
        let local = try temporaryDirectory()
        let remote = "/private/tmp/pairsync-quick-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 " + remote)
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        let source = local + "/source"
        let tree = "Code [x] #1"
        try createFolder(source)
        try createFolder(source + "/" + tree)
        try createFolder(source + "/" + tree + "/empty")
        try createFolder(source + "/second")
        try write(source + "/second/.dot", "dot")
        try FileManager.default.createSymbolicLink(atPath: source + "/" + tree + "/link", withDestinationPath: "empty")
        var old = [timespec(tv_sec: 1_700_000_000, tv_nsec: 100), timespec(tv_sec: 1_700_000_000, tv_nsec: 100)]
        XCTAssertEqual(utimensat(AT_FDCWD, source + "/" + tree + "/link", &old, AT_SYMLINK_NOFOLLOW), 0)
        try write(source + "/private", "never copy")
        let links = ["absolute": source + "/private", "broken": "../../missing", "dangling": local + "/absent"]
        for (name, value) in links {
            try FileManager.default.createSymbolicLink(atPath: source + "/" + tree + "/" + name, withDestinationPath: value)
        }
        let large = env["PAIRSYNC_QUICK_BENCH"] == "1"
        let count = large ? 21083 : 384
        let size = large ? 329316 : 4096
        let random = try FileHandle(forReadingFrom: URL(fileURLWithPath: "/dev/urandom"))
        defer { try? random.close() }
        for i in 0..<count {
            let folder = source + "/" + tree + "/g-\(i / 128)"
            if i % 128 == 0 { try createFolder(folder) }
            let data = try XCTUnwrap(random.read(upToCount: size))
            try data.write(to: URL(fileURLWithPath: folder + "/file-\(i)"))
        }
        if !large {
            try FileManager.default.linkItem(atPath: source + "/" + tree + "/g-0/file-0",
                                             toPath: source + "/" + tree + "/alias")
        }
        XCTAssertNotNil(peer.ssh.thunderbolt)
        let recovery = remote + "/recovery"
        _ = try await peer.shell("mkdir -m 700 " + recovery)
        for mixed in large ? [false] : [false, true] {
            let key = mixed ? "mixed" : "fresh"
            let folder = remote + "/" + key
            let back = local + "/" + key
            try createFolder(back)
            _ = try await peer.shell("mkdir -m 700 " + folder + "; echo unrelated > " + folder + "/keep")
            try write(back + "/keep", "unrelated")
            if mixed {
                _ = try await peer.shell("mkdir " + folder + "/second; echo previous > " + folder + "/second/.dot")
                try createFolder(back + "/second")
                try write(back + "/second/.dot", "previous")
            }
            let endpoint = SyncEndpoint(host: peer, dir: folder)
            for push in [true, false] {
                let plan = try SyncPlan(from: push ? .init(dir: source) : endpoint, to: push ? endpoint : .init(dir: back),
                    mode: push ? .update : .mirror, scope: .selection(large ? [tree] : [tree, "second"]))
                let start = ContinuousClock.now
                let review = try await plan.preview(intent: mixed ? .preview : .copy, thunderbolt: true)
                XCTAssertEqual(review.request.remote?.route, "thunderbolt")
                XCTAssertEqual(review.summary.requiresQuiet, mixed)
                let copy = ContinuousClock.now
                let receipt = try await apply(review, recovery: push ? recovery : nil)
                let end = ContinuousClock.now
                print("FAST \(key) \(push ? "push" : "pull") plan=\((copy-start) / .seconds(1)) total=\((end-start) / .seconds(1)) bytes=\(receipt.bytes)")
                XCTAssertEqual(receipt.bytes, Int64(count * size + (large ? 0 : size + 3)))
                if !push && !large {
                    let original = try FileManager.default.attributesOfItem(atPath: back + "/" + tree + "/g-0/file-0")
                    let alias = try FileManager.default.attributesOfItem(atPath: back + "/" + tree + "/alias")
                    XCTAssertEqual(try XCTUnwrap(original[.systemFileNumber] as? NSNumber), alias[.systemFileNumber] as? NSNumber)
                    for (name, value) in links {
                        let path = back + "/" + tree + "/" + name
                        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: path), value)
                    }
                    XCTAssertEqual(try String(contentsOfFile: back + "/second/.dot", encoding: .utf8), "dot")
                    XCTAssertEqual(try FileVersion(back + "/" + tree + "/link").modified, 1_700_000_000)
                }
            }
            XCTAssertEqual(try String(contentsOfFile: source + "/private", encoding: .utf8), "never copy")
            XCTAssertEqual(try String(contentsOfFile: back + "/keep", encoding: .utf8), "unrelated")
            let keep = try await peer.shell("test ! -e " + folder + "/private && cat " + folder + "/keep")
            XCTAssertEqual(keep, "unrelated\n")
        }
    }

    func testQuickSyncBoundariesOnThunderbolt() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Requires a verified Thunderbolt peer and Whisk.")
        }
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: binary)))
        _ = try await host.connect()
        let peer = host
        XCTAssertNotNil(peer.ssh.thunderbolt)
        let base = "/private/tmp/pairsync-check-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 \(base) && mkdir -m 700 \(base)/dst \(base)/history")
        addTeardownBlock { _ = try await peer.shell("find " + base + " -depth -delete") }
        let src = try temporaryDirectory()
        try write(src + "/file", "incoming")
        let plan = try SyncPlan(from: .init(dir: src), to: .init(host: peer, dir: base + "/dst"),
                                mode: .update, scope: .selection(["file"]))
        let first = try await plan.preview(intent: .copy, thunderbolt: true)
        _ = try await first.approve()
        _ = try await peer.shell("echo unrelated > \(base)/dst/file")
        await assertStale(first, approved: true, recovery: base + "/history")
        let conflict = try await plan.preview(intent: .copy, thunderbolt: true)
        XCTAssertEqual(conflict.summary.conflicts, 1)
        let review = try await plan.preview(thunderbolt: true)
        XCTAssertTrue(review.summary.requiresQuiet)
        _ = try await review.approve()
        review.job.cancel()
        do {
            _ = try await review.job.execute(review.request, recovery: base + "/history")
            XCTFail("Cancelled approval was accepted")
        } catch let failure as WhiskJob.Failure {
            XCTAssertTrue(failure.cancelled)
            XCTAssertTrue(failure.unpublished)
        }
        let content = try await peer.shell("cat \(base)/dst/file")
        XCTAssertEqual(content, "unrelated\n")
    }

    func testLiveSelectionAndMixedEdits() async throws {
        let plan = try localPlan()
        try createFolder(plan.source.dir + "/tree")
        try write(plan.source.dir + "/tree/document", "new")
        try write(plan.source.dir + "/existing", "replacement")
        try write(plan.destination.dir + "/existing", "old")
        let review = try await plan.preview()
        _ = try await review.approve()
        try write(plan.source.dir + "/tree/document", "later")
        await assertStale(review, approved: true)
        XCTAssertNil(try FileID.read(plan.destination.dir + "/tree"))
        XCTAssertEqual(try String(contentsOfFile: plan.destination.dir + "/existing", encoding: .utf8), "old")
    }

    func testWorkspaceRoutesSelectionAndRefreshesReceipt() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_HOST"], let binary = env["PAIRSYNC_TEST_ENGINE"] else {
            throw XCTSkip("Use Scripts/test-remote.sh for the private receiver home.")
        }
        let base = try temporaryDirectory()
        let local = base + "/source"
        let back = base + "/back"
        try createFolder(local)
        try createFolder(back)
        try createFolder(local + "/Code")
        try write(local + "/Code/README", "text")
        XCTAssertEqual(mkfifo(local + "/Code/pipe", 0o600), 0)
        _ = try await Command("/usr/bin/ruby", ["--disable-gems", "-rsocket", "-e",
            "Dir.chdir(ARGV.first); UNIXServer.new('endpoint').close", local + "/Code"]).run().output()
        try FileManager.default.createSymbolicLink(atPath: local + "/Code/link", withDestinationPath: "pipe")
        try write(local + "/file", "hello")
        let key = "PairSyncTests." + UUID().uuidString
        defer { UserDefaults.standard.removePersistentDomain(forName: key) }
        let workspace = Workspace(leftPath: local, rightPath: back, defaults: try XCTUnwrap(UserDefaults(suiteName: key)),
                                  recovery: RecoveryStore(root: URL(fileURLWithPath: base + "/history")), whiskExecutable: binary)
        defer { workspace.stop() }
        workspace.useThunderboltData = true
        try await waitFor { workspace.canPreview }
        workspace.right.hostInput = name
        workspace.right.connect(ssh: SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"], helper: binary))
        try await waitFor { !workspace.right.isConnecting && !workspace.right.isLoading }
        let peer = try XCTUnwrap(workspace.right.remote)
        guard peer.isThisMac, workspace.right.path == env["PAIRSYNC_TEST_HOME"],
              peer.master?.home == (workspace.right.path as NSString).deletingLastPathComponent + "/engine-home" else {
            throw UserError("Expected an isolated receiver.")
        }
        let folder = "/private/tmp/pairsync-ui-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 " + folder)
        addTeardownBlock { _ = try await peer.shell("find " + folder + " -depth -delete") }
        workspace.right.open(folder)
        try await waitFor { workspace.canPreview }
        workspace.left.selectAll()
        XCTAssertEqual(workspace.selectionSummary.intent, .copy)
        workspace.copySelection()
        let prompt = try XCTUnwrap(workspace.copyPrompt)
        XCTAssertEqual(Set(prompt.items.map(\.name)), ["Code", "file"])
        XCTAssertFalse(workspace.isWorking)
        workspace.confirm(prompt, dontAskAgain: true)
        try await waitFor { !workspace.isWorking && workspace.right.isReady }
        XCTAssertNil(workspace.error)
        XCTAssertTrue(try XCTUnwrap(workspace.transferResult).detail.contains(" copied to "))
        XCTAssertEqual(workspace.transferResult?.skippedItems, [.init(path: "Code/endpoint", kind: .socket), .init(path: "Code/pipe", kind: .pipe)])
        XCTAssertTrue(workspace.log.entries.last?.message.contains("Code/pipe") == true)
        XCTAssertTrue(workspace.left.selection.isEmpty)
        XCTAssertEqual(workspace.right.items.count, 2)
        workspace.dismissTransferResult()
        workspace.left.selectAll()
        XCTAssertEqual(workspace.selectionSummary.intent, .preview)
        workspace.preview()
        try await waitFor { !workspace.isWorking }
        XCTAssertEqual(workspace.review?.summary.changes, 0)
        XCTAssertEqual(workspace.review?.summary.conflicts, 0)
        workspace.dismissSheet(id: try XCTUnwrap(workspace.review).id)
        workspace.chooseDirection(.rightToLeft)
        workspace.left.open(back)
        try await waitFor { workspace.canPreview }
        workspace.right.selectAll()
        XCTAssertEqual(workspace.selectionSummary.intent, .copy)
        workspace.copySelection()
        XCTAssertNil(workspace.copyPrompt)
        try await waitFor { !workspace.isWorking && workspace.left.isReady }
        XCTAssertNil(workspace.error)
        XCTAssertTrue(try XCTUnwrap(workspace.transferResult).detail.contains(" copied to "))
        XCTAssertEqual(workspace.transferResult?.skippedItems, [])
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: back + "/Code/link"), "pipe")
        XCTAssertTrue(workspace.outstandingJobs.isEmpty)
        XCTAssertNotNil(UserDefaults(suiteName: key)?.dictionary(forKey: "lastWhiskJob")?["id"] as? String)
        XCTAssertEqual(try String(contentsOfFile: back + "/Code/README", encoding: .utf8), "text")
    }
}
