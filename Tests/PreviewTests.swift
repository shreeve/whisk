import XCTest
@testable import PairSync

@MainActor
final class PreviewTests: XCTestCase {
    private func pair() throws -> (SyncEndpoint, SyncEndpoint) {
        let root = try temporaryDirectory()
        try createFolder(root + "/src")
        try createFolder(root + "/dst")
        return (.init(dir: root + "/src"), .init(dir: root + "/dst"))
    }

    func testDevicePreviewIsReadOnly() async throws {
        let (_, dst) = try pair()
        let plan = try SyncPlan(from: .init(dir: "/dev"), to: dst, mode: .update, scope: .selection(["null"]))
        let preview = try await plan.preview()
        XCTAssertEqual(preview.summary.skipped, 1)
        XCTAssertEqual(preview.rows, [WhiskRow(path: "null", action: "Protect", reason: "Special", bytes: 0)])
        XCTAssertTrue(preview.changes.isEmpty)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: dst.dir), [])
    }

    func testSpecialFileChecksDoNotFollowLinksOrAcceptRegularFiles() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/file", "unchanged")
        try FileManager.default.createSymbolicLink(atPath: src.dir + "/link", withDestinationPath: "/dev/null")
        let preview = try await SyncPlan(from: src, to: dst, mode: .update, scope: .folder).preview()
        XCTAssertEqual(preview.summary.skipped, 0)
        XCTAssertEqual(preview.rows.map(\.action), ["Add", "Add"])
        try await apply(preview)
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: dst.dir + "/link"), "/dev/null")
        var info = stat()
        if lstat("/dev/disk0", &info) == 0 && info.st_mode & S_IFMT == S_IFBLK {
            let devices = try await SyncPlan(from: .init(dir: "/dev"), to: dst, mode: .update,
                                             scope: .selection(["disk0"])).preview()
            XCTAssertEqual(devices.summary.skipped, 1)
            XCTAssertEqual(devices.rows.map(\.action), ["Protect"])
        }
    }

    func testSocketDoesNotReplaceExistingFolder() async throws {
        let (src, dst) = try pair()
        try createFolder(dst.dir + "/endpoint")
        try write(dst.dir + "/endpoint/keep", "keep")
        _ = try await Command("/usr/bin/ruby", ["--disable-gems", "-rsocket", "-e",
            "Dir.chdir(ARGV.first); UNIXServer.new('endpoint').close", src.dir]).run().output()
        try write(src.dir + "/payload", "regular")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        XCTAssertEqual(preview.summary.skipped, 1)
        XCTAssertEqual(preview.deletions, 0)
        XCTAssertFalse(preview.summary.requiresQuiet)
        let receipt = try await apply(preview)
        XCTAssertEqual(receipt.skipped, [.init(path: "endpoint", kind: .socket)])
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/endpoint/keep", encoding: .utf8), "keep")
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/payload", encoding: .utf8), "regular")
    }

    func testSkipPipesWithoutReplacingDestinationOrFollowingLinks() async throws {
        let (src, dst) = try pair()
        try createFolder(src.dir + "/project")
        try createFolder(dst.dir + "/project/occupied")
        try write(dst.dir + "/project/occupied/keep", "untouched")
        for name in ["pipe", "occupied"] {
            XCTAssertEqual(mkfifo(src.dir + "/project/" + name, 0o600), 0)
        }
        try write(src.dir + "/project/data", "payload")
        try FileManager.default.createSymbolicLink(atPath: src.dir + "/project/link", withDestinationPath: "pipe")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .selection(["project"]))
        let preview = try await plan.preview()
        XCTAssertEqual(preview.deletions, 0)
        XCTAssertEqual(preview.summary.skipped, 2)
        let keeping = try await SyncPlan(from: src, to: dst, mode: .update, scope: plan.scope).preview()
        XCTAssertEqual(keeping.rows.filter { $0.action == "Protect" }, preview.rows.filter { $0.action == "Protect" })
        XCTAssertFalse(preview.changes.contains { $0.path == "project/pipe" })
        let receipt = try await apply(preview)
        XCTAssertEqual(receipt.skipped, [.init(path: "project/occupied", kind: .pipe), .init(path: "project/pipe", kind: .pipe)])
        XCTAssertNil(try FileID.read(dst.dir + "/project/pipe"))
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/project/occupied/keep", encoding: .utf8), "untouched")
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: dst.dir + "/project/link"), "pipe")
        let remaining = try await plan.preview()
        XCTAssertTrue(remaining.changes.isEmpty)
    }

    func testPreviewClassifiesChangesAndLeavesBothTreesUntouched() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/update", "updated")
        try write(dst.dir + "/update", "old")
        try createFolder(dst.dir + "/conflict")
        try write(dst.dir + "/conflict/child")
        try write(src.dir + "/conflict")
        try write(src.dir + "/|line\nbreak")
        try write(dst.dir + "/extra")
        try FileManager.default.createSymbolicLink(atPath: dst.dir + "/link", withDestinationPath: "missing")
        try write(src.dir + "/link")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        XCTAssertEqual(preview.deletions, 1)
        XCTAssertEqual(preview.summary.conflicts, 1)
        XCTAssertEqual(preview.summary.counts["Replace"], 2)
        XCTAssertEqual(preview.summary.counts["Add"], 1)
        XCTAssertEqual(preview.rows.first { $0.path == "conflict" }?.reason, "TypeMismatch")
        XCTAssertTrue(preview.changes.contains { $0.path == "|line\nbreak" })
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/update", encoding: .utf8), "old")
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/conflict/child"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/extra"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/|line\nbreak"))
        await assertStale(preview)
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/conflict/child"))
        try FileManager.default.removeItem(atPath: dst.dir + "/conflict")
        try await apply(plan.preview())
        let final = try await plan.preview()
        XCTAssertTrue(final.changes.isEmpty, "\(final.changes)")
    }

    func testTransferSizeCountsOnlyIncomingFileContentsIncludingNestedChanges() async throws {
        let (src, dst) = try pair()
        try createFolder(src.dir + "/folder")
        try write(src.dir + "/folder/empty")
        try write(src.dir + "/folder/movie", "0123456789")
        try write(src.dir + "/updated", "new data")
        try write(dst.dir + "/updated", "old")
        try write(src.dir + "/replacement", "yes")
        try FileManager.default.createSymbolicLink(atPath: dst.dir + "/replacement", withDestinationPath: "absent")
        try write(dst.dir + "/obsolete", "removed")
        try FileManager.default.createSymbolicLink(atPath: src.dir + "/link", withDestinationPath: "updated")
        for name in ["unchanged", "metadata"] {
            try write(src.dir + "/" + name, "existing")
            try FileManager.default.copyItem(atPath: src.dir + "/" + name, toPath: dst.dir + "/" + name)
        }
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: src.dir + "/metadata")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        XCTAssertEqual(preview.summary.bytes, 21)
        XCTAssertEqual(preview.changes.filter { $0.bytes > 0 }.map(\.bytes).sorted(), [3, 8, 10])
        XCTAssertEqual(preview.rows.first { $0.path == "metadata" }?.action, "Metadata")
        XCTAssertEqual(preview.rows.first { $0.path == "replacement" }?.action, "Replace")
        let result = try await apply(preview)
        XCTAssertEqual(result.publishedBytes, 21)
        XCTAssertEqual(try FileVersion(dst.dir + "/folder/empty").size, 0)
        let finished = try await plan.preview()
        XCTAssertEqual(finished.summary.changes, 0)
        XCTAssertEqual(finished.summary.bytes, 0)
    }

    func testPreviewSearchMatchesEscapedNamesAndKeepsOrdering() async throws {
        let plan = try localPlan(mode: .mirror)
        try write(plan.destination.dir + "/old.txt")
        try createFolder(plan.source.dir + "/folder")
        try write(plan.source.dir + "/folder/Line\nBreak.txt")
        try write(plan.source.dir + "/folder/line.txt")
        let result = try await plan.preview()
        let review = WhiskReview(job: result.job, plan: plan, intent: .preview, verify: true,
                                 leftRevision: UUID(), rightRevision: UUID(), summary: result.summary, firstPage: result.rows)
        let escaped = try await review.filteredPage(action: "", search: #"LINE\nb"#, offset: 0)
        XCTAssertEqual(escaped.rows.map(\.path), ["folder/Line\nBreak.txt"])
        let all = try await review.filteredPage(action: "", search: ".TXT", offset: 0)
        XCTAssertEqual(all.rows, result.rows.filter { $0.path.hasSuffix(".txt") })
        let adds = try await review.filteredPage(action: "Add", search: ".txt", offset: 0)
        XCTAssertEqual(adds.rows.map(\.path), ["folder/Line\nBreak.txt", "folder/line.txt"])
        let empty = try await review.filteredPage(action: "Delete", search: "line", offset: 0)
        XCTAssertTrue(empty.rows.isEmpty)
        let task = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await review.filteredPage(action: "", search: "line", offset: 0)
        }
        do {
            _ = try await task.value
            XCTFail("An obsolete search should stop")
        } catch is CancellationError {}
    }

    func testMirrorRequiresNewReviewToDeleteLateArrivalsAndRejectsFolderSwaps() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/new")
        try write(dst.dir + "/stale")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        XCTAssertEqual(preview.rows.filter { $0.action == "Delete" }.map(\.path), ["stale"])
        try write(dst.dir + "/appeared-after-preview", "late")
        let receipt = try await apply(preview)
        XCTAssertEqual(receipt.published, 2)
        XCTAssertNil(try FileID.read(dst.dir + "/stale"))
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/appeared-after-preview", encoding: .utf8), "late")

        let beforeSwap = try await plan.preview()
        XCTAssertEqual(beforeSwap.rows.filter { $0.action == "Delete" }.map(\.path), ["appeared-after-preview"])
        try FileManager.default.moveItem(atPath: dst.dir, toPath: dst.dir + "-old")
        try FileManager.default.copyItem(atPath: dst.dir + "-old", toPath: dst.dir)
        XCTAssertNotEqual(try FileID.read(dst.dir), try FileID.read(dst.dir + "-old"))
        await assertStale(beforeSwap)
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/appeared-after-preview", encoding: .utf8), "late")
    }

    func testTransferCannotPickUpUnreviewedFilesEvenAfterTheLastCheck() async throws {
        for scope in [SyncScope.folder, .selection(["album"])] {
            for mode in SyncMode.allCases {
                let (src, dst) = try pair()
                let from = src.dir + "/album", to = dst.dir + "/album"
                try createFolder(from)
                try createFolder(to)
                try write(from + "/incoming", "approved")
                try write(to + "/obsolete")
                try write(from + "/same", "original")
                try FileManager.default.copyItem(atPath: from + "/same", toPath: to + "/same")
                let plan = try SyncPlan(from: src, to: dst, mode: mode, scope: scope)
                let preview = try await plan.preview()
                XCTAssertFalse(preview.changes.contains { $0.path == "album/same" })
                XCTAssertEqual(preview.deletions, mode == .mirror ? 1 : 0)
                _ = try await preview.approve()

                // Both trees change after the approval is sealed.
                try write(from + "/late", "not in preview")
                try write(to + "/new-arrival", "keep")
                try write(to + "/same", "edited since preview")
                await assertStale(preview, approved: true)
                XCTAssertFalse(FileManager.default.fileExists(atPath: to + "/late"))
                XCTAssertEqual(try String(contentsOfFile: to + "/new-arrival", encoding: .utf8), "keep")
                XCTAssertEqual(try String(contentsOfFile: to + "/same", encoding: .utf8), "edited since preview")
                XCTAssertFalse(FileManager.default.fileExists(atPath: to + "/incoming"))
                XCTAssertTrue(FileManager.default.fileExists(atPath: to + "/obsolete"))
            }
        }
    }

    func testConfirmUsesTheReviewEvenIfAnUnchangedFileWasEditedInPlace() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/incoming", "approved")
        try write(src.dir + "/unrelated", "original")
        try FileManager.default.copyItem(atPath: src.dir + "/unrelated", toPath: dst.dir + "/unrelated")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder, checksum: true)
        let preview = try await plan.preview()
        XCTAssertFalse(preview.changes.contains { $0.path == "unrelated" })
        try write(dst.dir + "/unrelated", "saved while reviewing")
        try await apply(preview)
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/unrelated", encoding: .utf8), "saved while reviewing")
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/incoming", encoding: .utf8), "approved")
    }

    func testSelectedAdditionCannotOverwriteANewOccupant() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/incoming", "approved")
        let plan = try SyncPlan(from: src, to: dst, mode: .update, scope: .selection(["incoming"]))
        let preview = try await plan.preview()
        try write(dst.dir + "/incoming", "keep")
        await assertStale(preview)
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/incoming", encoding: .utf8), "keep")
    }

    func testUnchangedSelectionIsOutsideTheApprovedTransfer() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/approved", "new")
        try write(src.dir + "/unchanged", "existing")
        try FileManager.default.copyItem(atPath: src.dir + "/unchanged", toPath: dst.dir + "/unchanged")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .selection(["approved", "unchanged"]))
        let preview = try await plan.preview()
        XCTAssertEqual(preview.changes.map(\.path), ["approved"])
        try FileManager.default.removeItem(atPath: src.dir + "/unchanged")
        try await apply(preview)
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/approved", encoding: .utf8), "new")
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/unchanged", encoding: .utf8), "existing")
    }

    func testEditingOrReplacingTheSameDestinationInvalidatesReview() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/incoming", "new contents")
        try write(dst.dir + "/incoming", "old")
        try write(dst.dir + "/obsolete", "old")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let initial = try await plan.preview()
        try write(dst.dir + "/obsolete", "new")
        let edited = try await plan.preview()
        XCTAssertEqual(initial.changes, edited.changes)
        XCTAssertEqual(edited.deletions, 1)
        await assertStale(initial)

        try FileManager.default.moveItem(atPath: dst.dir + "/incoming", toPath: src.dir + "-old")
        try write(dst.dir + "/incoming", "old")
        await assertStale(edited)
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/obsolete", encoding: .utf8), "new")
    }

    func testLocalFolderSwapAfterVerificationStopsBeforeLaunch() async throws {
        for swapSource in [true, false] {
            let (src, dst) = try pair()
            try write(src.dir + "/new", "incoming")
            try write(dst.dir + "/old", "keep")
            let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
            let review = try await plan.preview()
            _ = try await review.approve()
            let path = swapSource ? src.dir : dst.dir
            try FileManager.default.moveItem(atPath: path, toPath: path + "-previous")
            try createFolder(path)
            try write(path + "/important")
            await assertStale(review, approved: true)
            XCTAssertTrue(FileManager.default.fileExists(atPath: path + "/important"))
            XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/new"))
        }
    }

    func testCannotStartDestructiveRunWithUnreadableSource() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/unreadable", "data")
        try write(dst.dir + "/keep")
        let path = src.dir + "/unreadable"
        XCTAssertEqual(chmod(path, 0), 0)
        defer { _ = chmod(path, 0o600) }
        try XCTSkipIf(access(path, R_OK) == 0, "Requires an unprivileged account.")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        do {
            try await apply(plan.preview())
            XCTFail("Should stop before deleting anything")
        } catch { XCTAssertTrue(error.localizedDescription.contains("Permission denied"), error.localizedDescription) }
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/keep"))
    }

    func testSameLengthSourceEditWithRestoredTimestampInvalidatesReview() async throws {
        let (src, dst) = try pair()
        let path = src.dir + "/incoming"
        let date = Date(timeIntervalSince1970: 1_650_000_000)
        try write(path, "abc")
        try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: path)
        let plan = try SyncPlan(from: src, to: dst, mode: .update, scope: .selection(["incoming"]))
        let initial = try await plan.preview()
        try write(path, "xyz")
        try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: path)
        let changed = try await plan.preview()
        XCTAssertEqual(initial.changes, changed.changes)
        XCTAssertEqual(changed.summary.bytes, 3)
        await assertStale(initial)
        XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/incoming"))
    }

    func testCaseOnlyRenameCannotDeleteAnUnchangedFile() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/Case", "contents")
        try write(dst.dir + "/case", "contents")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        if pathconf(dst.dir, _PC_CASE_SENSITIVE) == 1 {
            let preview = try await plan.preview()
            XCTAssertEqual(preview.deletions, 1)
            XCTAssertEqual(preview.summary.counts["Add"], 1)
        } else {
            do {
                _ = try await plan.preview()
                XCTFail("A case-only rename requires manual review on a case-insensitive destination")
            } catch { XCTAssertTrue(error is UserError, error.localizedDescription) }
        }
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/case", encoding: .utf8), "contents")
    }

    func testChecksumFindsSameLengthSameTimestampEdits() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/doc", "new")
        try write(dst.dir + "/doc", "old")
        let time = Date(timeIntervalSince1970: 1_650_000_000)
        for dir in [src.dir, dst.dir] {
            try FileManager.default.setAttributes([.modificationDate: time], ofItemAtPath: dir + "/doc")
        }
        let normal = try SyncPlan(from: src, to: dst, mode: .update, scope: .selection(["doc"]))
        let quick = try await normal.preview()
        XCTAssertTrue(quick.changes.isEmpty)
        let checksummed = try SyncPlan(from: src, to: dst, mode: .update, scope: normal.scope, checksum: true)
        let preview = try await checksummed.preview()
        XCTAssertEqual(preview.summary.counts["Replace"], 1)
        try await apply(preview)
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/doc", encoding: .utf8), "new")
    }

    func testSelectedSymlinkIsCopiedAsLinkAndDoesNotTraverseTarget() async throws {
        let (src, dst) = try pair()
        try createFolder(src.dir + "/folder")
        try write(src.dir + "/folder/file")
        try FileManager.default.createSymbolicLink(atPath: src.dir + "/link", withDestinationPath: "folder")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .selection(["link"]))
        let preview = try await plan.preview()
        XCTAssertEqual(preview.changes.count, 1)
        XCTAssertEqual(preview.changes.first?.path, "link")
        try await apply(preview)
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: dst.dir + "/link"), "folder")
    }

    func testIncomingDirectoryConflictsWithLinkWithoutChangingItsTarget() async throws {
        let (src, dst) = try pair()
        let outside = try temporaryDirectory()
        try write(outside + "/keep", "original")
        try createFolder(src.dir + "/folder")
        try write(src.dir + "/folder/keep", "replacement")
        try FileManager.default.createSymbolicLink(atPath: dst.dir + "/folder", withDestinationPath: outside)
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        XCTAssertEqual(preview.deletions, 0)
        XCTAssertEqual(preview.summary.conflicts, 1)
        XCTAssertEqual(preview.rows.first?.reason, "TypeMismatch")
        await assertStale(preview)
        XCTAssertEqual(try String(contentsOfFile: outside + "/keep", encoding: .utf8), "original")
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: dst.dir + "/folder"), outside)
    }

    func testMissingSelectionAndEscapedLiteralNames() async throws {
        let (src, dst) = try pair()
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .selection(["vanished"]))
        do {
            _ = try await plan.preview()
            XCTFail("Missing item should stop preview")
        } catch { XCTAssertTrue(error is UserError) }
        let names = ["  leading", "line\nbreak", "line\\#012break", "..\\#057sibling"]
        for name in names { try write(src.dir + "/" + name, name) }
        let literal = try await SyncPlan(from: src, to: dst, mode: .update, scope: .selection(names)).preview()
        XCTAssertEqual(Set(literal.rows.map(\.path)), Set(names))
        try await apply(literal)
        for name in names {
            XCTAssertEqual(try String(contentsOfFile: dst.dir + "/" + name, encoding: .utf8), name)
        }
    }

    func testTenThousandSelectionsKeepTheOnlyDeletionAndPreserveSiblings() async throws {
        let (src, dst) = try pair()
        let names = (0..<10_000).map { "file-with-a-long-name-\($0)" }
        for name in names { try write(src.dir + "/" + name) }
        try createFolder(src.dir + "/folder")
        try createFolder(dst.dir + "/folder")
        try write(dst.dir + "/folder/.hidden")
        try write(dst.dir + "/unselected")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .selection(names + ["folder"]))
        let preview = try await plan.preview()
        XCTAssertEqual(preview.deletions, 1)
        XCTAssertEqual(preview.changes.first { $0.action == "Delete" }?.path, "folder/.hidden")
        XCTAssertEqual(preview.summary.counts["Add"], names.count)
        XCTAssertEqual(preview.rows.count, names.count + 2)
        let result = try await apply(preview)
        XCTAssertEqual(result.published, names.count + 2)
        let items = try FileManager.default.contentsOfDirectory(atPath: dst.dir)
        XCTAssertEqual(Set(items), Set(names + ["folder", "unselected"]))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/folder/.hidden"))
        let refreshed = try await plan.preview()
        XCTAssertEqual(refreshed.summary.changes, 0)
    }
}
