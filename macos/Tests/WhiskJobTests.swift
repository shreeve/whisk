import XCTest
@testable import WhiskApp

@MainActor
final class WhiskJobTests: XCTestCase {
    func testQuickModeAndContentComparisonOnRestoredTimestamps() async throws {
        let base = try temporaryDirectory()
        let source = SyncEndpoint(dir: base + "/source"), target = SyncEndpoint(dir: base + "/target")
        let date = Date(timeIntervalSince1970: 1_700_000_000.5)
        for (endpoint, text) in [(source, "one"), (target, "two")] {
            try createFolder(endpoint.dir)
            try write(endpoint.dir + "/item", text)
            try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: endpoint.dir + "/item")
        }
        for quick in [true, false] {
            let plan = try SyncPlan(from: source, to: target, mode: .update, scope: .folder, checksum: !quick)
            let request = try WhiskRequest(plan, intent: .preview, verify: true, left: UUID(), right: UUID())
            let job = try WhiskJob()
            let summary = try await job.compare(request)
            let rows = try await job.page(offset: 0, limit: 1)
            let trusted = quick && summary.quickAvailable
            XCTAssertEqual(summary.quickMatches, trusted ? 1 : 0)
            XCTAssertEqual(rows.map(\.action), [trusted ? "Skip" : "Replace"])
            XCTAssertEqual(summary.requiresQuiet, !trusted)
            XCTAssertEqual(try String(contentsOfFile: target.dir + "/item", encoding: .utf8), "two")
        }
    }

    func testEmptyMirrorPagesAndConsent() async throws {
        let base = try temporaryDirectory()
        try createFolder(base + "/left")
        try createFolder(base + "/right")
        for i in 0...WhiskReview.pageSize { try write(base + "/right/" + String(format: "%03d", i)) }
        let domain = "PairSyncEmpty.\(UUID())"
        defer { UserDefaults.standard.removePersistentDomain(forName: domain) }
        let ws = Workspace(leftPath: base + "/left", rightPath: base + "/right",
                           defaults: try XCTUnwrap(UserDefaults(suiteName: domain)),
                           recovery: RecoveryStore(root: URL(fileURLWithPath: base + "/private")))
        defer { ws.stop() }
        try await waitFor { ws.canPreview }
        ws.deleteExtras = true
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertTrue(review.summary.requiresEmptyConfirmation)
        XCTAssertEqual(review.summary.deletions, 257)
        XCTAssertEqual(review.firstPage.count, 256)
        let tail = try await review.job.page(offset: 256, limit: 256)
        XCTAssertEqual(tail.map(\.path), ["256"])
        var consent = WhiskConsent(quiescent: true, deletions: 257)
        ws.apply(review, consent: consent)
        XCTAssertEqual(ws.review?.id, review.id)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path).count, 257)
        consent.confirmEmpty = true
        ws.apply(review, consent: consent)
        try await waitFor(seconds: 30) { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), [])
    }

    private func fixture(helper: String? = nil, prior: UserDefaults? = nil) async throws -> (Workspace, UserDefaults, String) {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_HOST"] else { throw XCTSkip("Use Scripts/test-remote.sh") }
        let binary = try XCTUnwrap(env["PAIRSYNC_TEST_ENGINE"])
        let base = try temporaryDirectory()
        for dir in ["left", "right", "back"] { try createFolder(base + "/" + dir) }
        let domain = "PairSyncNative.\(UUID())"
        let defaults = try XCTUnwrap(prior ?? UserDefaults(suiteName: domain))
        addTeardownBlock { UserDefaults.standard.removePersistentDomain(forName: domain) }
        let ws = Workspace(leftPath: base + "/left", rightPath: base + "/back", defaults: defaults,
                           recovery: RecoveryStore(root: URL(fileURLWithPath: base + "/history")),
                           whiskExecutable: helper ?? binary)
        try await waitFor { ws.canPreview }
        ws.right.hostInput = name
        ws.right.connect(ssh: SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"], helper: binary))
        try await waitFor { !ws.right.isConnecting && !ws.right.isLoading }
        let host = try XCTUnwrap(ws.right.remote)
        let master = try XCTUnwrap(host.master)
        guard host.isThisMac, ws.right.path == env["PAIRSYNC_TEST_HOME"],
              master.home == (ws.right.path as NSString).deletingLastPathComponent + "/engine-home",
              master.address == "127.0.0.1" else { throw UserError("Expected disposable loopback SSH fixture.") }
        try master.check()
        ws.right.open(base + "/right")
        try await waitFor { ws.canPreview }
        ws.verifyContents = true
        return (ws, defaults, base)
    }

    func testUploadAndInspectOnSeparateVolume() async throws {
        guard let mount = ProcessInfo.processInfo.environment["PAIRSYNC_TEST_VOLUME"] else {
            throw XCTSkip("Use Scripts/test-volume.sh")
        }
        let (ws, defaults, base) = try await fixture()
        defer { ws.stop() }
        guard mount.hasPrefix("/private/"), mount.hasSuffix("/test-volume"),
              try Directory(mount).id.device != Directory(base).id.device else {
            throw UserError("Expected a disposable APFS image.")
        }
        let dst = mount + "/remote"
        try createFolder(dst)
        try write(ws.left.path + "/upload", "over ssh")
        ws.right.open(dst)
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified, ws.error ?? ws.status)
        XCTAssertEqual(try String(contentsOfFile: dst + "/upload", encoding: .utf8), "over ssh")
        let saved = try XCTUnwrap(defaults.dictionary(forKey: "lastWhiskJob") as? [String: String])
        let record = try XCTUnwrap(WhiskRecord(saved: saved))
        XCTAssertEqual(record.recovery, mount + "/.pairsync-recovery-\(getuid())")
        ws.inspectLastJob()
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.status, "Whisk job completed", ws.error ?? "")
        ws.requestInspection()
        ws.inspectJob(id: record.id, prompt: try XCTUnwrap(ws.inspectionPrompt))
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.error)
        XCTAssertEqual(ws.status, "Whisk job completed")
        ws.dismissSheet(id: try XCTUnwrap(ws.sheet).id)

        // The top of the drive holds the recovery folder and can still receive.
        try write(ws.left.path + "/top", "top of the drive")
        let host = try XCTUnwrap(ws.right.remote)
        let push = try SyncPlan(from: ws.left.endpoint, to: .init(host: host, dir: mount), mode: .update, scope: .selection(["top"]))
        let review = try await push.preview()
        _ = try await review.approve()
        let receipt = try await review.job.execute(review.request, recovery: review.job.prepareUploadStorage())
        XCTAssertTrue(receipt.complete)
        XCTAssertEqual(try String(contentsOfFile: mount + "/top", encoding: .utf8), "top of the drive")
        try FileManager.default.removeItem(atPath: ws.left.path + "/top")

        // Only fill the script's disposable 256 MB image. The receiver must
        // be able to stop mid-stream without taking down the native caller.
        let fm = FileManager.default
        let volume = try fm.attributesOfFileSystem(forPath: mount)
        guard let capacity = volume[.systemSize] as? NSNumber, capacity.uint64Value <= 300_000_000 else {
            throw UserError("Expected the small disposable test image.")
        }
        try requireFixtureSpace(ws.left.path, bytes: 540_000_000)
        let path = ws.left.path + "/oversized"
        XCTAssertTrue(fm.createFile(atPath: path, contents: nil))
        let file = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        let block = Data(repeating: 0x31, count: 1_000_000)
        // Leave more unsent data than can fit in either endpoint's buffers.
        for _ in 0..<540 { try file.write(contentsOf: block) }
        try file.close()
        try write(ws.left.path + "/queued", "queued after oversized")
        let tree = ws.left.path + "/Code"
        try createFolder(tree)
        try write(tree + "/a", "private")
        try fm.copyItem(atPath: path, toPath: tree + "/oversized")
        try write(tree + "/queued", "queued after oversized")
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        let oversized = try XCTUnwrap(ws.left.items.first { $0.name == "oversized" })
        let queued = try XCTUnwrap(ws.left.items.first { $0.name == "queued" })
        let folder = try XCTUnwrap(ws.left.items.first { $0.name == "Code" })
        for selection in [[oversized], [oversized, queued], [folder]] {
            ws.left.deselectAll()
            for item in selection { ws.left.toggle(item) }
            ws.copySelection(skippingConfirmation: true)
            try await waitFor(seconds: 60) { !ws.isWorking && ws.right.isReady }
            let failed = try XCTUnwrap(ws.transferResult)
            XCTAssertFalse(failed.verified)
            XCTAssertTrue(failed.unpublished, ws.error ?? ws.status)
            XCTAssertTrue(ws.error?.localizedCaseInsensitiveContains("space") == true, ws.error ?? ws.status)
            XCTAssertEqual(ws.lastJob, record)
            XCTAssertTrue(ws.outstandingJobs.isEmpty)
            XCTAssertEqual(ws.left.selection.count, selection.count)
            XCTAssertFalse(fm.fileExists(atPath: dst + "/oversized"))
            XCTAssertFalse(fm.fileExists(atPath: dst + "/queued"))
            XCTAssertFalse(fm.fileExists(atPath: dst + "/Code"))
            XCTAssertEqual(try String(contentsOfFile: dst + "/upload", encoding: .utf8), "over ssh")
            XCTAssertFalse(try fm.contentsOfDirectory(atPath: record.recovery).contains { $0.contains(failed.id) })
            try XCTUnwrap(ws.right.remote?.master).check()
            ws.error = nil
        }
        // A new explicit copy should work over the same pinned login.
        ws.left.deselectAll()
        ws.left.toggle(queued)
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult).verified, ws.error ?? ws.status)
        XCTAssertEqual(try String(contentsOfFile: dst + "/queued", encoding: .utf8), "queued after oversized")
    }

    private func requireFixtureSpace(_ path: String, bytes: UInt64) throws {
        let info = try FileManager.default.attributesOfFileSystem(forPath: path)
        guard let free = info[.systemFreeSize] as? NSNumber, free.uint64Value >= bytes + 1_000_000_000 else {
            throw UserError("Insufficient local space for the test fixture and a 1 GB reserve.")
        }
    }

    func testSSHCopyAcrossLargeFileBoundary() async throws {
        let (ws, _, _) = try await fixture()
        defer { ws.stop() }
        let root = ws.source.path
        let remote = ws.destination.path
        let block = Data((0..<65536).map { UInt8(truncatingIfNeeded: $0) })
        let boundary = 268_435_456
        try requireFixtureSpace(root, bytes: UInt64(6 * boundary))
        let names = ["below", "above"]
        for (name, length) in zip(names, [boundary - 1, boundary + 1]) {
            let file = root + "/" + name
            XCTAssertTrue(FileManager.default.createFile(atPath: file, contents: nil))
            let handle = try FileHandle(forWritingTo: URL(fileURLWithPath: file))
            for offset in stride(from: 0, to: length, by: block.count) {
                try handle.write(contentsOf: block.prefix(min(length - offset, block.count)))
            }
            try handle.close()
        }
        let back = try temporaryDirectory()
        let peer = SyncEndpoint(host: try XCTUnwrap(ws.destination.remote), dir: remote)
        for push in [true, false] {
            let plan = try SyncPlan(from: push ? .init(dir: root) : peer,
                                    to: push ? peer : .init(dir: back), mode: .update, scope: .selection(names))
            let review = try await plan.preview(intent: .copy)
            XCTAssertEqual(review.request.remote?.route, "ssh")
            XCTAssertEqual(review.summary.bytes, Int64(2 * boundary))
            let receipt = try await apply(review)
            XCTAssertEqual(receipt.published, names.count)
            for name in names {
                let target = (push ? remote : back) + "/" + name
                XCTAssertTrue(FileManager.default.contentsEqual(atPath: root + "/" + name, andPath: target))
            }
        }
    }

    func testStreamingFolderProgressThroughDestinationRefresh() async throws {
        let (ws, _, _) = try await fixture()
        defer { ws.stop() }
        let tree = ws.source.path + "/Code"
        try createFolder(tree)
        for n in 0..<32 {
            try createFolder(tree + "/p\(n)")
            for file in 0..<64 { try write(tree + "/p\(n)/f\(file)", "copy") }
        }
        ws.source.refresh()
        try await waitFor { ws.canPreview }
        ws.source.toggle(try XCTUnwrap(ws.source.items.first { $0.name == "Code" }))
        let start = ContinuousClock.now
        ws.copySelection(skippingConfirmation: true)
        var first: Duration?
        var firstBytes: Duration?
        try await waitFor(seconds: 90) {
            if let p = ws.transferProgress {
                first = first ?? (ContinuousClock.now - start)
                if p.phase == .streaming && p.processed > 0 && firstBytes == nil {
                    firstBytes = .now - start
                    XCTAssertNil(p.fraction)
                    XCTAssertEqual(p.published, 0)
                    XCTAssertEqual(ws.transfer?.summary.streaming, true)
                    XCTAssertEqual(ws.lastJob?.id, ws.outstandingJobs.last?.id)
                    XCTAssertNotNil(ws.lastJob)
                }
            }
            return !ws.isWorking && ws.destination.isReady
        }
        let result = try XCTUnwrap(ws.transferResult, ws.error ?? ws.status)
        XCTAssertTrue(result.verified, ws.error ?? ws.status)
        XCTAssertEqual(result.bytes, 8192)
        XCTAssertEqual(result.receipt?.published, 2081)
        XCTAssertEqual(result.title, "Copy completed")
        XCTAssertEqual(ws.status, result.title)
        XCTAssertTrue(result.detail.hasPrefix("\(2081.formatted()) items copied"), result.detail)
        XCTAssertFalse(result.detail.contains("0 uncertain"))
        let elapsed = try XCTUnwrap(result.listingElapsed)
        XCTAssertGreaterThanOrEqual(elapsed, result.receiptElapsed)
        XCTAssertTrue(ws.destination.items.contains { $0.name == "Code" })
        XCTAssertTrue(ws.outstandingJobs.isEmpty)
        let initial = try XCTUnwrap(first)
        let copying = try XCTUnwrap(firstBytes)
        print("WORKSPACE streaming first=\(initial) bytes=\(copying) receipt=\(result.receiptElapsed) refresh=\(elapsed)")
        for n in 0..<32 {
            for file in 0..<64 {
                let path = ws.destination.path + "/Code/p\(n)/f\(file)"
                XCTAssertEqual(try String(contentsOfFile: path, encoding: .utf8), "copy")
            }
        }
    }

    func testWorkspaceProgressThroughDestinationRefresh() async throws {
        guard ProcessInfo.processInfo.environment["PAIRSYNC_WORKSPACE_PROFILE"] == "1" else {
            throw XCTSkip("Opt-in workspace timing on disposable SSH storage")
        }
        let (ws, _, _) = try await fixture()
        defer { ws.stop() }
        let names = (0..<2048).map { String(format: "payload-%04d", $0) }
        let payload = Data(repeating: 0x71, count: 4096)
        for name in names {
            try payload.write(to: URL(fileURLWithPath: ws.source.path + "/" + name))
        }
        ws.source.refresh()
        try await waitFor { ws.canPreview }
        ws.source.selectAll()
        let previous = ws.destination.revision
        let start = ContinuousClock.now
        ws.copySelection(skippingConfirmation: true)
        var first: Duration?
        var snapshots: [WhiskProgress] = []
        try await waitFor(seconds: 90) {
            if let snapshot = ws.transferProgress, snapshot != snapshots.last {
                snapshots.append(snapshot)
                first = first ?? (ContinuousClock.now - start)
            }
            return !ws.isWorking
        }
        let receipt = ContinuousClock.now
        try await waitFor { ws.destination.isReady }
        let end = ContinuousClock.now
        let result = try XCTUnwrap(ws.transferResult, ws.error ?? ws.status)
        XCTAssertTrue(result.verified)
        XCTAssertNotEqual(previous, ws.destination.revision)
        let listingTime = try XCTUnwrap(result.listingElapsed)
        XCTAssertGreaterThanOrEqual(listingTime, result.receiptElapsed)
        XCTAssertEqual(result.elapsed, listingTime)
        XCTAssertLessThanOrEqual(listingTime, (end - start) / .seconds(1))
        XCTAssertEqual(Set(ws.destination.items.map(\.name)), Set(names))
        XCTAssertEqual(result.bytes, Int64(names.count * payload.count))
        XCTAssertNil(ws.transferProgress)
        XCTAssertNil(ws.transferRate)
        for sample in snapshots {
            XCTAssertLessThanOrEqual(sample.published, sample.entries)
            XCTAssertLessThanOrEqual(sample.processed, sample.bytes)
        }
        let elapsed = try XCTUnwrap(first)
        print("WORKSPACE samples=\(snapshots.count) first=\(elapsed) receipt=\(receipt-start) refresh=\(end-receipt) total=\(end-start)")
        for name in names {
            let file = URL(fileURLWithPath: ws.destination.path + "/" + name)
            XCTAssertEqual(try Data(contentsOf: file), payload)
        }
    }

    /// Whisk keeps its recovery folder in the receiver's home folder, which is
    /// also a natural place to send things. Neither may block the other.
    func testHomeFoldersCanSendAndReceive() async throws {
        let (ws, _, base) = try await fixture()
        defer { ws.stop() }
        let home = whiskRoot(try XCTUnwrap(ws.right.remote?.master).home)
        let names = ["home-\(UUID())", "home-extra-\(UUID())"]
        defer { for name in names { try? FileManager.default.removeItem(atPath: home + "/" + name) } }
        try createFolder(ws.left.path + "/" + names[0])
        try write(ws.left.path + "/\(names[0])/file", "from here")
        ws.right.open(home)
        ws.left.refresh()
        try await waitFor { ws.canPreview && ws.right.path == home }
        ws.left.selectAll()
        // Sync one selected folder into the other computer's home folder.
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review, ws.error ?? ws.status))
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified, ws.error ?? ws.status)
        XCTAssertEqual(try String(contentsOfFile: home + "/\(names[0])/file", encoding: .utf8), "from here")

        // Sync the whole home folder. The recovery folder is not part of it.
        try write(ws.left.path + "/" + names[1], "extra")
        let host = try XCTUnwrap(ws.right.remote)
        let push = try SyncPlan(from: ws.left.endpoint, to: .init(host: host, dir: home), mode: .mirror, scope: .folder)
        let preview = try await push.preview()
        let rows = try await preview.job.page(offset: 0, limit: preview.summary.rows)
        XCTAssertTrue(rows.contains { $0.path == names[1] })
        XCTAssertFalse(rows.contains { $0.path.hasPrefix(".pairsync-recovery") }, "\(rows.map(\.path))")

        // And back, with this Mac's own recovery folder inside the receiving folder.
        let here = base + "/account"
        try createFolder(here + "/Library/Recovery")
        XCTAssertEqual(chmod(here + "/Library/Recovery", 0o700), 0)
        let pull = try SyncPlan(from: .init(host: host, dir: home), to: .init(dir: here), mode: .update, scope: .selection([names[0]]))
        let receipt = try await apply(pull.preview(), recovery: whiskRoot(here + "/Library/Recovery"))
        XCTAssertTrue(receipt.complete)
        XCTAssertEqual(try String(contentsOfFile: here + "/\(names[0])/file", encoding: .utf8), "from here")
    }

    func testSuccessOnReusedAliasPreservesOtherJob() async throws {
        let (first, defaults, _) = try await fixture()
        let target = first.destination.endpoint
        let path = whiskRoot(try XCTUnwrap(target.host?.master?.home) + "/.pairsync-recovery")
        let prior = WhiskRecord(id: String(repeating: "a", count: 32), target: target, recovery: path)
        defaults.set([prior.saved], forKey: "outstandingWhiskJobs")
        defaults.set(prior.saved, forKey: "lastWhiskJob")
        first.stop()
        let (ws, _, _) = try await fixture(prior: defaults)
        defer { ws.stop() }
        XCTAssertEqual(ws.outstandingJobs, [prior])
        try write(ws.left.path + "/new", "second receiver")
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified)
        let saved = try XCTUnwrap(defaults.dictionary(forKey: "lastWhiskJob") as? [String: String])
        XCTAssertEqual(saved["host"], prior.host)
        XCTAssertEqual(saved["recovery"], path)
        XCTAssertNotEqual(saved["id"], prior.id)
        XCTAssertEqual(ws.outstandingJobs, [prior])
        XCTAssertEqual(defaults.array(forKey: "outstandingWhiskJobs") as? [[String: String]], [prior.saved])
    }

    func testSyncMovesPastAVanishedFile() async throws {
        let plan = try localPlan()
        try write(plan.source.dir + "/keep")
        try write(plan.source.dir + "/gone")
        let domain = "PairSyncSourceSkips.\(UUID())"
        defer { UserDefaults.standard.removePersistentDomain(forName: domain) }
        let ws = Workspace(leftPath: plan.source.dir, rightPath: plan.destination.dir,
                           defaults: try XCTUnwrap(UserDefaults(suiteName: domain)),
                           recovery: RecoveryStore(root: URL(fileURLWithPath: try privateStore())))
        defer { ws.stop() }
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? ws.status)
        try FileManager.default.removeItem(atPath: plan.source.dir + "/gone")
        ws.apply(review)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let result = try XCTUnwrap(ws.transferResult, ws.error ?? ws.status)
        XCTAssertTrue(result.verified)
        XCTAssertEqual(result.skippedItems, [.init(path: "gone", kind: .gone)])
        XCTAssertEqual(result.title, "Sync completed with skips")
        XCTAssertFalse(result.needsAttention)
        XCTAssertEqual(ws.status, result.title)
        XCTAssertFalse(ws.statusNeedsAttention)
        XCTAssertNil(ws.error)
    }

    func testBoundedSkipsDuringTransferAndInspection() async throws {
        let plan = try localPlan()
        try createFolder(plan.source.dir + "/tree")
        for i in 0..<1025 {
            XCTAssertEqual(mkfifo(plan.source.dir + "/tree/" + String(format: "%04d", i), 0o600), 0)
        }
        try write(plan.source.dir + "/tree/data", "payload")
        let domain = "PairSyncSkips.\(UUID())"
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
        let result = try XCTUnwrap(ws.transferResult, ws.error ?? ws.status)
        XCTAssertTrue(result.verified)
        XCTAssertEqual(result.skippedCount, 1025)
        XCTAssertEqual(result.title, "Copy completed with skips")
        XCTAssertTrue(result.detail.hasPrefix("2 items copied"), result.detail)
        XCTAssertFalse(result.needsAttention)
        XCTAssertFalse(result.detail.contains("changed or disappeared"))
        XCTAssertEqual(result.skippedItems.count, 256)
        XCTAssertEqual(result.skippedItems.first?.path, "tree/0769")
        XCTAssertEqual(result.skippedItems.last?.path, "tree/1024")
        for inspect in [false, true] {
            if inspect {
                ws.log.clear()
                ws.inspectLastJob()
                try await waitFor { !ws.isWorking }
                XCTAssertNil(ws.error)
            }
            XCTAssertEqual(ws.status, result.title)
            XCTAssertFalse(ws.statusNeedsAttention)
            XCTAssertEqual(ws.log.entries.filter { $0.message.hasPrefix("Skipped ") }.count, 256)
            XCTAssertEqual(ws.log.omitted, 769)
            XCTAssertTrue(ws.log.entries.contains { $0.message.contains("1025 skipped") })
            let report = try XCTUnwrap(ws.log.skippedReport)
            if !inspect { XCTAssertTrue(report.job === result.skippedJob) }
            var rows = [SkippedItem]()
            for offset in stride(from: 0, to: result.skippedCount, by: 256) {
                let page = try await report.job.skippedPage(offset: offset, limit: 256)
                XCTAssertEqual(page.count, min(256, result.skippedCount - offset))
                rows += page
            }
            XCTAssertEqual(rows, (0..<1025).map { SkippedItem(path: String(format: "tree/%04d", $0), kind: .pipe) })
            if inspect {
                do {
                    _ = try await report.job.recoveryInfo()
                    XCTFail("Closing a completed inspection must retire recovery authority")
                } catch {}
            }
        }
        let record = try XCTUnwrap(ws.lastJob)
        for dispose in [false, true] {
            ws.inspectJob(record, manageCompleted: true)
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
            XCTAssertEqual(review.operation, .dispose)
            if dispose {
                ws.manage(review, operation: .dispose, confirmed: true)
                try await waitFor { !ws.isWorking }
                XCTAssertNil(ws.lastJob)
            } else {
                ws.dismissSheet(id: review.id)
                XCTAssertEqual(ws.lastJob, record)
            }
            XCTAssertNil(ws.sheet)
            XCTAssertNil(ws.error)
            let history = try XCTUnwrap(ws.log.skippedReport)
            do {
                var rows = [SkippedItem]()
                for offset in stride(from: 0, to: 1025, by: 256) {
                    rows += try await history.job.skippedPage(offset: offset, limit: 256)
                }
                XCTAssertEqual(rows, (0..<1025).map { SkippedItem(path: String(format: "tree/%04d", $0), kind: .pipe) })
            } catch {
                XCTFail("Skipped history unavailable after \(dispose ? "disposal" : "dismissal"): \(error)")
            }
            do {
                try await history.job.disposeCompleted(id: record.id, confirmed: true)
                XCTFail("History must never authorize receipt deletion")
            } catch {}
        }
        ws.log.clear()
        XCTAssertNil(ws.log.skippedReport)
    }

    func testPinnedCopyPushPullPreservesSelectionNamesLinksMetadataAndReceipts() async throws {
        let (ws, defaults, base) = try await fixture()
        defer { ws.stop() }
        let name = "# café ' [a]*\n☂"
        let source = ws.left.path + "/" + name
        try createFolder(source)
        try write(source + "/data", "payload")
        XCTAssertEqual(chmod(source + "/data", 0o640), 0)
        try FileManager.default.createSymbolicLink(atPath: source + "/dangling", withDestinationPath: "../absent")
        try write(ws.left.path + "/unselected")
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        for push in [true, false] {
            if !push {
                ws.left.open(base + "/back")
                try await waitFor { ws.canPreview }
                ws.chooseDirection(.rightToLeft)
            }
            let selected = try XCTUnwrap(ws.source.items.first { $0.name == name })
            ws.source.toggle(selected)
            ws.confirmNewCopies = true
            ws.copySelection()
            let prompt = try XCTUnwrap(ws.copyPrompt)
            XCTAssertEqual(prompt.items.map(\.name), [name])
            let target = ws.destination.path
            XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/" + name))
            ws.confirm(prompt, dontAskAgain: false)
            try await waitFor(seconds: 30) { !ws.isWorking && ws.destination.isReady }
            XCTAssertNil(ws.error)
            XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified)
            XCTAssertTrue(ws.source.selection.isEmpty)
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: target), [name])
            let folder = target + "/" + name
            XCTAssertEqual(try String(contentsOfFile: folder + "/data", encoding: .utf8), "payload")
            XCTAssertEqual(try FileManager.default.attributesOfItem(atPath: folder + "/data")[.posixPermissions] as? Int, 0o640)
            XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: folder + "/dangling"), "../absent")
            let saved = try XCTUnwrap(defaults.dictionary(forKey: "lastWhiskJob") as? [String: String])
            let storage = try XCTUnwrap(saved["recovery"])
            XCTAssertEqual(saved["host"], ws.destination.remote?.name)
            let master = try XCTUnwrap(ws.right.remote?.master)
            XCTAssertEqual(storage, whiskRoot(push ? master.home + "/.pairsync-recovery" : ws.recovery.root.path))
            XCTAssertEqual(try FileManager.default.attributesOfItem(atPath: storage)[.posixPermissions] as? Int, 0o700)
            let receipt = try await WhiskJob().inspect(prompt.plan.destination, recovery: storage, id: XCTUnwrap(saved["id"]),
                                                      helper: XCTUnwrap(ProcessInfo.processInfo.environment["PAIRSYNC_TEST_ENGINE"]))
            XCTAssertTrue(receipt.complete)
            XCTAssertEqual(receipt.publishedBytes, 7)
            XCTAssertEqual(receipt.uncertain, 0)
            ws.inspectLastJob()
            try await waitFor { !ws.isWorking }
            XCTAssertNil(ws.error)
            XCTAssertEqual(ws.status, "Whisk job completed")
            XCTAssertNil(ws.interruption)
            XCTAssertTrue(ws.log.isVisible)
        }
    }

    func testInterruptedPushAndPullRequireFreshConsentAndKeepPrivateSlots() async throws {
        let (ws, defaults, base) = try await fixture()
        defer { ws.stop() }
        let fm = FileManager.default
        for push in [true, false] {
            if !push {
                ws.left.open(base + "/back")
                ws.chooseDirection(.rightToLeft)
                try await waitFor { ws.canPreview }
            }
            let name = push ? "out" : "back"
            let input = ws.source.path + "/" + name
            try write(input, "private bytes")
            try fm.linkItem(atPath: input, toPath: input + "2")
            ws.source.refresh()
            try await waitFor { ws.canPreview }
            for item in ws.source.items where item.name.hasPrefix(name) { ws.source.toggle(item) }
            XCTAssertEqual(ws.source.selection.count, 2)
            ws.copySelection(skippingConfirmation: true)
            try await waitFor { !ws.isWorking && ws.destination.isReady }
            XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified)
            let saved = try XCTUnwrap(defaults.dictionary(forKey: "lastWhiskJob") as? [String: String])
            let record = try XCTUnwrap(WhiskRecord(saved: saved))
            let master = try XCTUnwrap(ws.right.remote?.master)
            let expected = push ? whiskRoot(master.home + "/.pairsync-recovery") : whiskRoot(ws.recovery.root.path)
            guard record.recovery == expected, record.destination == ws.destination.path else {
                throw UserError("Refusing to change a journal outside the disposable fixture.")
            }
            let visible = record.destination + "/" + name
            let pending = expected + "/.whisk-transaction"
            let archive = expected + "/.whisk-interrupted-" + record.id
            let complete = expected + "/.whisk-complete-" + record.id
            // Stop after both aliases have recorded versions, before receipt rename.
            try fm.moveItem(atPath: complete, toPath: pending)
            defer {
                if fm.fileExists(atPath: pending) { try? fm.moveItem(atPath: pending, toPath: archive) }
            }
            ws.inspectLastJob()
            try await waitFor { !ws.isWorking }
            let recorded = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
            XCTAssertTrue(recorded.canAcknowledge)
            XCTAssertEqual(recorded.receipt.published, 2)
            XCTAssertEqual(recorded.receipt.uncertain, 0)
            XCTAssertFalse(recorded.receipt.complete)
            ws.acknowledge(recorded, confirmed: false)
            XCTAssertEqual(ws.interruption?.id, recorded.id)
            ws.acknowledge(recorded, confirmed: true)
            try await waitFor { !ws.isWorking }
            XCTAssertNil(ws.error)
            XCTAssertNil(ws.interruption)
            XCTAssertFalse(ws.outstandingJobs.contains(record))
            XCTAssertEqual(try FileID.read(visible), try FileID.read(visible + "2"))

            // Recreate the earlier stop between renames with no installed
            // version. Both aliases share the unverified change time.
            try fm.moveItem(atPath: archive, toPath: pending)
            try Data().write(to: URL(fileURLWithPath: pending + "/installed"))
            try fm.moveItem(atPath: visible + "2", toPath: pending + "/1")
            let slot = try XCTUnwrap(FileID.read(pending + "/1"))
            XCTAssertEqual(slot, try FileID.read(visible))
            let entries = try fm.contentsOfDirectory(atPath: pending).sorted()
            if push {
                let (fresh, profile, _) = try await fixture()
                // Both share one SSH login, so leave it open for the first.
                defer { fresh.left.stop(); fresh.right.stop() }
                fresh.right.open(record.destination)
                try await waitFor { fresh.canPreview }
                XCTAssertTrue(fresh.outstandingJobs.isEmpty)
                XCTAssertNil(profile.dictionary(forKey: "lastWhiskJob"))
                fresh.inspectLastJob()
                XCTAssertNotNil(fresh.error)
                fresh.error = nil
                fresh.requestInspection()
                let wrong = String(repeating: record.id.hasPrefix("0") ? "1" : "0", count: 32)
                fresh.inspectJob(id: wrong, prompt: try XCTUnwrap(fresh.inspectionPrompt))
                try await waitFor { !fresh.isWorking }
                XCTAssertNotNil(fresh.error)
                XCTAssertTrue(fresh.outstandingJobs.isEmpty)
                XCTAssertNil(fresh.interruption)
                XCTAssertEqual(try FileID.read(pending + "/1"), slot)
                fresh.error = nil
                try write(fresh.left.path + "/blocked", "second client")
                fresh.left.refresh()
                try await waitFor { fresh.canPreview }
                fresh.left.selectAll()
                fresh.copySelection(skippingConfirmation: true)
                try await waitFor { !fresh.isWorking && fresh.right.isReady }
                let interlock = try XCTUnwrap(fresh.error)
                XCTAssertTrue(interlock.contains(record.id), interlock)
                XCTAssertNil(try FileID.read(record.destination + "/blocked"))
                XCTAssertEqual(try FileID.read(pending + "/1"), slot)
                let retry = try XCTUnwrap(fresh.transferResult?.id)
                XCTAssertNotEqual(retry, record.id)
                XCTAssertEqual(fresh.transferResult?.title, "Destination unchanged")
                XCTAssertNil(profile.dictionary(forKey: "lastWhiskJob"))
                XCTAssertTrue(fresh.outstandingJobs.isEmpty)
                fresh.error = nil
                fresh.requestInspection()
                let prompt = try XCTUnwrap(fresh.inspectionPrompt)
                XCTAssertEqual(prompt.target, fresh.destination.endpoint)
                fresh.inspectJob(id: record.id, prompt: prompt)
                try await waitFor { !fresh.isWorking }
                XCTAssertEqual(fresh.interruption?.record, record, fresh.error ?? fresh.status)
                XCTAssertEqual(fresh.interruption?.canAcknowledge, false)
                XCTAssertEqual(fresh.interruption?.operation, .archive)
                XCTAssertTrue(fresh.outstandingJobs.contains(record))
                XCTAssertEqual(fresh.outstandingJobs.map(\.id), [record.id])
                XCTAssertEqual(try FileID.read(pending + "/1"), slot)
                fresh.dismissSheet(id: try XCTUnwrap(fresh.interruption).id)
            }
            ws.inspectLastJob()
            try await waitFor { !ws.isWorking }
            let first = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
            XCTAssertFalse(first.canAcknowledge)
            XCTAssertEqual(first.operation, .archive)
            XCTAssertTrue(ws.locked)
            XCTAssertEqual(first.receipt.published, 0)
            XCTAssertEqual(first.receipt.staged, 0)
            XCTAssertEqual(first.receipt.uncertain, 2)
            let evidence = try await first.job.recoveryPage(offset: 0, limit: 2)
            XCTAssertEqual(evidence.map(\.state), ["Uncertain", "Uncertain"])
            XCTAssertEqual(evidence.map(\.path), [name, name + "2"])
            XCTAssertEqual(evidence.map(\.slot), [nil, "1"])
            XCTAssertEqual(evidence.map(\.live), [13, nil])
            XCTAssertEqual(evidence.map(\.retained), [nil, 13])
            XCTAssertFalse(first.receipt.complete)
            ws.manage(first, operation: .archive, confirmed: false)
            XCTAssertEqual(ws.interruption?.id, first.id)
            ws.dismissSheet(id: first.id)
            XCTAssertEqual(try FileID.read(pending + "/1"), slot)
            XCTAssertTrue(ws.outstandingJobs.contains(record))

            try write(visible + "2", "unrelated")
            ws.inspectJob(record)
            try await waitFor { !ws.isWorking }
            let ambiguous = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
            XCTAssertFalse(ambiguous.canAcknowledge)
            XCTAssertEqual(ambiguous.receipt.uncertain, 2)
            let changed = try await ambiguous.job.recoveryPage(offset: 1, limit: 1)
            XCTAssertEqual(changed.first?.live, 9)
            XCTAssertEqual(changed.first?.retained, 13)
            ws.acknowledge(ambiguous, confirmed: true)
            XCTAssertEqual(ws.interruption?.id, ambiguous.id)
            XCTAssertEqual(try String(contentsOfFile: visible + "2", encoding: .utf8), "unrelated")
            ws.dismissSheet(id: ambiguous.id)
            try fm.removeItem(atPath: visible + "2")

            ws.inspectLastJob()
            try await waitFor { !ws.isWorking }
            let current = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
            ws.manage(first, operation: .archive, confirmed: true)
            XCTAssertEqual(ws.interruption?.id, current.id)
            ws.acknowledge(current, confirmed: true)
            XCTAssertEqual(ws.interruption?.id, current.id)
            ws.manage(current, operation: .archive, confirmed: true)
            try await waitFor { !ws.isWorking }
            XCTAssertNil(ws.error)
            XCTAssertNil(ws.transferResult)
            XCTAssertNil(ws.interruption)
            XCTAssertFalse(ws.outstandingJobs.contains(record))
            XCTAssertFalse(fm.fileExists(atPath: pending))
            XCTAssertFalse(fm.fileExists(atPath: complete))
            XCTAssertFalse(fm.fileExists(atPath: visible + "2"))
            XCTAssertEqual(try fm.contentsOfDirectory(atPath: archive).sorted(), entries)
            XCTAssertEqual(try FileID.read(archive + "/1"), slot)
            XCTAssertEqual(try String(contentsOfFile: archive + "/1", encoding: .utf8), "private bytes")
            XCTAssertEqual(try FileID.read(visible), slot)
            ws.inspectLastJob()
            try await waitFor { !ws.isWorking }
            let archived = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
            XCTAssertFalse(archived.canAcknowledge)
            XCTAssertTrue(archived.info.archived)
            XCTAssertNil(archived.operation)
            XCTAssertFalse(archived.receipt.complete)
            ws.dismissSheet(id: archived.id)
        }
    }

    func testQuickSyncRequiresReviewBeforeOverwritingInEitherSSHDirection() async throws {
        let (ws, defaults, _) = try await fixture()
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
            XCTAssertTrue(review.summary.requiresQuiet)
            ws.apply(review)
            XCTAssertEqual(ws.review?.id, review.id)
            XCTAssertNil(defaults.dictionary(forKey: "lastWhiskJob"))
            XCTAssertEqual(try String(contentsOfFile: local, encoding: .utf8), "local")
            XCTAssertEqual(try String(contentsOfFile: remote, encoding: .utf8), "remote")
            ws.dismissSheet(id: review.id)
        }
    }

    func testRemoteMirrorRequiresFreshReviewAndExactApproval() async throws {
        let (ws, _, _) = try await fixture()
        defer { ws.stop() }
        let target = ws.right.path
        try write(ws.left.path + "/file", "new")
        try write(target + "/file", "old contents")
        try write(target + "/extra", "keep")
        for deleting in [false, true] {
            ws.preview()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review, ws.error ?? "")
            XCTAssertTrue(review.summary.requiresQuiet)
            XCTAssertEqual(review.summary.deletions, deleting ? 1 : 0)
            XCTAssertEqual(review.firstPage.first { $0.path == "extra" }?.action, deleting ? "Delete" : "Keep")
            ws.apply(review, consent: WhiskConsent(deletions: review.summary.deletions))
            XCTAssertEqual(ws.review?.id, review.id)
            if !deleting { ws.deleteExtras = true }
            ws.apply(review, consent: WhiskConsent(quiescent: true))
            XCTAssertFalse(ws.isWorking)
            XCTAssertEqual(try String(contentsOfFile: target + "/extra", encoding: .utf8), "keep")
            XCTAssertEqual(try String(contentsOfFile: target + "/file", encoding: .utf8), "old contents")
            if deleting { ws.apply(review, consent: WhiskConsent(quiescent: true, deletions: 1)) }
        }
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified)
        XCTAssertEqual(try String(contentsOfFile: target + "/file", encoding: .utf8), "new")
        XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/extra"))
    }

    func testRemotePreviewCanDeleteExtrasInPlace() async throws {
        let (ws, _, _) = try await fixture()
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
        ws.apply(review, consent: WhiskConsent(quiescent: true, deletions: 1))
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: target), ["file"])
    }

    func testRejectedHelperCannotFallBackOrClearSelection() async throws {
        let (ws, defaults, _) = try await fixture(helper: "/usr/bin/true")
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
        XCTAssertNil(defaults.dictionary(forKey: "lastWhiskJob"))
    }
}
