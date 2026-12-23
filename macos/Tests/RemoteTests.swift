import XCTest
@testable import WhiskApp

/// Browsing, connections, and syncs over real SSH, to a private server on this
/// Mac that Scripts/test-remote.sh provides.
@MainActor
final class RemoteTests: XCTestCase {
    private func connect() async throws -> RemoteHost {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["WHISK_TEST_HOST"] else { throw XCTSkip("Run Scripts/test-remote.sh for SSH tests.") }
        let ssh = SSH(config: env["WHISK_TEST_SSH_CONFIG"], helper: try XCTUnwrap(env["WHISK_TEST_ENGINE"]))
        var host = try XCTUnwrap(RemoteHost(name, ssh: ssh))
        let home = try await host.connect()
        guard host.isThisMac, home == env["WHISK_TEST_HOME"] else {
            throw UserError("Remote tests require the loopback fixture on this Mac.")
        }
        return host
    }

    func testQuickLookDownloadsOnlyOnePrivateFileAndRemovesIt() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        let name = "#' odd\n[?]*.bin"
        let original = URL(fileURLWithPath: root).appendingPathComponent(name)
        let bytes = Data([0, 1, 2, 255, 10, 13, 0, 200])
        try bytes.write(to: original)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: original.path)
        try write(root + "/unrelated")
        try FileManager.default.createSymbolicLink(atPath: root + "/link", withDestinationPath: name)
        for discardExplicitly in [true, false] {
            let items = try await host.list(root)
            let endpoint = SyncEndpoint(host: host, dir: root)
            let file = try XCTUnwrap(items.first { $0.name == name })
            let request = FilePreview(item: file, side: .left, endpoint: endpoint)
            let directory: URL
            do {
                let result = try await request.load()
                directory = result.url.deletingLastPathComponent()
                XCTAssertNotEqual(result.url.path, original.path)
                XCTAssertEqual(try Data(contentsOf: result.url), bytes)
                XCTAssertFalse(FileManager.default.isExecutableFile(atPath: result.url.path))
                XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: directory.path), [name])
                if discardExplicitly {
                    result.discardTemporaryCopy()
                    XCTAssertFalse(FileManager.default.fileExists(atPath: result.url.path))
                }
            }
            try await waitFor { !FileManager.default.fileExists(atPath: directory.path) }
            XCTAssertEqual(try Data(contentsOf: original), bytes)
            let link = try XCTUnwrap(items.first { $0.name == "link" })
            do {
                _ = try await FilePreview(item: link, side: .left, endpoint: endpoint).load()
                XCTFail("A link cannot be a preview download")
            } catch { XCTAssertTrue(error is UserError) }
            try (bytes + bytes).write(to: original)
            do {
                _ = try await request.load()
                XCTFail("A download exceeded the listed size")
            } catch { XCTAssertTrue(error is UserError) }
            try bytes.write(to: original)
        }
    }

    func testRemotePreviewRejectsSameSizeReplacementAndLiteralLinks() async throws {
        let host = try await connect()
        let dir = try temporaryDirectory()
        try write(dir + "/item", "old")
        try createFolder(dir + "/folder")
        try FileManager.default.createSymbolicLink(atPath: dir + "/alias", withDestinationPath: "folder")
        XCTAssertEqual(mkfifo(dir + "/pipe", 0o600), 0)
        let items = try await host.list(dir)
        XCTAssertEqual(items.filter(\.isDirectory).map(\.name), ["folder"])
        XCTAssertEqual(items.filter(\.isSymbolicLink).map(\.name), ["alias"])
        XCTAssertEqual(items.filter(\.canPreview).map(\.name), ["item"])
        try FileManager.default.removeItem(atPath: dir + "/item")
        try write(dir + "/item", "new")
        for name in ["item", "pipe", "alias"] {
            let item = try XCTUnwrap(items.first { $0.name == name })
            let request = FilePreview(item: item, side: .right, endpoint: .init(host: host, dir: dir))
            do {
                _ = try await request.load()
                XCTFail("Preview accepted a replaced or non-regular file: \(name)")
            } catch { XCTAssertTrue(error is UserError) }
        }
    }

    func testPaneConnectNavigateAndDisconnect() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        try write(root + "/local")
        let pane = FileBrowserViewModel(path: root)
        defer { pane.stop() }
        try await waitFor { pane.isReady }
        pane.selectAll()
        pane.hostInput = host.name
        pane.connect(ssh: host.ssh)
        XCTAssertFalse(pane.isReady)
        try await waitFor { !pane.isConnecting && !pane.isLoading }
        XCTAssertNil(pane.connectError)
        XCTAssertEqual(pane.remote, host)
        XCTAssertTrue(pane.selection.isEmpty)
        XCTAssertEqual(pane.path, ProcessInfo.processInfo.environment["WHISK_TEST_HOME"])
        let subfolder = try XCTUnwrap(pane.items.first)
        XCTAssertEqual(subfolder.name, "subfolder")
        pane.open(subfolder.path)
        XCTAssertEqual(pane.visibleItems.first, subfolder)
        XCTAssertEqual(pane.displayedEndpoint.dir, pane.home)
        try await waitFor { pane.isReady }
        XCTAssertEqual(pane.breadcrumbs.map(\.name), ["/", "~", "subfolder"])
        pane.goUp()
        try await waitFor { pane.isReady }
        XCTAssertEqual(pane.path, pane.home)
        pane.selectAll()
        // The login drops, as after sleep. The next folder opens on a new one.
        let selection = pane.selection
        try XCTUnwrap(pane.remote?.master).close()
        try await waitFor { pane.remote?.connectionLost == true }
        pane.refresh()
        try await waitFor { pane.isReady }
        XCTAssertNil(pane.loadError)
        XCTAssertEqual(pane.selection, selection)
        XCTAssertEqual(pane.remote?.connectionLost, false)
        try XCTUnwrap(pane.remote?.master).close()
        try await waitFor { pane.remote?.connectionLost == true }
        pane.open(subfolder.path)
        try await waitFor { pane.isReady }
        XCTAssertEqual(pane.path, subfolder.path)
        pane.disconnect()
        XCTAssertTrue(pane.visibleItems.isEmpty)
        XCTAssertTrue(pane.displayedSelection.isEmpty)
        XCTAssertNil(pane.displayedEndpoint.host)
        XCTAssertFalse(pane.hasListing)
        try await waitFor { pane.isReady }
        XCTAssertNil(pane.remote)
        XCTAssertEqual(pane.path, root)
        XCTAssertTrue(pane.selection.isEmpty)
        XCTAssertEqual(pane.items.map(\.name), ["local"])
    }

    func testSlowSSHShowsOnlyTheCurrentRequestAndBlocksStaleActions() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        let ws = Workspace(leftPath: root, rightPath: root)
        defer { ws.stop() }
        try await waitFor { ws.canPreview }
        let pane = ws.left
        pane.hostInput = host.name
        pane.connect(ssh: host.ssh)
        try await waitFor { pane.remote != nil && ws.canPreview }
        let previous = pane.endpoint
        let folder = try XCTUnwrap(pane.visibleItems.first)
        pane.toggle(folder)
        let checked = pane.selection
        let delay = URL(fileURLWithPath: pane.home).deletingLastPathComponent().appendingPathComponent("delay")
        try Data().write(to: delay, options: .withoutOverwriting)
        defer { try? FileManager.default.removeItem(at: delay) }
        let start = ContinuousClock.now
        pane.open(folder.path)
        XCTAssertFalse(pane.showsLoadingIndicator)
        try await waitFor { pane.showsLoadingIndicator }
        XCTAssertGreaterThanOrEqual(start.duration(to: .now), .milliseconds(150))
        XCTAssertEqual(pane.displayedEndpoint, previous)
        XCTAssertEqual(pane.displayedSelection, checked)
        XCTAssertEqual(pane.visibleItems, [folder])
        XCTAssertFalse(ws.canPreview)
        XCTAssertTrue(ws.right.isReady)
        ws.syncNow()
        ws.requestDeletion(folder, on: .left)
        XCTAssertFalse(ws.isWorking)
        XCTAssertNil(ws.folderPrompt)
        XCTAssertNil(ws.deletion)
        try FileManager.default.removeItem(at: delay)
        pane.returnToListing()
        XCTAssertFalse(pane.showsLoadingIndicator)
        try await waitFor { ws.canPreview }
        XCTAssertEqual(pane.selection, checked)
        try await Task.sleep(for: .milliseconds(850))
        XCTAssertEqual(pane.endpoint, previous)
        XCTAssertFalse(pane.showsLoadingIndicator)
        XCTAssertNil(pane.loadError)
        XCTAssertEqual(pane.visibleItems, [folder])
    }

    func testListsLargeFolders() async throws {
        let host = try await connect()
        // More than a pipe buffer of output: the old sftp lister hung forever here.
        let dir = try temporaryDirectory()
        for i in 0..<2000 { try Data().write(to: URL(fileURLWithPath: "\(dir)/file-with-a-longish-name-\(i).txt")) }
        let items = try await host.list(dir)
        XCTAssertEqual(items.count, 2000)
        let again = try await host.list(dir)
        XCTAssertEqual(again, items)
        XCTAssertTrue(items.allSatisfy { $0.remoteVersion != nil })
    }

    func testRemoteListingDetectsAnEditWithRestoredModificationTime() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        let dir = root + "/source"
        try createFolder(dir)
        try createFolder(root + "/target")
        let names = (0..<40).map { "name\($0)" } + ["-a", "é", "x\r", "a\nb", "'$(echo 1)*", "📄"]
        for name in names { try write(dir + "/" + name, "before") }
        try FileManager.default.createSymbolicLink(atPath: dir + "/broken", withDestinationPath: "missing")
        let paths = [".", "broken"] + names.reversed() + ["name0"]
        let stamps = try await host.versions(paths, in: dir).components(separatedBy: "\n")
        XCTAssertEqual(stamps.count, paths.count)
        XCTAssertEqual(stamps.last, stamps[paths.firstIndex(of: "name0")!])
        do {
            _ = try await host.versions(paths + ["missing"], in: dir)
            XCTFail("A partial metadata read was accepted")
        } catch { XCTAssertTrue(error is UserError) }
        let before = try await host.list(dir)
        let after = try await host.list(dir)
        XCTAssertEqual(after, before)
        let file = dir + "/name39"
        let prior = try FileVersion(file)
        let handle = try FileHandle(forWritingTo: URL(fileURLWithPath: file))
        try handle.write(contentsOf: Data("edited".utf8))
        try handle.close()
        let times = [timespec(tv_sec: 0, tv_nsec: 0), timespec(tv_sec: prior.modified, tv_nsec: prior.modifiedNanos)]
        XCTAssertEqual(utimensat(AT_FDCWD, file, times, 0), 0)
        let changed = try FileVersion(file)
        XCTAssertEqual(prior.id, changed.id)
        XCTAssertEqual(prior.size, changed.size)
        XCTAssertEqual(prior.modifiedNanos, changed.modifiedNanos)
        let listed = try XCTUnwrap(before.first { $0.name == "name39" })
        let refreshed = try await host.list(dir)
        let edited = try XCTUnwrap(refreshed.first { $0.name == listed.name })
        XCTAssertEqual(listed.modified, edited.modified)
        XCTAssertNotEqual(listed.remoteVersion, edited.remoteVersion)
        do {
            _ = try await FilePreview(item: listed, side: .left, endpoint: .init(host: host, dir: dir)).load()
            XCTFail("Restoring mtime cannot authorize a changed preview")
        } catch { XCTAssertTrue(error is UserError) }
    }

    func testListsAndDeletesOddNames() async throws {
        let host = try await connect()
        let dir = try temporaryDirectory()
        let names = [" lead", "two  spaces", "q\"uote", "it's", "a[1]", "star*", "café", "new\nline", "back\\slash", "$HOME", ".hidden"]
        for name in names { try Data("x".utf8).write(to: URL(fileURLWithPath: "\(dir)/\(name)")) }
        try FileManager.default.createDirectory(atPath: dir + "/sub dir", withIntermediateDirectories: true)
        try FileManager.default.createSymbolicLink(atPath: dir + "/link", withDestinationPath: dir + "/sub dir")

        let items = try await host.list(dir)
        XCTAssertEqual(Set(items.map(\.name)), Set(names + ["sub dir", "link"]))
        XCTAssertEqual(Set(items.filter(\.isDirectory).map(\.name)), ["sub dir"])
        XCTAssertNil(try XCTUnwrap(items.first { $0.name == "link" }).remoteVersion)
        XCTAssertEqual(items.first { $0.name == "café" }?.path, dir + "/café")

        for name in ["it's", "new\nline", "$HOME", "sub dir"] {
            let item = try XCTUnwrap(items.first { $0.name == name })
            let request = try await Deletion(item: item, on: .left, endpoint: .init(host: host, dir: dir), revision: UUID())
            try await request.perform()
            XCTAssertFalse(FileManager.default.fileExists(atPath: dir + "/" + name), name)
        }
        XCTAssertTrue(FileManager.default.fileExists(atPath: NSHomeDirectory()), "quoting kept rm away from $HOME")
    }

    func testMakesFoldersAndRenamesWithoutReplacing() async throws {
        let host = try await connect()
        let dir = try temporaryDirectory()
        let endpoint = SyncEndpoint(host: host, dir: dir)
        func give(_ name: String, to old: String?) async throws {
            let items = try await host.list(dir)
            let item = try old.map { old in try XCTUnwrap(items.first { $0.name == old }) }
            _ = try await Naming(item, on: .left, endpoint: endpoint, revision: UUID(), taken: []).perform(name)
        }
        func refused(_ name: String, to old: String?) async throws {
            do {
                try await give(name, to: old)
                XCTFail("\(old ?? "New folder") took the name \(name)")
            } catch { XCTAssertTrue(error.localizedDescription.contains("already taken"), error.localizedDescription) }
        }
        func names() throws -> Set<String> { Set(try FileManager.default.contentsOfDirectory(atPath: dir)) }

        for name in ["-n it's $HOME", "new\nline", "star*"] {
            try await give(name, to: nil)
            try await give(name + " \"2\"", to: name)
            XCTAssertEqual(try names(), [name + " \"2\""])
            try FileManager.default.removeItem(atPath: dir + "/" + name + " \"2\"")
        }
        try write(dir + "/file", "file")
        try createFolder(dir + "/folder")
        try FileManager.default.createSymbolicLink(atPath: dir + "/link", withDestinationPath: "nowhere")
        for name in ["file", "folder", "link"] {
            try await refused(name, to: nil)
            for other in ["file", "folder", "link"] where other != name { try await refused(name, to: other) }
        }
        XCTAssertEqual(try names(), ["file", "folder", "link"])
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: dir + "/folder"), [])

        // Only the case changes.
        for name in ["file", "folder", "link"] { try await give(name.uppercased(), to: name) }
        XCTAssertEqual(try names(), ["FILE", "FOLDER", "LINK"])
        XCTAssertEqual(try String(contentsOfFile: dir + "/FILE", encoding: .utf8), "file")
    }

    func testWildcardNamesDoNotMatchSiblings() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        for dir in ["x[1]", "x1", "star*", "starfish"] { try createFolder(root + "/r/" + dir) }
        try write(root + "/r/x1/in-x1")
        try write(root + "/r/starfish/fish")
        try createFolder(root + "/local")
        try createFolder(root + "/back")
        try write(root + "/local/new")

        let listed = try await host.list(root + "/r/x[1]")
        XCTAssertEqual(listed.map(\.name), [])
        let push = try SyncPlan(from: .init(dir: root + "/local"), to: .init(host: host, dir: root + "/r/x[1]"),
                                mode: .mirror, scope: .folder)
        try await push.compared().apply()
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/r/x[1]/new"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/r/x1/in-x1"))

        let pull = try SyncPlan(from: .init(host: host, dir: root + "/r"), to: .init(dir: root + "/back"),
                                mode: .update, scope: .selection(["star*"]))
        try await pull.compared().apply()
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: root + "/back"), ["star*"])
    }

    func testLiteralRemoteFolderPaths() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        try createFolder(root + "/src")
        try write(root + "/src/new", "contents")
        let paths = ["x[1]", "star*", "what?", "back\\slash", "apostrophe's  dir", "$data", "café",
                     "line\nbreak", " ends\\", "tab\tname", "a'b\\[*]?"]
        for name in paths {
            let base = root + "/test-\(UUID())"
            let dir = base + "/" + name
            try createFolder(dir)
            try createFolder(base + "/x1")
            try createFolder(base + "/starfish")
            try createFolder(base + "/whats")
            try createFolder(base + "/linebreak")
            try write(base + "/x1/keep")
            try write(base + "/starfish/keep")
            try write(base + "/whats/keep")
            try write(base + "/linebreak/keep")
            let source = SyncEndpoint(dir: root + "/src")
            let peer = SyncEndpoint(host: host, dir: dir)
            let listed = try await host.list(dir)
            XCTAssertTrue(listed.isEmpty, name)
            let push = try SyncPlan(from: source, to: peer, mode: .mirror, scope: .folder)
            try await push.compared().apply()
            XCTAssertEqual(try String(contentsOfFile: dir + "/new", encoding: .utf8), "contents")
            for sibling in ["x1", "starfish", "whats", "linebreak"] {
                XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: base + "/" + sibling), ["keep"])
            }
        }
    }

    func testRemoteDeleteRejectsInPlaceEditsAndFolderSwaps() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        let dir = root + "/remote"
        let path = dir + "/file"
        try createFolder(dir)
        try write(path, "old")
        let endpoint = SyncEndpoint(host: host, dir: dir)
        for swap in [false, true] {
            let listing = try await host.list(dir)
            let item = try XCTUnwrap(listing.first)
            let request = try await Deletion(item: item, on: .right, endpoint: endpoint, revision: UUID())
            if swap {
                try FileManager.default.moveItem(atPath: dir, toPath: root + "/previous")
                try createFolder(dir)
                try FileManager.default.linkItem(atPath: root + "/previous/file", toPath: path)
            } else {
                try write(path, "new")
            }
            do {
                try await request.perform()
                XCTFail("Changed item was deleted")
            } catch { XCTAssertTrue(error.localizedDescription.contains("changed"), error.localizedDescription) }
            XCTAssertEqual(try String(contentsOfFile: path, encoding: .utf8), "new")
        }
    }

    func testMissingFolderReportsTheReason() async throws {
        let host = try await connect()
        do {
            _ = try await host.list("/nonexistent-\(UUID())")
            XCTFail("expected an error")
        } catch {
            XCTAssertTrue(error.localizedDescription.contains("No such file"), error.localizedDescription)
        }
    }

    func testUnknownHostFailsWithSSHMessage() async throws {
        let host = try await connect()
        var bad = try XCTUnwrap(RemoteHost("nosuchhost.invalid", ssh: host.ssh))
        do {
            _ = try await bad.connect()
            XCTFail("expected an error")
        } catch let error as SSHConnectionIssue {
            XCTAssertEqual(error.reason, .name)
            XCTAssertTrue(error.localizedDescription.contains("nosuchhost.invalid"), error.localizedDescription)
        }
    }

    func testConnectionEditorDistinguishesTrustAndLoginFailures() async throws {
        let host = try await connect()
        let pane = FileBrowserViewModel(path: try temporaryDirectory())
        defer { pane.stop() }
        let cases: [(String, SSHConnectionIssue.Reason)] = [
            ("unknown", .unknownKey), ("changed", .changedKey), ("denied", .login)
        ]
        for (suffix, reason) in cases {
            pane.hostInput = "whisk-test-\(suffix)"
            XCTAssertNil(pane.connectError)
            pane.connect(ssh: host.ssh)
            try await waitFor { !pane.isConnecting }
            let issue = try XCTUnwrap(pane.connectError)
            XCTAssertEqual(issue.reason, reason, issue.detail)
            XCTAssertFalse(issue.detail.isEmpty)
            XCTAssertTrue(issue.title.contains(pane.hostInput))
            XCTAssertTrue(pane.editingConnection)
            XCTAssertNil(pane.remote)
        }
        pane.cancelConnect()
        XCTAssertNil(pane.connectError)
        XCTAssertTrue(pane.isReady)
    }

    func testSyncsBothWaysOverSSH() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        try createFolder(root + "/local/sub dir")
        try createFolder(root + "/remote/stale")
        try createFolder(root + "/back")
        try write(root + "/local/sub dir/café's.txt", "hi")

        let remote = SyncEndpoint(host: host, dir: root + "/remote")
        let push = try SyncPlan(from: .init(dir: root + "/local"), to: remote, mode: .mirror, scope: .folder)
        let review = try await push.compared()
        XCTAssertEqual(review.summary.deletions, 1)
        try await review.apply()
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/remote/sub dir/café's.txt"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: root + "/remote/stale"))

        let pull = try SyncPlan(from: remote, to: .init(dir: root + "/back"), mode: .update, scope: .selection(["sub dir"]))
        try await pull.compared().apply()
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/back/sub dir/café's.txt"))
    }
}
