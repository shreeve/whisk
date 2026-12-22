import XCTest
@testable import WhiskApp

/// Exercise native transfers and the real SSH transport against a
/// throwaway loopback host. Never run destructive fixtures on a different Mac.
@MainActor
final class RemoteTests: XCTestCase {
    private func connect() async throws -> RemoteHost {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_HOST"] else { throw XCTSkip("Run Scripts/test-remote.sh for SSH tests.") }
        let ssh = SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"], helper: try XCTUnwrap(env["PAIRSYNC_TEST_ENGINE"]))
        var host = try XCTUnwrap(RemoteHost(name, ssh: ssh))
        let home = try await host.connect()
        guard host.isThisMac, home == env["PAIRSYNC_TEST_HOME"] else {
            throw UserError("Remote tests require the loopback fixture on this Mac.")
        }
        return host
    }

    func testSkipConflictsRechecksNestedMirrorOnBothSSHReceivers() async throws {
        let host = try await connect()
        for push in [true, false] {
            let pair = try localPlan()
            let src = SyncEndpoint(host: push ? nil : host, dir: pair.source.dir)
            let dst = SyncEndpoint(host: push ? host : nil, dir: pair.destination.dir)
            try createFolder(src.dir + "/parent")
            try createFolder(dst.dir + "/parent/conflict")
            try write(src.dir + "/parent/conflict", "incoming")
            try FileManager.default.linkItem(atPath: src.dir + "/parent/conflict", toPath: src.dir + "/alias")
            try write(src.dir + "/parent/new", "copy")
            try write(dst.dir + "/parent/conflict/old", "keep")
            try write(dst.dir + "/parent/extra", "delete")
            let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
            let review = try await plan.preview()
            XCTAssertEqual(review.summary.conflicts, 1)
            let reduced = try await review.job.skipConflicts(review.request, count: 1)
            XCTAssertEqual(reduced.conflicts, 0)
            XCTAssertEqual(reduced.deletions, 1)
            XCTAssertEqual(reduced.skippedConflicts, 2)
            XCTAssertEqual(reduced.bytes, 4)
            let protected = try await review.job.page(offset: 0, limit: 10, action: "Protect")
            XCTAssertEqual(protected.map(\.path), ["alias", "parent/conflict"])
            let consent = WhiskConsent(quiescent: true, deletions: 1, skippedConflicts: 2)
            let id = try await review.job.approve(review.request, consent: consent)
            let storage = try privateStore()
            let receipt = try await review.job.execute(review.request, recovery: storage)
            XCTAssertTrue(receipt.complete)
            XCTAssertEqual(receipt.skipped.map(\.kind), [.conflictAlias, .conflict])
            XCTAssertEqual(receipt.skipped.map(\.path), protected.map(\.path))
            let check = try WhiskJob()
            let recovered = try await check.checkReceipt(dst, recovery: storage, id: id, helper: host.ssh.helper)
            XCTAssertEqual(recovered, receipt)
            let omissions = try await check.skippedPage(offset: 0, limit: 256)
            XCTAssertEqual(omissions, receipt.skipped)
            let inspector = try WhiskJob()
            let inspected = try await inspector.inspect(dst, recovery: storage, id: id, helper: host.ssh.helper)
            XCTAssertEqual(receipt, inspected)
            let page = try await inspector.skippedPage(offset: 1, limit: 1)
            XCTAssertEqual(page, [SkippedItem(path: "parent/conflict", kind: .conflict)])
            XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/alias"))
            XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/parent/extra"))
            XCTAssertEqual(try String(contentsOfFile: dst.dir + "/parent/new", encoding: .utf8), "copy")
            XCTAssertEqual(try String(contentsOfFile: dst.dir + "/parent/conflict/old", encoding: .utf8), "keep")
        }
    }

