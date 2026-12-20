import XCTest
@testable import PairSync

@MainActor
final class WhiskDirectoryTests: XCTestCase {
    // Run with the same two-Mac environment as WhiskPeerTests. Each target starts empty.
    func testNewTree() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Set PAIRSYNC_TEST_PEER and PAIRSYNC_TEST_WHISK for a disposable Thunderbolt copy.")
        }
        var host = try XCTUnwrap(RemoteHost(name))
        _ = try await host.connect()
        let peer = host
        let available = await WhiskTransfer.available(binary, host: peer)
        _ = try XCTUnwrap(available, "A verified Thunderbolt connection and Whisk are required.")
        let local = try temporaryDirectory()
        let remote = "/private/tmp/pairsync-directory-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 " + remote)
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        let large = env["PAIRSYNC_TREE_BENCH"] == "1"
        let calls = local + "/launches"
        let wrapper = local + "/count-whisk"
        try write(wrapper, """
        #!/bin/sh
        if [ "$1" = --json ]; then echo copy >> \(shellQuote(calls)); fi
        exec \(shellQuote(binary)) "$@"
        """)
        XCTAssertEqual(chmod(wrapper, 0o700), 0)
        let count = large ? 21_083 : 2_048
        let size = large ? 329316 : 4096
        let tree = "new [tree] #1"
        let source = local + "/original"
        try createFolder(source)
        try createFolder(source + "/" + tree)
        try createFolder(source + "/" + tree + "/empty")
        let random = try FileHandle(forReadingFrom: URL(fileURLWithPath: "/dev/urandom"))
        defer { try? random.close() }
        for i in 0..<(large ? count : count - 1) {
            let parent = source + "/" + tree + "/group-\(i / 128)"
            if i % 128 == 0 { try createFolder(parent) }
            let data = try XCTUnwrap(random.read(upToCount: size))
            XCTAssertEqual(data.count, size)
            try data.write(to: URL(fileURLWithPath: parent + "/item-\(i)"))
        }
        try write(source + "/not selected", "stay here")
        if !large {
            // Keep the reviewed file count and logical bytes fixed, with one shared inode.
            try FileManager.default.linkItem(atPath: source + "/" + tree + "/group-0/item-0",
                                             toPath: source + "/" + tree + "/alias")
            try createFolder(source + "/sibling")
            try createFolder(source + "/sibling/empty")
            try FileManager.default.createSymbolicLink(atPath: source + "/sibling/link", withDestinationPath: "empty")
            try FileManager.default.createSymbolicLink(atPath: source + "/sibling/absolute", withDestinationPath: local + "/missing")
            try FileManager.default.createSymbolicLink(atPath: source + "/sibling/relative", withDestinationPath: "../missing")
        }
        for run in 0..<(large ? 3 : 1) {
            for whisk in (run == 1 ? [false,true] : [true,false]) {
                let key = "\(run)-\(whisk ? "whisk" : "rsync")"
                let folder = remote + "/" + key
                _ = try await peer.shell("mkdir -m 700 " + folder)
                let back = local + "/" + key
                try createFolder(back)
                let endpoint = SyncEndpoint(host: peer, dir: folder)
                for push in [true, false] {
                    let plan = try SyncPlan(from: push ? .init(dir: source) : endpoint,
                                            to: push ? endpoint : .init(dir: back), mode: .update, scope: .selection(large ? [tree] : [tree, "sibling"]))
                    let store = RecoveryStore(root: URL(fileURLWithPath: local + "/history-\(key)-\(push)"))
                    let start = ContinuousClock.now
                    let preview = try await store.preview(plan)
                    XCTAssertEqual(preview.transferFiles, count)
                    let prepared = try await store.prepare(preview)
                    try write(calls, "")
                    let copy = ContinuousClock.now
                    let result = try await prepared.runTransfer(accelerated: whisk, whisk: wrapper,
                        willApply: { _, bytes in
                            guard bytes == (whisk ? Int64(count * size) : 0) else {
                                throw UserError("Wrong engine: staged \(bytes) bytes for \(key)")
                            }
                        }, notice: { print($0) })
                    _ = try result.output()
                    let verify = ContinuousClock.now
                    let launches = try String(contentsOfFile: calls, encoding: .utf8)
                    XCTAssertEqual(launches, whisk ? "copy\n" : "")
                    try await prepared.finish()
                    let end = ContinuousClock.now
                    XCTAssertTrue(store.hasLatest)
                    print("TREE \(key) \(push ? "push" : "pull") bytes=\(preview.transferBytes) plan=\((copy-start) / .seconds(1)) copy=\((verify-copy) / .seconds(1)) verify=\((end-verify) / .seconds(1)) total=\((end-start) / .seconds(1))")
                }
                XCTAssertFalse(FileManager.default.fileExists(atPath: back + "/not selected"))
                if !large {
                    let links = back + "/sibling/"
                    XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: links + "absolute"), local + "/missing")
                    XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: links + "relative"), "../missing")
                    if whisk { try await checkPublication(endpoint, tree: tree, binary: binary) }
                    let store = RecoveryStore(root: URL(fileURLWithPath: local + "/history-\(key)-false"))
                    let (point, undo) = try await store.undoPreview(using: [peer])
                    _ = try await transfer(undo, store: store, undoing: point)
                    XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: back).isEmpty)
                }
                _ = try await peer.shell("find " + folder + " -depth -delete")
                try FileManager.default.removeItem(atPath: back)
            }
        }
    }

    func testLargeManifestChecksMissingEntriesWithoutOverflowingRubyStack() async throws {
        // An empty folder with a large expected manifest exercises the real check
        // without having to create a hundred thousand files.
        let base = try temporaryDirectory()
        let source = base + "/src"
        let target = base + "/dst"
        try createFolder(source)
        try createFolder(target)
        let plan = try SyncPlan(from: .init(dir: source), to: .init(dir: target), mode: .update, scope: .folder)
        let stage = ParallelStage(plan: plan, folders: try await plan.validateFolders(),
                                  journal: URL(fileURLWithPath: base + "/journal"))
        let script = ParallelStage.treeChecks + "\ncheck_tree('.', fields)"
        var fields = [".", "d"]
        for i in 0..<120_000 { fields.append(contentsOf: [String(i), "1"]) }
        let result = try await stage.command(stage.source, script, fields).run()
        XCTAssertNotEqual(result.status, 0)
        XCTAssertEqual(result.failure, "Incomplete folder")
    }

    func testTreeSealCountsOnlyInternalHardLinksAndRechecksBeforePublish() async throws {
        let base = try temporaryDirectory()
        let source = base + "/src"
        let target = base + "/dst"
        try createFolder(source)
        try createFolder(target)
        let plan = try SyncPlan(from: .init(dir: source), to: .init(dir: target), mode: .update, scope: .folder)
        let stage = ParallelStage(plan: plan, folders: try await plan.validateFolders(),
                                  journal: URL(fileURLWithPath: base + "/journal"))
        try stage.record()
        let token = "tree-" + UUID().uuidString
        let parent = try await stage.command(stage.target, ParallelStage.create, [token, "0", "whisk"]).run().output()
        addTeardownBlock { try await stage.discard() }
        let tree = stage.root + "/" + token
        try createFolder(tree)
        try createFolder(tree + "/Code")
        try write(tree + "/Code/a", "hello!")
        try write(tree + "/Code/unrelated", "hello!")
        for name in ["b", "c"] {
            try FileManager.default.linkItem(atPath: tree + "/Code/a", toPath: tree + "/Code/" + name)
        }
        let script = ParallelStage.treeChecks + "\n" + ParallelStage.sealTree
        let output = try await stage.command(stage.target, script, [token, parent]).run().output()
        let seal = try ParallelStage.TreeSeal(output)
        XCTAssertEqual(seal.repeatedBytes, 12)
        let batch = ParallelStage.StagedBatch(names: ["Code"], token: token, seal: seal.digest, named: true)
        try FileManager.default.linkItem(atPath: tree + "/Code/b", toPath: base + "/outside")
        do {
            try await stage.publish([], directories: [], batch: batch, beforeLaunch: {})
            XCTFail("An external link must block publication")
        } catch {
            XCTAssertTrue(error.localizedDescription.contains("Hard link outside staged folder"))
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/Code"))
        XCTAssertEqual(try String(contentsOfFile: base + "/outside", encoding: .utf8), "hello!")
    }

    func testNumberedTreeReportsOriginalPathOnPublicationFailure() async throws {
        let base = try temporaryDirectory()
        let source = base + "/src", target = base + "/dst"
        try createFolder(source)
        try createFolder(target)
        let plan = try SyncPlan(from: .init(dir: source), to: .init(dir: target), mode: .update, scope: .folder)
        let stage = ParallelStage(plan: plan, folders: try await plan.validateFolders(),
                                  journal: URL(fileURLWithPath: base + "/journal"))
        try stage.record()
        let token = "tree-" + UUID().uuidString
        _ = try await stage.command(stage.target, ParallelStage.create, [token, "0", "whisk"]).run().output()
        addTeardownBlock { try await stage.discard() }
        let tree = stage.root + "/" + token
        try createFolder(tree)
        try createFolder(tree + "/0")
        XCTAssertEqual(mkfifo(tree + "/0/café\npipe", 0o600), 0)
        let batch = ParallelStage.StagedBatch(names: ["Code"], token: token, seal: "unused")
        do {
            try await stage.publish([], directories: [], batch: batch, beforeLaunch: {})
            XCTFail("A FIFO inside a private copy must stop publication")
        } catch {
            XCTAssertTrue(error.localizedDescription.contains("Code/café\\npipe (This Mac)"), error.localizedDescription)
            XCTAssertFalse(error.localizedDescription.contains("\n"))
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/Code"))
    }

    func testBatchGrouping() throws {
        let tiny = try FileChange("PS|>f+++++++++|4096|now|new/small")
        let folder = try FileChange("PS|cd+++++++++|0|now|new/")
        XCTAssertTrue(WhiskTree.candidates([folder, tiny]).isEmpty)
        let sub = try FileChange("PS|cd+++++++++|0|now|new/sub/")
        let big = try FileChange("PS|>f+++++++++|300000000|now|new/sub/big")
        let edit = try FileChange("PS|>f.s.......|300000000|now|existing")
        let groups = WhiskTree.candidates([big, sub, folder, tiny, edit])
        XCTAssertEqual(groups.map(\.name), ["new"])
        XCTAssertEqual(groups.first?.members.count, 4)
        XCTAssertEqual(groups.first?.size, 300004096)
        let flat = try (0..<2000).map { try FileChange("PS|>f+++++++++|4096|now|item-\($0)"[...]) }
        XCTAssertTrue(WhiskTree.candidates(Array(flat.prefix(1024))).isEmpty)
        XCTAssertEqual(WhiskTree.candidates(flat + [edit]).count, flat.count)
    }

    func testPrivateCleanupLeavesLinkTargetAlone() async throws {
        let base = try temporaryDirectory()
        let source = base + "/src"
        let target = base + "/dst"
        try createFolder(source)
        try createFolder(target)
        try write(source + "/outside", "untouched")
        let plan = try SyncPlan(from: .init(dir: source), to: .init(dir: target), mode: .update, scope: .folder)
        let stage = ParallelStage(preview: try await plan.preview(), journal: URL(fileURLWithPath: base + "/journal"))
        try stage.record()
        XCTAssertEqual(mkdir(stage.root, 0o700), 0)
        let clone = stage.root + "/tree-" + UUID().uuidString
        try createFolder(clone)
        try FileManager.default.createSymbolicLink(atPath: clone + "/link", withDestinationPath: source)
        try write(clone + "/item", "data")
        try write(clone + ".folders", "interrupted schedule")
        XCTAssertEqual(chmod(clone, 0o555), 0)
        try await stage.discard()
        XCTAssertFalse(FileManager.default.fileExists(atPath: stage.root))
        XCTAssertEqual(try String(contentsOfFile: source + "/outside", encoding: .utf8), "untouched")
    }

    private actor Recorder {
        var engines = [TransferEngine]()
        var messages = [String]()
        func record(_ engine: TransferEngine) { engines.append(engine) }
        func log(_ message: String) { messages.append(message) }
    }

    private func checkPublication(_ endpoint: SyncEndpoint, tree: String, binary: String) async throws {
        for scenario in ["late", "cancel", "failed", "mixed"] {
            let base = try temporaryDirectory()
            let back = base + "/back"
            try createFolder(back)
            var names = [tree]
            var exe = binary
            if scenario == "mixed" {
                names.append("edit")
                try write(back + "/edit", "older")
                _ = try await endpoint.host?.shell("printf updated > " + endpoint.dir + "/edit")
            } else if scenario == "failed" {
                exe = base + "/fail"
                try write(exe, """
                #!/bin/sh
                if [ "$1" = --whisk-protocol ]; then exec \(shellQuote(binary)) "$@"; fi
                echo '{"event":"error","message":"test disconnect"}'
                exit 1
                """)
                XCTAssertEqual(chmod(exe, 0o700), 0)
            }
            let plan = try SyncPlan(from: endpoint, to: .init(dir: back), mode: .update, scope: .selection(names))
            let store = RecoveryStore(root: URL(fileURLWithPath: base + "/history"))
            let prepared = try await store.prepare(store.preview(plan))
            let recorder = Recorder()
            let target = back + "/" + tree
            let job = Task {
                try await prepared.runTransfer(accelerated: true, whisk: exe, willApply: { _, bytes in
                    XCTAssertNotEqual(scenario, "cancel")
                    XCTAssertEqual(bytes == 0, scenario == "failed")
                    if scenario == "late" {
                        try FileManager.default.createDirectory(atPath: target, withIntermediateDirectories: false)
                    }
                }, engineChanged: { await recorder.record($0) }, notice: { await recorder.log($0) },
                progress: { bytes, _ in
                    if scenario == "cancel" && bytes > 0 { withUnsafeCurrentTask { $0?.cancel() } }
                })
            }
            do {
                _ = try await job.value.output()
                XCTAssertTrue(["mixed", "failed"].contains(scenario))
                try await prepared.finish()
                let engines = await recorder.engines
                XCTAssertEqual(engines, [.whisk, .rsync])
                if scenario == "mixed" {
                    XCTAssertEqual(try String(contentsOfFile: back + "/edit", encoding: .utf8), "updated")
                } else {
                    let messages = await recorder.messages
                    XCTAssertTrue(messages.contains { $0.contains("test disconnect") })
                }
            } catch {
                if scenario == "late" {
                    XCTAssertTrue(error is UserError)
                    XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: target).isEmpty)
                } else if scenario == "cancel" {
                    XCTAssertTrue(error is CancellationError)
                    XCTAssertFalse(FileManager.default.fileExists(atPath: target))
                } else { throw error }
                XCTAssertFalse(store.hasLatest)
            }
            XCTAssertFalse(FileManager.default.fileExists(atPath: prepared.stageJournal.path))
            XCTAssertFalse(FileManager.default.fileExists(atPath: prepared.snapshotJournal.path))
        }
    }
}
