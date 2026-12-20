import XCTest
@testable import PairSync

@MainActor
final class QuickCopyTests: XCTestCase {
    actor Timer {
        let start = ContinuousClock.now
        var first: Double?
        var copy: Double?
        var lastFile: WhiskTransfer.Sample?
        func update(_ event: QuickCopy.Event) {
            let seconds = (ContinuousClock.now - start) / .seconds(1)
            switch event {
            case .copying(let sample):
                if sample.bytes > 0, first == nil { first = seconds }
                if sample.path != nil { lastFile = sample }
            case .checking:
                if copy == nil { copy = seconds }
            case .fallback(let reason): print("FAST fallback", reason)
            default: break
            }
        }
    }

    func testThunderboltSelection() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Requires a verified Thunderbolt peer and Whisk.")
        }
        var host = try XCTUnwrap(RemoteHost(name))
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
        let calls = local + "/calls"
        let wrapper = local + "/wrapper"
        try write(wrapper, """
        #!/bin/sh
        if [ "$1" = --json ]; then echo copy >> \(shellQuote(calls)); fi
        exec \(shellQuote(binary)) "$@"
        """)
        XCTAssertEqual(chmod(wrapper, 0o700), 0)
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
                let store = RecoveryStore(root: URL(fileURLWithPath: local + "/store-\(key)-\(push)"))
                try write(calls, "")
                let timing = Timer()
                let result = try await QuickCopy.run(plan, store: store, whisk: wrapper, deep: mixed, willPublish: {},
                                                      report: { await timing.update($0) })
                let total = (ContinuousClock.now - timing.start) / .seconds(1)
                let receipt = try XCTUnwrap(result)
                let first = await timing.first
                let copy = await timing.copy
                print("FAST \(key) \(push ? "push" : "pull") first=\(first ?? -1) copy=\(copy ?? -1) total=\(total) bytes=\(receipt.bytes)")
                XCTAssertNotNil(first)
                let lastFile = await timing.lastFile
                XCTAssertEqual(lastFile?.files, count + (large ? 0 : mixed ? 1 : 2))
                XCTAssertTrue(lastFile?.path?.hasPrefix(tree + "/") == true || lastFile?.path == "second/.dot")
                XCTAssertEqual(receipt.files, count + (large ? 0 : 2))
                XCTAssertEqual(receipt.bytes, Int64(count * size + (large ? 0 : 3)))
                XCTAssertEqual(receipt.usedRsync, mixed)
                XCTAssertEqual(try String(contentsOfFile: calls, encoding: .utf8), "copy\n")
                XCTAssertTrue(store.hasLatest)
                let point = try store.lastSync()
                XCTAssertNotNil(point.copiedTrees)
                XCTAssertFalse(point.paths.all.contains(tree + "/g-0/file-0"))
                if !push && !large {
                    let original = try FileManager.default.attributesOfItem(atPath: back + "/" + tree + "/g-0/file-0")
                    let alias = try FileManager.default.attributesOfItem(atPath: back + "/" + tree + "/alias")
                    XCTAssertEqual(try XCTUnwrap(original[.systemFileNumber] as? NSNumber), alias[.systemFileNumber] as? NSNumber)
                    for (name, value) in links {
                        let path = back + "/" + tree + "/" + name
                        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: path), value)
                    }
                    let (point, undo) = try await store.undoPreview(using: [peer])
                    _ = try await transfer(undo, store: store, undoing: point)
                    XCTAssertFalse(FileManager.default.fileExists(atPath: back + "/" + tree))
                    if mixed { XCTAssertEqual(try String(contentsOfFile: back + "/second/.dot", encoding: .utf8), "previous") }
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
        var host = try XCTUnwrap(RemoteHost(name))
        _ = try await host.connect()
        let peer = host
        let remote = "/private/tmp/pairsync-guard-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 \(remote) && cd \(remote) && mkdir dir empty && echo value > dir/data && echo file > item")
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        for scenario in ["cancel", "late", "replace", "stale", "existing", "empty", "file", "edited", "tamper", "extra", "index"] {
            let local = try temporaryDirectory()
            let output = local + "/target"
            try createFolder(output)
            let store = RecoveryStore(root: URL(fileURLWithPath: local + "/history"))
            let names: [String]
            switch scenario {
            case "replace", "stale":
                try createFolder(output + "/item")
                names = ["dir", "item"]
            case "existing":
                try createFolder(output + "/dir")
                names = ["dir"]
            case "empty": names = ["empty"]
            case "file": names = ["item"]
            default: names = ["dir"]
            }
            let plan = try SyncPlan(from: .init(host: peer, dir: remote), to: .init(dir: output), mode: .update, scope: .selection(names))
            let job = Task {
                try await QuickCopy.run(plan, store: store, whisk: binary, copyOnly: scenario == "stale", willPublish: {
                    if scenario == "late" {
                        try Data("late".utf8).write(to: URL(fileURLWithPath: output + "/dir"))
                    } else if ["tamper", "extra", "index"].contains(scenario) {
                        // Change a nested entry after the writer has exited. No
                        // change to the enclosing batch's timestamp is needed.
                        let journal = store.journal(for: plan.destination)
                        let id = try String(contentsOf: journal, encoding: .utf8)
                        let directory = "/private/tmp/pairsync-stage-" + id
                        let children = try FileManager.default.contentsOfDirectory(atPath: directory)
                        let token = try XCTUnwrap(children.first { $0.hasPrefix("tree-") && !$0.hasSuffix(".folders") })
                        if scenario == "index" {
                            try Data("bad schedule".utf8).write(to: URL(fileURLWithPath: directory + "/" + token + ".folders"))
                            return
                        }
                        let file = directory + "/" + token + "/dir/" + (scenario == "tamper" ? "data" : "extra")
                        try Data("other\n".utf8).write(to: URL(fileURLWithPath: file))
                    } else if !["empty", "file", "edited"].contains(scenario) {
                        XCTFail("Unexpected publication for " + scenario)
                    }
                }, report: { event in
                    if scenario == "cancel", case .checking = event { withUnsafeCurrentTask { $0?.cancel() } }
                })
            }
            do {
                let receipt = try await job.value
                switch scenario {
                case "cancel", "late", "tamper", "extra", "index": XCTFail("Should have stopped")
                case "file":
                    XCTAssertEqual(receipt?.files, 1)
                    XCTAssertEqual(try String(contentsOfFile: output + "/item", encoding: .utf8), "file\n")
                case "empty":
                    XCTAssertEqual(receipt?.bytes, 0)
                    XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath: output + "/empty").isEmpty)
                case "edited":
                    XCTAssertNotNil(receipt)
                    try write(output + "/dir/data", "edited")
                    do {
                        _ = try await store.undoPreview(using: [peer])
                        XCTFail("Undo must protect subsequent edits")
                    } catch { XCTAssertTrue(error is UserError) }
                default:
                    XCTAssertNil(receipt)
                    XCTAssertFalse(store.hasLatest)
                    if scenario != "existing" { XCTAssertFalse(FileManager.default.fileExists(atPath: output + "/dir")) }
                }
            } catch {
                if scenario == "cancel" {
                    XCTAssertTrue(error is CancellationError)
                    XCTAssertFalse(FileManager.default.fileExists(atPath: output + "/dir"))
                } else if ["tamper", "extra", "index"].contains(scenario) {
                    XCTAssertTrue(error.localizedDescription.contains("staged folder changed"), error.localizedDescription)
                    XCTAssertFalse(FileManager.default.fileExists(atPath: output + "/dir"))
                } else if scenario == "late" {
                    XCTAssertTrue(error.localizedDescription.contains("dir (This Mac)"), error.localizedDescription)
                    XCTAssertEqual(try String(contentsOfFile: output + "/dir", encoding: .utf8), "late")
                } else { throw error }
                XCTAssertFalse(store.hasLatest)
            }
            XCTAssertFalse(FileManager.default.fileExists(atPath: store.journal(for: plan.destination).path))
        }
    }

    func testLiveSelectionAndMixedEdits() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Requires a verified Thunderbolt peer and Whisk.")
        }
        var host = try XCTUnwrap(RemoteHost(name))
        _ = try await host.connect()
        let peer = host
        let remote = "/private/tmp/pairsync-live-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 " + remote)
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        for scenario in ["churn", "swapped", "existing", "published"] {
            let local = try temporaryDirectory()
            let src = local + "/data"
            let dst = remote + "/" + scenario
            try createFolder(src)
            _ = try await peer.shell("mkdir " + dst)
            let store = RecoveryStore(root: URL(fileURLWithPath: local + "/history"))
            let endpoint = SyncEndpoint(host: peer, dir: dst)
            let mixed = scenario == "existing" || scenario == "published"
            if mixed {
                _ = try await peer.shell("cd " + dst + " && echo new > fresh && echo replacement > sibling")
                try write(src + "/sibling", "old")
            } else {
                try createFolder(src + "/tree")
                try write(src + "/tree/original", "contents")
            }
            let plan = try SyncPlan(from: mixed ? endpoint : .init(dir: src), to: mixed ? .init(dir: src) : endpoint,
                                    mode: .update, scope: .selection(mixed ? ["fresh", "sibling"] : ["tree"]))
            do {
                let result = try await QuickCopy.run(plan, store: store, whisk: binary, willPublish: {}) { event in
                    do {
                        switch event {
                        case .checking where scenario == "churn":
                            if FileManager.default.fileExists(atPath: src + "/tree/original") {
                                try FileManager.default.removeItem(atPath: src + "/tree/original")
                                try Data("later".utf8).write(to: URL(fileURLWithPath: src + "/tree/added"))
                            }
                        case .checking where scenario == "swapped":
                            try FileManager.default.moveItem(atPath: src + "/tree", toPath: src + "/previous")
                            try FileManager.default.createDirectory(atPath: src + "/tree", withIntermediateDirectories: false)
                        case .applying:
                            let item = scenario == "existing" ? "sibling" : "fresh"
                            try Data("local edit".utf8).write(to: URL(fileURLWithPath: src + "/" + item))
                        default: break
                        }
                    } catch { XCTFail(error.localizedDescription) }
                }
                XCTAssertEqual(scenario, "churn")
                XCTAssertEqual(result?.files, 1)
                let copied = try await peer.shell("cd " + dst + " && test ! -e tree/added && cat tree/original")
                XCTAssertEqual(copied, "contents")
            } catch {
                XCTAssertFalse(store.hasLatest)
                switch scenario {
                case "swapped":
                    XCTAssertTrue(error.localizedDescription.contains("Source item changed"), error.localizedDescription)
                    _ = try await peer.shell("test ! -e " + dst + "/tree")
                case "existing", "published":
                    let item = scenario == "existing" ? "sibling" : "fresh"
                    XCTAssertEqual(try String(contentsOfFile: src + "/" + item, encoding: .utf8), "local edit")
                    let expected = scenario == "existing" ? "Destination item changed" : "changed after publication"
                    XCTAssertTrue(error.localizedDescription.contains(expected), error.localizedDescription)
                default: throw error
                }
            }
        }
    }

    func testWorkspaceRoutesSelectionAndRefreshesReceipt() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Requires a verified Thunderbolt peer and Whisk.")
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
        workspace.useWhisk = true
        try await waitFor { workspace.canPreview }
        workspace.right.hostInput = name
        workspace.right.connect()
        try await waitFor { !workspace.right.isConnecting && !workspace.right.isLoading }
        let peer = try XCTUnwrap(workspace.right.remote)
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
        workspace.confirmCopy(prompt, dontAskAgain: true)
        try await waitFor { !workspace.isWorking && workspace.right.isReady }
        XCTAssertNil(workspace.error)
        XCTAssertTrue(try XCTUnwrap(workspace.transferResult).detail.hasPrefix("Whisk  ·"))
        XCTAssertEqual(workspace.transferResult?.skippedItems, [.init(path: "Code/endpoint", kind: .socket), .init(path: "Code/pipe", kind: .pipe)])
        XCTAssertTrue(workspace.log.entries.last?.message.contains("Code/pipe") == true)
        XCTAssertTrue(workspace.left.selection.isEmpty)
        XCTAssertEqual(workspace.right.items.count, 2)
        workspace.dismissTransferResult()
        workspace.left.selectAll()
        XCTAssertEqual(workspace.selectionSummary.intent, .preview)
        workspace.preview()
        try await waitFor { !workspace.isWorking }
        XCTAssertEqual(workspace.review?.preview.changes, [])
        workspace.dismissReview()
        workspace.chooseDirection(.rightToLeft)
        workspace.left.open(back)
        try await waitFor { workspace.canPreview }
        workspace.right.selectAll()
        XCTAssertEqual(workspace.selectionSummary.intent, .copy)
        workspace.copySelection()
        XCTAssertNil(workspace.copyPrompt)
        try await waitFor { !workspace.isWorking && workspace.left.isReady }
        XCTAssertNil(workspace.error)
        XCTAssertTrue(try XCTUnwrap(workspace.transferResult).detail.hasPrefix("Whisk  ·"))
        XCTAssertEqual(workspace.transferResult?.skippedItems, [])
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: back + "/Code/link"), "pipe")
        XCTAssertTrue(workspace.hasUndo)
        XCTAssertEqual(try String(contentsOfFile: back + "/Code/README", encoding: .utf8), "text")
    }
}
