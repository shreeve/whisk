import XCTest
@testable import PairSync

/// Exercise both rsync implementations and the real SSH transport against a
/// throwaway loopback host. Never run destructive fixtures on a different Mac.
@MainActor
final class RemoteTests: XCTestCase {
    private func connect() async throws -> RemoteHost {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_HOST"] else { throw XCTSkip("Run Scripts/test-remote.sh for SSH tests.") }
        let ssh = SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"])
        var host = try XCTUnwrap(RemoteHost(name, ssh: ssh))
        let home = try await host.connect()
        guard host.isThisMac, home == env["PAIRSYNC_TEST_HOME"] else {
            throw UserError("Remote tests require the loopback fixture on this Mac.")
        }
        return host
    }

    private func parallelFixture(upload: Bool = false, selected: Bool = true) async throws -> (SyncPlan, RecoveryStore) {
        let host = try await connect()
        let root = try temporaryDirectory()
        let source = root + "/source", target = root + "/target"
        try createFolder(source)
        try createFolder(target)
        var data = Data(count: (3 << 20) + 19)
        data.withUnsafeMutableBytes { arc4random_buf($0.baseAddress!, $0.count) }
        try data.write(to: URL(fileURLWithPath: source + "/new"))
        let plan = try SyncPlan(from: .init(host: upload ? nil : host, dir: source),
                                to: .init(host: upload ? host : nil, dir: target), mode: .update,
                                scope: selected ? .selection(["new"]) : .folder)
        return (plan, RecoveryStore(root: URL(fileURLWithPath: root + "/history")))
    }