    func testNewFoldersBesideMatchingFileOnBothSSHReceivers() async throws {
        let host = try await connect()
        let fm = FileManager.default
        let stamp = Date(timeIntervalSince1970: 1_700_000_000)
        for push in [true, false] {
            let pair = try localPlan()
            let src = SyncEndpoint(host: push ? nil : host, dir: pair.source.dir)
            let dst = SyncEndpoint(host: push ? host : nil, dir: pair.destination.dir)
            for endpoint in [src, dst] {
                let path = endpoint.dir + "/same"
                try write(path, "keep")
                try fm.setAttributes([.modificationDate: stamp], ofItemAtPath: path)
            }
            let file = dst.dir + "/same"
            let original = try XCTUnwrap(fm.attributesOfItem(atPath: file)[.systemFileNumber] as? NSNumber)
            for name in ["first", "last"] {
                try createFolder(src.dir + "/" + name)
                try write(src.dir + "/" + name + "/data", name)
            }
            let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .selection(["first", "same", "last"]))
            let review = try await plan.preview()
            XCTAssertEqual(review.rows.first { $0.path == "same" }?.action, "Skip")
            let receipt = try await apply(review)
            XCTAssertEqual(receipt.published, 4)
            XCTAssertEqual(try fm.attributesOfItem(atPath: file)[.systemFileNumber] as? NSNumber, original)
            XCTAssertEqual(try String(contentsOfFile: file, encoding: .utf8), "keep")
            for name in ["first", "last"] {
                XCTAssertEqual(try String(contentsOfFile: dst.dir + "/" + name + "/data", encoding: .utf8), name)
            }
        }
    }

    func testUnselectedSourceAliasSurvivesUnrelatedConflictReduction() async throws {
        let host = try await connect()
        for push in [true, false] {
            let pair = try localPlan()
            let src = SyncEndpoint(host: push ? nil : host, dir: pair.source.dir)
            let dst = SyncEndpoint(host: push ? host : nil, dir: pair.destination.dir)
            try write(src.dir + "/incoming", "copy")
            try FileManager.default.linkItem(atPath: src.dir + "/incoming", toPath: src.dir + "/outside")
            try write(src.dir + "/occupied", "new")
            try write(dst.dir + "/occupied", "keep")
            let plan = try SyncPlan(from: src, to: dst, mode: .update, scope: .selection(["incoming", "occupied"]))
            let review = try await plan.preview(intent: .copy)
            let reduced = try await review.job.skipConflicts(review.request, count: 1)
            XCTAssertEqual(reduced.skippedConflicts, 1)
            XCTAssertEqual(reduced.bytes, 4)
            _ = try await review.job.approve(review.request, consent: WhiskConsent(skippedConflicts: 1))
            let receipt = try await review.job.execute(review.request, recovery: privateStore())
            XCTAssertTrue(receipt.complete)
            XCTAssertEqual(receipt.skipped.map(\.path), ["occupied"])
            XCTAssertEqual(try String(contentsOfFile: dst.dir + "/incoming", encoding: .utf8), "copy")
            XCTAssertEqual(try String(contentsOfFile: dst.dir + "/occupied", encoding: .utf8), "keep")
            XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/outside"))
        }
    }

    func testMixedTransferRequiresReviewAndLeavesLateArrivalsAlone() async throws {
        let host = try await connect()
        for push in [true, false] {
            let pair = try localPlan()
            let src = SyncEndpoint(host: push ? nil : host, dir: pair.source.dir)
            let dst = SyncEndpoint(host: push ? host : nil, dir: pair.destination.dir)
            try write(src.dir + "/new", "incoming")
            try write(src.dir + "/existing", "changed")
            try write(dst.dir + "/existing", "old")
            try write(dst.dir + "/unrelated", "stay")
            let plan = try SyncPlan(from: src, to: dst, mode: .update, scope: .selection(["new", "existing"]))
            let copy = try await plan.preview(intent: .copy)
            XCTAssertEqual(copy.summary.conflicts, 1)
            XCTAssertEqual(copy.rows.first { $0.path == "existing" }?.reason, "Occupied")
            await assertStale(copy)
            let review = try await plan.preview()
            XCTAssertTrue(review.summary.requiresQuiet)
            XCTAssertEqual(review.rows.map(\.action), ["Replace", "Add"])
            _ = try await review.approve()
            try write(dst.dir + "/new", "late")
            await assertStale(review, approved: true)
            XCTAssertEqual(try String(contentsOfFile: dst.dir + "/new", encoding: .utf8), "late")
            XCTAssertEqual(try String(contentsOfFile: dst.dir + "/existing", encoding: .utf8), "old")
            try await apply(plan.preview())
            for name in ["new", "existing", "unrelated"] {
                let value = try String(contentsOfFile: dst.dir + "/" + name, encoding: .utf8)
                XCTAssertEqual(value, name == "new" ? "incoming" : name == "existing" ? "changed" : "stay")
            }
            let finished = try await plan.preview()
            XCTAssertEqual(finished.summary.changes, 0)
        }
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

    func testCancelInFlightSSHPushPreservesOriginalBytes() async throws {
        try await cancelInFlight(push: true)
    }

    func testCancelInFlightSSHPullConfirmsCleanup() async throws {
        try await cancelInFlight(push: false)
    }

    func testStreamingDisconnectBeforeFinalListingPreservesBothSides() async throws {
        try await checkStreamingDisconnect(stagedFiles: 0)
    }

    func testStreamingDisconnectAfterTwoThousandPrivateFiles() async throws {
        try await checkStreamingDisconnect(stagedFiles: 2_048)
    }

    private func checkStreamingDisconnect(stagedFiles: Int) async throws {
        let host = try await connect()
        for push in [true, false] {
            let pair = try localPlan()
            let dir = pair.source.dir + "/Code"
            try createFolder(dir)
            try createFolder(dir + "/z")
            try write(dir + "/z/later", "later")
            try write(dir + "/a", "private")
            // Full 128-entry pages sort ahead of the marker. The receiver
            // must finish staging them before it can request the marker.
            for i in 0..<stagedFiles { try write(dir + "/0-\(i)", "file \(i)") }
            // A large payload and more names than the bounded queue keep
            // z undiscovered when the first page reaches private storage.
            try Data(repeating: 0x42, count: 64_000_000).write(to: URL(fileURLWithPath: dir + "/b"))
            for i in 0..<768 { try write(dir + "/f\(i)", "data") }
            let plan = try SyncPlan(from: .init(host: push ? nil : host, dir: pair.source.dir),
                                    to: .init(host: push ? host : nil, dir: pair.destination.dir),
                                    mode: .update, scope: .selection(["Code"]))
            let review = try await plan.preview(intent: .copy, streamCopy: true)
            XCTAssertTrue(review.summary.streaming)
            let id = try await review.approve()
            let storage = try privateStore()
            let privateRoot = storage + "/.whisk-preparing-" + id
            let task = Task { try await review.job.execute(review.request, recovery: storage) }
            defer { task.cancel() }
            try await waitFor { (try? String(contentsOfFile: privateRoot + "/tree/Code/a", encoding: .utf8)) == "private" }
            if stagedFiles > 0 {
                let staged = try FileManager.default.contentsOfDirectory(atPath: privateRoot + "/tree/Code")
                XCTAssertEqual(staged.filter { $0.hasPrefix("0-") }.count, stagedFiles)
            }
            XCTAssertFalse(FileManager.default.fileExists(atPath: pair.destination.dir + "/Code"))
            XCTAssertEqual(review.job.progress()?.phase, .streaming)
            let start = ContinuousClock.now
            task.cancel()
            do {
                _ = try await task.value
                XCTFail("Cancelled folder published")
            } catch let failure as WhiskJob.Failure {
                XCTAssertTrue(failure.cancelled)
                XCTAssertEqual(failure.unpublished, !push)
            }
            let stopped = ContinuousClock.now - start
            XCTAssertLessThan(stopped, .seconds(1))
            try await waitFor { !FileManager.default.fileExists(atPath: privateRoot) }
            if ProcessInfo.processInfo.environment["PAIRSYNC_WORKSPACE_PROFILE"] == "1" {
                print("WORKSPACE streaming cancel push=\(push) staged=\(stagedFiles) stopped=\(stopped) cleanup=\(ContinuousClock.now - start)")
            }
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: pair.destination.dir), [])
            XCTAssertEqual(try String(contentsOfFile: dir + "/z/later", encoding: .utf8), "later")
            for i in 0..<stagedFiles {
                XCTAssertEqual(try String(contentsOfFile: dir + "/0-\(i)", encoding: .utf8), "file \(i)")
            }
            try XCTUnwrap(host.master).check()
        }
    }

    private func cancelInFlight(push: Bool) async throws {
        let host = try await connect()
        let pair = try localPlan()
        let source = pair.source.dir + "/large"
        let target = pair.destination.dir + "/large"
        try write(target, "original")
        try Data(repeating: 0x42, count: 64 << 20).write(to: URL(fileURLWithPath: source))
        let plan = try SyncPlan(from: .init(host: push ? nil : host, dir: pair.source.dir),
                                to: .init(host: push ? host : nil, dir: pair.destination.dir),
                                mode: .update, scope: .folder)
        let review = try await plan.preview()
        let id = try await review.approve()
        let storage = try privateStore()
        let task = Task { try await review.job.execute(review.request, recovery: storage) }
        defer { task.cancel() }
        try await waitFor { FileManager.default.fileExists(atPath: storage + "/.whisk-preparing-" + id) }
        let start = ContinuousClock.now
        task.cancel()
        do {
            _ = try await task.value
            XCTFail("Cancelled transfer completed")
        } catch let failure as WhiskJob.Failure {
            XCTAssertTrue(failure.cancelled)
            XCTAssertEqual(failure.unpublished, !push, "Only the local receiver can attest to cleanup after disconnect.")
        }
        XCTAssertLessThan(ContinuousClock.now - start, .seconds(1))
        try await waitFor { !FileManager.default.fileExists(atPath: storage + "/.whisk-preparing-" + id) }
        XCTAssertEqual(try String(contentsOfFile: target, encoding: .utf8), "original")
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: pair.destination.dir), ["large"])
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
        let listed = try XCTUnwrap(before.first { $0.name == "name39" })
        let refreshed = try await host.list(dir)
        let edited = try XCTUnwrap(refreshed.first { $0.name == listed.name })
        XCTAssertEqual(listed.modified, edited.modified)
        XCTAssertNotEqual(listed.remoteVersion, edited.remoteVersion)
        do {
            _ = try await FilePreview(item: listed, side: .left, endpoint: plan.source).load()
            XCTFail("Restoring mtime cannot authorize a changed preview")
        } catch { XCTAssertTrue(error is UserError) }
        await assertStale(preview)
    }

    func testTransientLockCannotExpandScopeAndChangedDirectoryBlocksWrites() async throws {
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
            try write(lock, "late")
            let original = source + "/Code/.git"
            try FileManager.default.moveItem(atPath: original, toPath: source + "/moved")
            try createFolder(original)
            try write(original + "/index", "changed")
            await assertStale(preview)
            XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/Code"))
            try FileManager.default.removeItem(atPath: original)
            try FileManager.default.moveItem(atPath: source + "/moved", toPath: original)
            try FileManager.default.removeItem(atPath: lock)
            let fresh = try await plan.preview()
            try write(lock, "temporary")
            try FileManager.default.removeItem(atPath: lock)
            try write(original + "/late", "unreviewed")
            try await apply(fresh)
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: target + "/Code/.git"), ["index"])
            XCTAssertEqual(try String(contentsOfFile: target + "/Code/.git/index", encoding: .utf8), "unchanged")
        }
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
            try await apply(push.preview())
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

    func testRemoteFolderSwapAfterApprovalCannotRedirectPublication() async throws {
        let host = try await connect()
        let root = try temporaryDirectory()
        let source = SyncEndpoint(dir: root + "/source")
        let remote = SyncEndpoint(host: host, dir: root + "/receiver")
        try createFolder(source.dir)
        try createFolder(remote.dir)
        try write(source.dir + "/file", "new")
        try write(remote.dir + "/old")
        let plan = try SyncPlan(from: source, to: remote, mode: .mirror, scope: .folder)
        let review = try await plan.preview()
        _ = try await review.approve()
        try FileManager.default.moveItem(atPath: remote.dir, toPath: root + "/original")
        try createFolder(remote.dir)
        try write(remote.dir + "/important", "keep")
        await assertStale(review, approved: true)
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
            XCTAssertEqual(preview.summary.skipped, 2)
            XCTAssertEqual(preview.changes.map(\.path), ["broken"])
            let receipt = try await apply(preview)
            XCTAssertEqual(receipt.skipped, [.init(path: "endpoint", kind: .socket), .init(path: "pipe", kind: .pipe)])
            XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: dst + "/broken"), "/missing")
            let devices = try SyncPlan(from: .init(host: source.host, dir: "/dev"), to: target, mode: .update, scope: .selection(["null"]))
            let check = try await devices.preview()
            XCTAssertEqual(check.summary.skipped, 1)
            XCTAssertEqual(check.rows.first?.reason, "Special")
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

    func testKeepExtrasAcrossSSHStillBlocksTypeConflicts() async throws {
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
            let kept = try await SyncPlan(from: source, to: destination, mode: .update, scope: plan.scope).preview()
            XCTAssertEqual(full.summary.conflicts, 1)
            XCTAssertEqual(full.deletions, 40)
            XCTAssertEqual(kept.deletions, 0)
            XCTAssertEqual(kept.summary.conflicts, 1)
            await assertStale(kept)
            XCTAssertTrue(FileManager.default.fileExists(atPath: destination.dir + "/photos/conflict/old"))
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: destination.dir + "/photos").count, 41)
        }
    }

    func testRemoteMirrorOnlyAppliesReviewedNames() async throws {
        let host = try await connect()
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
            _ = try await preview.approve()
            try write(root + "/src/photos/trip/newer")
            try write(root + "/dst/photos/trip/old2", "keep")
            try write(root + "/dst/photos/.hidden", "keep")
            await assertStale(preview, approved: true)
            let target = destination.dir + "/photos"
            XCTAssertEqual(Set(try FileManager.default.contentsOfDirectory(atPath: target + "/trip")), ["old?", "old2"])
            XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/trip/new*"))
            XCTAssertEqual(try String(contentsOfFile: target + "/trip/old2", encoding: .utf8), "keep")
            XCTAssertEqual(try String(contentsOfFile: target + "/.hidden", encoding: .utf8), "keep")
        }
    }

    func testSelectedMirrorScopesAndReplacements() async throws {
        let host = try await connect()
        for push in [true, false] {
            let root = try temporaryDirectory()
            try createFolder(root + "/src/dir")
            try createFolder(root + "/dst/dir")
            try write(root + "/dst/conflict", "previous entry")
            let names = ["#x", ";x", "dir", "conflict", " leading", "line\nbreak", "-x", "file*"]
            for name in names where name != "dir" { try write(root + "/src/" + name, name) }
            try write(root + "/src/file-sibling")
            try write(root + "/src/dir/new")
            try write(root + "/dst/dir/.hidden")
            try write(root + "/dst/other")
            let source = SyncEndpoint(host: push ? nil : host, dir: root + "/src")
            let destination = SyncEndpoint(host: push ? host : nil, dir: root + "/dst")
            let plan = try SyncPlan(from: source, to: destination, mode: .mirror, scope: .selection(names))
            let preview = try await plan.preview()
            XCTAssertEqual(preview.summary.counts["Replace"], 1)
            XCTAssertEqual(preview.deletions, 1)
            try await apply(preview)
            XCTAssertEqual(Set(try FileManager.default.contentsOfDirectory(atPath: destination.dir)), Set(names + ["other"]))
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: destination.dir + "/dir"), ["new"])
            XCTAssertEqual(try String(contentsOfFile: destination.dir + "/conflict", encoding: .utf8), "conflict")
        }
    }
}
