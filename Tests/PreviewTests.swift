import XCTest
@testable import PairSync

@MainActor
final class PreviewTests: XCTestCase {
    private func pair() throws -> (SyncEndpoint, SyncEndpoint) {
        try requireTools()
        let root = try temporaryDirectory()
        try createFolder(root + "/src")
        try createFolder(root + "/dst")
        return (.init(dir: root + "/src"), .init(dir: root + "/dst"))
    }

    func testDevicePreviewIsReadOnly() async throws {
        let (_, dst) = try pair()
        let plan = try SyncPlan(from: .init(dir: "/dev"), to: dst, mode: .update, scope: .selection(["null"]))
        let preview = try await plan.preview()
        XCTAssertEqual(preview.skippedItems, [.init(path: "null", kind: .character)])
        XCTAssertTrue(preview.changes.isEmpty)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: dst.dir), [])
    }

    func testSpecialFileChecksDoNotFollowLinksOrAcceptRegularFiles() async throws {
        let (src, _) = try pair()
        try write(src.dir + "/file", "unchanged")
        try FileManager.default.createSymbolicLink(atPath: src.dir + "/link", withDestinationPath: "/dev/null")
        for path in ["file", "link", "missing"] {
            do {
                _ = try await src.specialItems([path])
                XCTFail("A skipped file must still be a special entry.")
            } catch is UserError {}
        }
        // lstat only. Do not open a device or ask rsync to read one.
        var info = stat()
        if lstat("/dev/disk0", &info) == 0 && info.st_mode & S_IFMT == S_IFBLK {
            let devices = try await SyncEndpoint(dir: "/dev").specialItems(["disk0"])
            XCTAssertEqual(devices, [.init(path: "disk0", kind: .block)])
        }
        XCTAssertThrowsError(try FileChange(#"skipping non-regular file "../outside""#))
        let warning = try FileChange(##"skipping non-regular file "data/with\#012newline""##)
        XCTAssertTrue(warning.isSpecial)
        XCTAssertEqual(warning.name, "data/with\nnewline")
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
        XCTAssertEqual(preview.skippedItems, [.init(path: "endpoint", kind: .socket)])
        XCTAssertFalse(preview.hasDestructiveChanges)
        guard !preview.hasDestructiveChanges else { return }
        let store = RecoveryStore(root: URL(fileURLWithPath: try temporaryDirectory() + "/history"))
        _ = try await transfer(preview, store: store)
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
        XCTAssertFalse(preview.hasDestructiveChanges)
        XCTAssertEqual(preview.skippedItems, [.init(path: "project/occupied", kind: .pipe), .init(path: "project/pipe", kind: .pipe)])
        let keeping = try await preview.keepingExtras()
        XCTAssertEqual(keeping.skippedItems, preview.skippedItems)
        XCTAssertFalse(preview.changes.contains { $0.name == "project/pipe" })
        guard !preview.hasDestructiveChanges else { return }
        let store = RecoveryStore(root: URL(fileURLWithPath: try temporaryDirectory() + "/history"))
        _ = try await transfer(preview, store: store)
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
        XCTAssertEqual(preview.deletions, 2)
        XCTAssertEqual(preview.replacements, 2)
        XCTAssertEqual(preview.counts[.update], 1)
        XCTAssertEqual(preview.counts[.add], 1)
        XCTAssertEqual(preview.changes.first?.kind, .delete)
        XCTAssertTrue(preview.changes.contains { $0.path == "|line\nbreak" })
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/update", encoding: .utf8), "old")
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/conflict/child"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/extra"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/|line\nbreak"))
        try await apply(preview)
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
        try createFolder(dst.dir + "/replacement")
        try write(dst.dir + "/obsolete", "removed")
        try FileManager.default.createSymbolicLink(atPath: src.dir + "/link", withDestinationPath: "updated")
        for name in ["unchanged", "metadata"] {
            try write(src.dir + "/" + name, "existing")
            try FileManager.default.copyItem(atPath: src.dir + "/" + name, toPath: dst.dir + "/" + name)
        }
        try FileManager.default.setAttributes([.posixPermissions: 0o755], ofItemAtPath: src.dir + "/metadata")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        XCTAssertEqual(preview.transferBytes, 21)
        XCTAssertEqual(preview.transferFiles, 4)
        XCTAssertEqual(preview.transferSummary, "21B in 4 files")
        XCTAssertTrue(preview.changes.contains { $0.path == "metadata" && $0.kind == .metadata })
        XCTAssertTrue(preview.changes.contains { $0.path == "replacement" && $0.kind == .replace })
        let verified = try await preview.verifiedCommand()
        XCTAssertTrue(verified.arguments.contains("--info=progress2"))
        XCTAssertFalse(plan.command(dryRun: true).arguments.contains("--info=progress2"))
        try await apply(preview)
        let finished = try await plan.preview()
        XCTAssertEqual(finished.transferFiles, 0)
        XCTAssertEqual(finished.transferBytes, 0)
    }

    func testPreviewSearchMatchesEscapedNamesAndKeepsOrdering() async throws {
        let changes = try [
            FileChange("*deleting  old.txt"),
            FileChange("PS|>f+++++++++|1|time|folder/Line\\#012Break.txt"),
            FileChange("PS|>f+++++++++|1|time|folder/line.txt")
        ]
        let escaped = try await PreviewFilter(search: #"LINE\nb"#).matching(changes)
        XCTAssertEqual(escaped.map(\.path), ["folder/Line\nBreak.txt"])
        let all = try await PreviewFilter(search: ".TXT").matching(changes)
        XCTAssertEqual(all, changes)
        let adds = try await PreviewFilter(kind: .add, search: ".txt").matching(changes)
        XCTAssertEqual(adds, Array(changes.suffix(2)))
        let empty = try await PreviewFilter(kind: .delete, search: "line").matching(changes)
        XCTAssertTrue(empty.isEmpty)

        let task = Task {
            withUnsafeCurrentTask { $0?.cancel() }
            return try await PreviewFilter(search: "line").matching(changes)
        }
        do {
            _ = try await task.value
            XCTFail("An obsolete search should stop")
        } catch is CancellationError {}
    }

    func testChangedDestinationsRequireANewPreview() async throws {
        let (src, dst) = try pair()
        try write(src.dir + "/new")
        try write(dst.dir + "/stale")
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        try write(dst.dir + "/appeared-after-preview")
        do {
            _ = try await preview.verifiedCommand()
            XCTFail("A new deletion escaped review")
        } catch { XCTAssertTrue(error is UserError) }
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/appeared-after-preview"))

        let beforeSwap = try await plan.preview()
        try FileManager.default.moveItem(atPath: dst.dir, toPath: dst.dir + "-old")
        try FileManager.default.copyItem(atPath: dst.dir + "-old", toPath: dst.dir)
        let fresh = try await plan.preview()
        XCTAssertNotEqual(beforeSwap.folders, fresh.folders)
        do {
            _ = try await beforeSwap.verifiedCommand()
            XCTFail("A new destination with identical contents escaped review")
        } catch { XCTAssertTrue(error is UserError) }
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
                XCTAssertFalse(preview.changes.contains { $0.name == "album/same" })
                XCTAssertEqual(preview.deletions, mode == .mirror ? 1 : 0)
                let command = try await preview.verifiedCommand()

                // Even a final dry run cannot see changes made in this interval.
                try write(from + "/late", "not in preview")
                try write(to + "/new-arrival", "keep")
                try write(to + "/same", "edited since preview")
                let result = try await command.run()
                XCTAssertEqual(result.status, 0, result.err)
                XCTAssertFalse(FileManager.default.fileExists(atPath: to + "/late"))
                XCTAssertEqual(try String(contentsOfFile: to + "/new-arrival", encoding: .utf8), "keep")
                XCTAssertEqual(try String(contentsOfFile: to + "/same", encoding: .utf8), "edited since preview")
                XCTAssertEqual(try String(contentsOfFile: to + "/incoming", encoding: .utf8), "approved")
                XCTAssertEqual(FileManager.default.fileExists(atPath: to + "/obsolete"), mode == .update)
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
        XCTAssertFalse(preview.changes.contains { $0.name == "unrelated" })
        try write(dst.dir + "/unrelated", "saved while reviewing")
        let store = RecoveryStore(root: URL(fileURLWithPath: try temporaryDirectory() + "/history"))
        _ = try await transfer(preview, store: store)
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/unrelated", encoding: .utf8), "saved while reviewing")
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/incoming", encoding: .utf8), "approved")
        let (point, undo) = try await store.undoPreview(using: [])
        _ = try await transfer(undo, store: store, undoing: point)
        XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/incoming"))
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/unrelated", encoding: .utf8), "saved while reviewing")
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
        XCTAssertEqual(preview.changes.map(\.name), ["approved"])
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
        XCTAssertEqual(initial.changes, edited.changes, "rsync still says to delete the same name")
        XCTAssertNotEqual(initial.destinationVersions, edited.destinationVersions)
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
            let command = try await plan.preview().verifiedCommand()
            let path = swapSource ? src.dir : dst.dir
            try FileManager.default.moveItem(atPath: path, toPath: path + "-previous")
            try createFolder(path)
            try write(path + "/important")
            do {
                _ = try await command.run()
                XCTFail("Should reject a changed endpoint")
            } catch { XCTAssertTrue(error.localizedDescription.contains("changed")) }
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
            _ = try await plan.preview()
            XCTFail("Should stop before deleting anything")
        } catch { XCTAssertTrue(error.localizedDescription.contains("unreadable"), error.localizedDescription) }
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
        XCTAssertNotEqual(initial.sourceVersions, changed.sourceVersions)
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
            XCTAssertEqual(preview.counts[.add], 1)
        } else {
            do {
                _ = try await plan.preview()
                XCTFail("A case-only rename requires manual review on a case-insensitive destination")
            } catch { XCTAssertTrue(error.localizedDescription.contains("same destination"), error.localizedDescription) }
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
        XCTAssertEqual(preview.counts[.update], 1)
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
        XCTAssertEqual(preview.changes.first?.isLink, true)
        try await apply(preview)
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: dst.dir + "/link"), "folder")
    }

    func testIncomingDirectoryReplacesLinkWithoutChangingItsTarget() async throws {
        let (src, dst) = try pair()
        let outside = try temporaryDirectory()
        try write(outside + "/keep", "original")
        try createFolder(src.dir + "/folder")
        try write(src.dir + "/folder/keep", "replacement")
        try FileManager.default.createSymbolicLink(atPath: dst.dir + "/folder", withDestinationPath: outside)
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .folder)
        let preview = try await plan.preview()
        XCTAssertEqual(preview.deletions, 0)
        XCTAssertEqual(preview.replacements, 1)
        XCTAssertEqual(preview.counts[.add], 1)
        try await apply(preview)
        XCTAssertEqual(try String(contentsOfFile: outside + "/keep", encoding: .utf8), "original")
        XCTAssertEqual(try String(contentsOfFile: dst.dir + "/folder/keep", encoding: .utf8), "replacement")
    }

    func testMissingSelectedFileAndUnknownPreviewLinesFailClosed() async throws {
        let (src, dst) = try pair()
        let plan = try SyncPlan(from: src, to: dst, mode: .mirror, scope: .selection(["vanished"]))
        do {
            _ = try await plan.preview()
            XCTFail("Missing item should stop preview")
        } catch { XCTAssertTrue(error is UserError) }
        XCTAssertThrowsError(try FileChange("unexpected diagnostic"))
        XCTAssertThrowsError(try FileChange("*deleting ../sibling"))
        XCTAssertEqual(try FileChange("*deleting   leading").path, "  leading")
        XCTAssertEqual(try FileChange(##"*deleting line\#134#012break"##).path, "line\nbreak")
        XCTAssertEqual(try FileChange(##"*deleting line\#134#134#012break"##).path, ##"line\#012break"##)
        XCTAssertEqual(try FileChange(##"*deleting cafe\#314\#134#201"##).path, "café")
        XCTAssertThrowsError(try FileChange(##"*deleting ..\#134#057sibling"##))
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
        XCTAssertEqual(preview.changes.first?.path, "folder/.hidden")
        XCTAssertEqual(preview.counts[.add], names.count)
        XCTAssertLessThan(plan.command(dryRun: true).arguments.count, 20)
        let history = try temporaryDirectory()
        let store = RecoveryStore(root: URL(fileURLWithPath: history + "/recovery"))
        _ = try await transfer(preview, store: store)
        let items = try FileManager.default.contentsOfDirectory(atPath: dst.dir)
        XCTAssertEqual(Set(items), Set(names + ["folder", "unselected"]))
        XCTAssertFalse(FileManager.default.fileExists(atPath: dst.dir + "/folder/.hidden"))
        let (point, undo) = try await store.undoPreview(using: [])
        XCTAssertEqual(undo.deletions, 10_000)
        _ = try await transfer(undo, store: store, undoing: point)
        XCTAssertEqual(Set(try FileManager.default.contentsOfDirectory(atPath: dst.dir)), ["folder", "unselected"])
        XCTAssertTrue(FileManager.default.fileExists(atPath: dst.dir + "/folder/.hidden"))
    }
}