    func testParallelMixedTransfersAndUndo() async throws {
        for upload in [true, false] {
            let (plan, store) = try await parallelFixture(upload: upload, selected: false)
            let source = plan.source.dir, target = plan.destination.dir
            try createFolder(source + "/sub")
            let odd = "/sub/#a'[?]\n.bin"
            try FileManager.default.copyItem(atPath: source + "/new", toPath: source + odd)
            XCTAssertEqual(chmod(source + odd, 0o640), 0)
            try write(source + "/edit", "new content")
            try write(target + "/edit", "old")
            try write(target + "/untouched", "keep me")
            let preview = try await store.preview(plan)
            XCTAssertTrue(preview.parallelCandidates(minimum: 256 << 20).isEmpty)
            XCTAssertEqual(Set(preview.parallelCandidates(minimum: 1).map(\.name)), ["new", String(odd.dropFirst())])
            do {
                let prepared = try await store.prepare(preview)
                let result = try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, count in
                    XCTAssertEqual(count, 2 * ((3 << 20) + 19))
                })
                XCTAssertEqual(result.status, 0, result.err)
                try await prepared.finish()
            }
            for path in ["/new", odd, "/edit"] {
                XCTAssertTrue(FileManager.default.contentsEqual(atPath: source + path, andPath: target + path))
                var s = stat()
                XCTAssertEqual(lstat(target + path, &s), 0)
                XCTAssertEqual(s.st_nlink, 1)
                if path == odd { XCTAssertEqual(s.st_mode & 0o777, 0o640) }
            }
            let unchanged = try await store.preview(plan)
            XCTAssertTrue(unchanged.changes.isEmpty)
            let (point, review) = try await store.undoPreview(using: [plan.source.host ?? plan.destination.host!])
            XCTAssertTrue(review.parallelCandidates(minimum: 1).isEmpty)
            _ = try await transfer(review, store: store, undoing: point)
            XCTAssertEqual(try String(contentsOfFile: target + "/edit", encoding: .utf8), "old")
            XCTAssertEqual(try Set(FileManager.default.contentsOfDirectory(atPath: target)), ["edit", "untouched"])
        }
    }

    func testParallelExclusivePublishAndLateArrival() async throws {
        for upload in [true, false] {
            let (plan, store) = try await parallelFixture(upload: upload)
            let target = plan.destination.dir + "/new"
            let prepared = try await store.prepare(plan.preview())
            do {
                _ = try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, count in
                    XCTAssertGreaterThan(count, 0)
                    try Data("late".utf8).write(to: URL(fileURLWithPath: target))
                })
                XCTFail("Must never replace an unapproved occupant")
            } catch { XCTAssertTrue(error is UserError) }
            XCTAssertEqual(try String(contentsOfFile: target, encoding: .utf8), "late")
            XCTAssertFalse(store.hasLatest)
        }
    }

    func testParallelCancelAndStaleApprovalPreserveUndo() async throws {
        for cancel in [true, false] {
            let (plan, store) = try await parallelFixture()
            let source = plan.source.dir + "/new"
            try write(plan.source.dir + "/first", "a")
            let first = try SyncPlan(from: plan.source, to: plan.destination, mode: .update, scope: .selection(["first"]))
            _ = try await transfer(first.preview(), store: store)
            let prepared = try await store.prepare(plan.preview())
            let job = Task {
                try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, _ in
                    XCTFail("Must recheck after staging")
                }, progress: { bytes, _ in
                    if bytes == (3 << 20) + 19 {
                        if cancel { withUnsafeCurrentTask { $0?.cancel() } }
                        else { try? Data("changed".utf8).write(to: URL(fileURLWithPath: source)) }
                    }
                })
            }
            do {
                _ = try await job.value
                XCTFail("Should have stopped before publication")
            } catch {
                if cancel { XCTAssertTrue(error is CancellationError) }
                else { XCTAssertTrue(error is UserError) }
            }
            XCTAssertTrue(store.hasLatest)
            XCTAssertFalse(FileManager.default.fileExists(atPath: plan.destination.dir + "/new"))
        }
    }

    func testParallelSkipsCompressibleSparseMirrorAndDisabled() async throws {
        let (plan, store) = try await parallelFixture(selected: false)
        let path = plan.source.dir + "/new"
        try Data(repeating: 65, count: 1 << 20).write(to: URL(fileURLWithPath: path))
        try write(plan.source.dir + "/sparse")
        XCTAssertEqual(truncate(plan.source.dir + "/sparse", 2 << 20), 0)
        let mirror = try SyncPlan(from: plan.source, to: plan.destination, mode: .mirror, scope: .folder)
        let mirrorReview = try await store.preview(mirror)
        XCTAssertTrue(mirrorReview.parallelCandidates(minimum: 1).isEmpty)
        let prepared = try await store.prepare(plan.preview())
        let compression = expectation(description: "Compression decision is logged")
        let sparse = expectation(description: "Sparse decision is logged")
        _ = try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, count in
            XCTAssertEqual(count, 0)
        }, notice: { line in
            if line.contains("new • All samples compress") { compression.fulfill() }
            if line.contains("sparse • Sparse file") { sparse.fulfill() }
        }).output()
        await fulfillment(of: [compression, sparse], timeout: 1)
        try await prepared.finish()
        let (manual, other) = try await parallelFixture()
        let ordinary = try await other.prepare(manual.preview())
        _ = try await ordinary.runTransfer(accelerated: false, minimum: 1, willApply: { _, count in
            XCTAssertEqual(count, 0)
        }).output()
        try await ordinary.finish()
    }


    func testParallelArchiveUsesSFTPWithoutWhisk() async throws {
        let (plan, store) = try await parallelFixture()
        let path = plan.source.dir + "/new"
        var data = try Data(contentsOf: URL(fileURLWithPath: path))
        data.resetBytes(in: 0..<65536)
        data.resetBytes(in: (data.count - 65536)..<data.count)
        try data.write(to: URL(fileURLWithPath: path))
        let size = Int64(data.count)
        let prepared = try await store.prepare(plan.preview())
        _ = try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, count in
            XCTAssertEqual(count, size)
        }, engineChanged: { engine in XCTAssertEqual(engine, .sftp) }).output()
        try await prepared.finish()
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: plan.destination.dir + "/new")), data)
    }

    func testParallelFallbackWithUnavailableSFTP() async throws {
        let (plan, store) = try await parallelFixture()
        let dir = try XCTUnwrap(ProcessInfo.processInfo.environment["PAIRSYNC_TEST_HOME"])
        let sentinel = dir + "/../no-sftp"
        try write(sentinel)
        defer { try? FileManager.default.removeItem(atPath: sentinel) }
        let prepared = try await store.prepare(plan.preview())
        let fallback = expectation(description: "SFTP failure starts a fresh preflight")
        _ = try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, count in
            XCTAssertEqual(count, 0)
        }, notice: { message in
            if message.contains("Rechecking") { fallback.fulfill() }
        }).output()
        await fulfillment(of: [fallback], timeout: 2)
        try await prepared.finish()
        XCTAssertFalse(FileManager.default.fileExists(atPath: prepared.stageJournal.path))
        XCTAssertTrue(store.hasLatest)
    }

    func testParallelSelectedFileRetiresInterruptedStage() async throws {
        let (plan, store) = try await parallelFixture()
        let prepared = try await store.prepare(plan.preview())
        let uuid = UUID().uuidString
        let stage = "/private/tmp/pairsync-stage-" + uuid
        try FileManager.default.createDirectory(atPath: stage, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        defer { try? FileManager.default.removeItem(atPath: stage) }
        try write(stage + "/" + UUID().uuidString, "partial")
        let interrupted = stage + "/.whisk-aB3456"
        try FileManager.default.createDirectory(atPath: interrupted, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        try write(interrupted + "/root", "incomplete")
        try write(prepared.stageJournal.path, uuid)
        try write(plan.source.dir + "/unselected", "must never transfer")
        _ = try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, count in
            XCTAssertEqual(count, (3 << 20) + 19)
        }).output()
        try await prepared.finish()
        XCTAssertFalse(FileManager.default.fileExists(atPath: stage))
        XCTAssertFalse(FileManager.default.fileExists(atPath: prepared.stageJournal.path))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: plan.destination.dir), ["new"])
    }


    func testParallelRejectsEditedStageBeforePublication() async throws {
        let (plan, store) = try await parallelFixture()
        let prepared = try await store.prepare(plan.preview())
        do {
            _ = try await prepared.runTransfer(accelerated: true, minimum: 1, willApply: { _, count in
                XCTAssertGreaterThan(count, 0)
                let uuid = try String(contentsOf: prepared.stageJournal, encoding: .utf8)
                let folder = URL(fileURLWithPath: "/private/tmp/pairsync-stage-" + uuid)
                let item = try XCTUnwrap(FileManager.default.contentsOfDirectory(at: folder, includingPropertiesForKeys: nil).first)
                let handle = try FileHandle(forWritingTo: item)
                try handle.write(contentsOf: Data(repeating: 0, count: 512))
                try handle.close()
            })
            XCTFail("An edited stage must never be published")
        } catch { XCTAssertTrue(error is UserError) }
        XCTAssertFalse(FileManager.default.fileExists(atPath: plan.destination.dir + "/new"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: prepared.stageJournal.path))
    }


    func testConnectFindsRsync3() async throws {
        let host = try await connect()
        let rsync = try XCTUnwrap(host.rsyncPath)
        XCTAssertTrue(FileManager.default.isExecutableFile(atPath: rsync))
        XCTAssertTrue(host.rsyncOptions(in: "/tmp").contains { $0.hasSuffix(" " + rsync) })
        XCTAssertNotEqual(host.ssh, SSH())
    }

    func testQuickLookDownloadsOnlyOnePrivateFileAndRemovesIt() async throws {
        var host = try await connect()
        let root = try temporaryDirectory()
        let name = "#' odd\n[?]*.bin"
        let original = URL(fileURLWithPath: root).appendingPathComponent(name)
        let bytes = Data([0, 1, 2, 255, 10, 13, 0, 200])
        try bytes.write(to: original)
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: original.path)
        try write(root + "/unrelated")
        try FileManager.default.createSymbolicLink(atPath: root + "/link", withDestinationPath: name)
        for binary in [host.rsync, .system] {
            host.rsync = binary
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
                if binary != .system {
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

    func testCancelInFlightSSHPushPreservesOriginalBytes() async throws {
        var host = try await connect()
        let root = try temporaryDirectory()
        let source = root + "/large"
        try Data(repeating: 0x42, count: 2_000_000).write(to: URL(fileURLWithPath: source))
        for binary in [host.rsync, .system] {
            host.rsync = binary
            let target = root + "/target-\(UUID())"
            try createFolder(target)
            try write(target + "/large", "previous document")
            let args = ["-ai", "--outbuf=L", "--bwlimit=128"] + host.rsyncOptions(in: target)
            let command = Command(rsyncTool, args + [source, host.rsyncTarget])
            let log = TransferLog()
            let task = Task {
                try await command.run { lines, isError in
                    await log.append(lines, isError: isError)
                }
            }
            defer { task.cancel() }
            try await waitFor { log.entries.contains { !$0.isError && $0.message.contains("large") } }
            task.cancel()
            do { _ = try await task.value; XCTFail("The push was not cancelled") }
            catch is CancellationError {}
            XCTAssertEqual(try String(contentsOfFile: target + "/large", encoding: .utf8), "previous document")
            let again = try await host.list(target)
            XCTAssertTrue(again.contains { $0.name == "large" })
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
        XCTAssertEqual(pane.path, ProcessInfo.processInfo.environment["PAIRSYNC_TEST_HOME"])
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
        let ws = Workspace(leftPath: root, rightPath: root,
                           recovery: RecoveryStore(root: URL(fileURLWithPath: root + "/recovery")))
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
        var fallback = host
        fallback.supportsBatchMetadata = false
        let standard = try await fallback.list(dir)
        XCTAssertEqual(standard, items)
    }

    func testBatchMetadataMatchesStatAndProtectsReviewedItems() async throws {
        let host = try await connect()
        XCTAssertTrue(host.supportsBatchMetadata)
        var fallback = host
        fallback.supportsBatchMetadata = false
        let root = try temporaryDirectory()
        let dir = root + "/source"
        try createFolder(dir)
        try createFolder(root + "/target")
        let names = (0..<40).map { "name\($0)" } + ["-a", "é", "x\r", "a\nb", "'$(echo 1)*", "📄"]
        for name in names { try write(dir + "/" + name, "before") }
        try FileManager.default.createSymbolicLink(atPath: dir + "/broken", withDestinationPath: "missing")
        let paths = [".", "broken"] + names.reversed() + ["name0"]
        let legacy = try await fallback.versions(paths, in: dir, includeFolderAccess: true)
        let batch = try await host.versions(paths, in: dir, includeFolderAccess: true)
        XCTAssertEqual(batch, legacy, "Undo receipts must survive the switch to batched reads")
        do {
            _ = try await host.versions(paths + ["missing"], in: dir)
            XCTFail("A partial metadata read was accepted")
        } catch { XCTAssertTrue(error is UserError) }
        let before = try await fallback.list(dir)
        let after = try await host.list(dir)
        XCTAssertEqual(after, before)
        let plan = try SyncPlan(from: .init(host: host, dir: dir), to: .init(dir: root + "/target"),
                                mode: .update, scope: .selection(Array(names.prefix(40))))
        let preview = try await plan.preview()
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
        await assertStale(preview)
    }

    func testTransientLockReportsItsChangedDirectoryBeforeWriting() async throws {
        let host = try await connect()
        for upload in [true, false] {
            let base = try temporaryDirectory()
            let source = base + "/src", target = base + "/dst"
            try createFolder(source)
            try createFolder(target)
            try createFolder(source + "/Code")
            try createFolder(source + "/Code/.git")
            try write(source + "/Code/.git/index", "unchanged")
            let plan = try SyncPlan(from: .init(host: upload ? nil : host, dir: source),
                                    to: .init(host: upload ? host : nil, dir: target),
                                    mode: .update, scope: .selection(["Code"]))
            let preview = try await plan.preview()
            let lock = source + "/Code/.git/index.lock"
            try write(lock, "temporary")
            try FileManager.default.removeItem(atPath: lock)
            do {
                _ = try await preview.verifiedCommand()
                XCTFail("A changed directory must invalidate the plan")
            } catch {
                let message = "Source item changed: Code/.git (\(plan.source.machine))"
                XCTAssertTrue(error.localizedDescription.contains(message), error.localizedDescription)
            }
            XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/Code"))
        }
    }

    func testRemoteUndoAcrossMetadataReaders() async throws {
        let host = try await connect()
        var legacy = host
        legacy.supportsBatchMetadata = false
        let root = try temporaryDirectory()
        let source = root + "/source", target = root + "/target"
        try createFolder(source)
        try createFolder(target)
        for i in 0..<36 { try write(source + "/file\(i)", "incoming") }
        try write(target + "/file1", "old")
        let store = RecoveryStore(root: URL(fileURLWithPath: root + "/history"))
        let plan = try SyncPlan(from: .init(dir: source), to: .init(host: legacy, dir: target),
                                mode: .update, scope: .folder)
        _ = try await transfer(plan.preview(), store: store)
        let (record, review) = try await store.undoPreview(using: [host])
        _ = try await transfer(review, store: store, undoing: record)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: target), ["file1"])
        XCTAssertEqual(try String(contentsOfFile: target + "/file1", encoding: .utf8), "old")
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
        XCTAssertEqual(Set(items.filter(\.isDirectory).map(\.name)), ["sub dir", "link"])
        XCTAssertEqual(items.first { $0.name == "café" }?.path, dir + "/café")

        for name in ["it's", "new\nline", "$HOME", "sub dir"] {
            let item = try XCTUnwrap(items.first { $0.name == name })
            let request = try await Deletion(item: item, on: .left, endpoint: .init(host: host, dir: dir), revision: UUID())
            try await request.perform()
            XCTAssertFalse(FileManager.default.fileExists(atPath: dir + "/" + name), name)
        }
        XCTAssertTrue(FileManager.default.fileExists(atPath: NSHomeDirectory()), "quoting kept rm away from $HOME")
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
        try await apply(push.preview())
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/r/x[1]/new"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/r/x1/in-x1"))

        let pull = try SyncPlan(from: .init(host: host, dir: root + "/r"), to: .init(dir: root + "/back"),
                                mode: .update, scope: .selection(["star*"]))
        try await apply(pull.preview())
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: root + "/back"), ["star*"])
    }

    func testLiteralRemoteFolderPathsWithBothRsyncServers() async throws {
        var host = try await connect()
        let root = try temporaryDirectory()
        try createFolder(root + "/src")
        try write(root + "/src/new", "contents")
        for binary in [host.rsync, .system] {
            host.rsync = binary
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
                try await apply(push.preview())
                XCTAssertEqual(try String(contentsOfFile: dir + "/new", encoding: .utf8), "contents")
                for sibling in ["x1", "starfish", "whats", "linebreak"] {
                    XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: base + "/" + sibling), ["keep"])
                }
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

    func testRemoteFolderSwapAfterVerificationCannotRedirectRsync() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        let source = SyncEndpoint(dir: root + "/source")
        let remote = SyncEndpoint(host: host, dir: root + "/receiver")
        try createFolder(source.dir)
        try createFolder(remote.dir)
        try write(source.dir + "/file", "new")
        try write(remote.dir + "/old")
        let plan = try SyncPlan(from: source, to: remote, mode: .mirror, scope: .folder)
        let command = try await plan.preview().verifiedCommand()
        try FileManager.default.moveItem(atPath: remote.dir, toPath: root + "/original")
        try createFolder(remote.dir)
        try write(remote.dir + "/important", "keep")
        let result = try await command.run()
        XCTAssertNotEqual(result.status, 0)
        XCTAssertTrue(result.err.contains("Remote folder changed"), result.err)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: remote.dir), ["important"])
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: root + "/original"), ["old"])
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
            pane.hostInput = "pairsync-test-\(suffix)"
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

    func testLoopbackAliasCannotMirrorParentOrCopyIntoItself() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        try createFolder(root + "/child")
        let child = SyncEndpoint(dir: root + "/child")
        let parent = SyncEndpoint(host: host, dir: root)
        for mode in SyncMode.allCases {
            await assertBlocked(try SyncPlan(from: child, to: parent, mode: mode, scope: .folder))
            await assertBlocked(try SyncPlan(from: parent, to: child, mode: mode, scope: .folder))
        }
    }

    func testSpecialFilesAreReportedInBothDirections() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        let src = root + "/src"
        try createFolder(src)
        XCTAssertEqual(mkfifo(src + "/pipe", 0o600), 0)
        _ = try await Command("/usr/bin/ruby", ["--disable-gems", "-rsocket", "-e",
            "Dir.chdir(ARGV.first); UNIXServer.new('endpoint').close", src]).run().output()
        try FileManager.default.createSymbolicLink(atPath: src + "/broken", withDestinationPath: "/missing")
        for upload in [true, false] {
            let dst = root + "/dst-\(upload)"
            try createFolder(dst)
            let target = SyncEndpoint(host: upload ? host : nil, dir: dst)
            let source = SyncEndpoint(host: upload ? nil : host, dir: src)
            let plan = try SyncPlan(from: source, to: target, mode: .update, scope: .folder)
            let preview = try await plan.preview()
            XCTAssertEqual(preview.skippedItems, [.init(path: "endpoint", kind: .socket), .init(path: "pipe", kind: .pipe)])
            XCTAssertEqual(preview.changes.filter { $0.name != "." }.map(\.name), ["broken"])
            let devices = try SyncPlan(from: .init(host: source.host, dir: "/dev"), to: target, mode: .update, scope: .selection(["null"]))
            let check = try await devices.preview()
            XCTAssertEqual(check.skippedItems, [.init(path: "null", kind: .character)])
            XCTAssertTrue(check.changes.isEmpty)
        }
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
        let preview = try await push.preview()
        XCTAssertEqual(preview.deletions, 1)
        try await apply(preview)
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/remote/sub dir/café's.txt"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: root + "/remote/stale"))

        let pull = try SyncPlan(from: remote, to: .init(dir: root + "/back"), mode: .update, scope: .selection(["sub dir"]))
        try await apply(pull.preview())
        XCTAssertTrue(FileManager.default.fileExists(atPath: root + "/back/sub dir/café's.txt"))
    }

    func testKeepExtrasUsesReviewedStampsAcrossSSHAndPreservesRequiredReplacement() async throws {
        let host = try await connect()
        for push in [true, false] {
            let root = try temporaryDirectory()
            try createFolder(root + "/src/photos")
            try createFolder(root + "/dst/photos/conflict")
            try write(root + "/src/photos/conflict", "incoming")
            try write(root + "/dst/photos/conflict/old")
            for i in 1...40 { try write(root + "/dst/photos/extra-\(i)") }
            let source = SyncEndpoint(host: push ? nil : host, dir: root + "/src")
            let destination = SyncEndpoint(host: push ? host : nil, dir: root + "/dst")
            let plan = try SyncPlan(from: source, to: destination, mode: .mirror, scope: .selection(["photos"]))
            let full = try await plan.preview()
            let kept = try await full.keepingExtras()
            XCTAssertEqual(full.deletions, 41)
            XCTAssertEqual(kept.paths.removed, ["photos/conflict/old"])
            XCTAssertEqual(kept.replacements, 1)
            try await apply(kept)
            XCTAssertEqual(try String(contentsOfFile: destination.dir + "/photos/conflict", encoding: .utf8), "incoming")
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: destination.dir + "/photos").count, 41)
        }
    }

    func testRemoteMirrorOnlyAppliesReviewedNamesWithBothServers() async throws {
        var host = try await connect()
        for binary in [host.rsync, .system] {
            host.rsync = binary
            for push in [true, false] {
                let root = try temporaryDirectory()
                try createFolder(root + "/src/photos/trip")
                try createFolder(root + "/dst/photos/trip")
                try write(root + "/src/photos/trip/new*", "approved")
                try write(root + "/dst/photos/trip/old?")
                let source = SyncEndpoint(host: push ? nil : host, dir: root + "/src")
                let destination = SyncEndpoint(host: push ? host : nil, dir: root + "/dst")
                let plan = try SyncPlan(from: source, to: destination, mode: .mirror, scope: .selection(["photos"]))
                let preview = try await plan.preview()
                XCTAssertEqual(preview.deletions, 1)
                let command = try await preview.verifiedCommand()
                try write(root + "/src/photos/trip/newer")
                try write(root + "/dst/photos/trip/old2", "keep")
                try write(root + "/dst/photos/.hidden", "keep")
                _ = try await command.run().output()
                let target = destination.dir + "/photos"
                XCTAssertEqual(Set(try FileManager.default.contentsOfDirectory(atPath: target + "/trip")), ["new*", "old2"])
                XCTAssertEqual(try String(contentsOfFile: target + "/trip/new*", encoding: .utf8), "approved")
                XCTAssertEqual(try String(contentsOfFile: target + "/trip/old2", encoding: .utf8), "keep")
                XCTAssertEqual(try String(contentsOfFile: target + "/.hidden", encoding: .utf8), "keep")
            }
        }
    }

    func testSelectedMirrorScopesAndReplacementsWithBothServers() async throws {
        var host = try await connect()
        for binary in [host.rsync, .system] {
            host.rsync = binary
            for push in [true, false] {
                let root = try temporaryDirectory()
                try createFolder(root + "/src/dir")
                try createFolder(root + "/dst/dir")
                try createFolder(root + "/dst/conflict")
                let names = ["#x", ";x", "dir", "conflict", " leading", "line\nbreak", "-x", "file*"]
                for name in names where name != "dir" { try write(root + "/src/" + name, name) }
                try write(root + "/src/file-sibling")
                try write(root + "/src/dir/new")
                try write(root + "/dst/dir/.hidden")
                try write(root + "/dst/other")
                try write(root + "/dst/conflict/old")
                let source = SyncEndpoint(host: push ? nil : host, dir: root + "/src")
                let destination = SyncEndpoint(host: push ? host : nil, dir: root + "/dst")
                let plan = try SyncPlan(from: source, to: destination, mode: .mirror, scope: .selection(names))
                let preview = try await plan.preview()
                XCTAssertEqual(preview.replacements, 1)
                XCTAssertEqual(preview.deletions, 2)
                try await apply(preview)
                XCTAssertEqual(Set(try FileManager.default.contentsOfDirectory(atPath: destination.dir)), Set(names + ["other"]))
                XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: destination.dir + "/dir"), ["new"])
                XCTAssertEqual(try String(contentsOfFile: destination.dir + "/conflict", encoding: .utf8), "conflict")
            }
        }
    }
}
