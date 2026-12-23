import XCTest
@testable import WhiskApp

// Typed projections keep test failures specific to the expected sheet.
extension Workspace {
    var filePreview: FilePreview? { if case .preview(let value) = sheet { value } else { nil } }
    var deletion: Deletion? { if case .deletion(let value) = sheet { value } else { nil } }
    var naming: Naming? { if case .naming(let value) = sheet { value } else { nil } }
    var folderPrompt: SyncPrompt? { if case .prompt(let p) = sheet, p.plan.scope == .folder { p } else { nil } }
    var copyPrompt: SyncPrompt? { if case .prompt(let p) = sheet, p.intent == .copy { p } else { nil } }
}

@MainActor
final class WorkspaceTests: XCTestCase {
    private func workspace(defaults supplied: UserDefaults? = nil) async throws -> Workspace {
        let root = try temporaryDirectory()
        try createFolder(root + "/left")
        try createFolder(root + "/right")
        try write(root + "/left/café", "new")
        try write(root + "/left/.hidden")
        try write(root + "/right/stale")
        let key = "WhiskTests.\(UUID())"
        let defaults = try XCTUnwrap(supplied ?? UserDefaults(suiteName: key))
        addTeardownBlock { UserDefaults.standard.removePersistentDomain(forName: key) }
        // Most of these tests cover the optional confirmation. It starts off.
        if defaults.object(forKey: "confirmNewCopies") == nil { defaults.set(true, forKey: "confirmNewCopies") }
        let ws = Workspace(leftPath: root + "/left", rightPath: root + "/right", defaults: defaults)
        try await waitFor { ws.canPreview }
        return ws
    }

    func testActionLabelsShowCountAndWhetherReviewFollows() {
        XCTAssertEqual(SyncIntent.copy.actionTitle(count: 3, quick: false), "Copy 3 items…")
        XCTAssertEqual(SyncIntent.copy.actionTitle(count: 1, quick: true), "Copy 1 item")
        XCTAssertEqual(SyncIntent.preview.actionTitle(count: 3, quick: false), "Sync 3 items…")
        XCTAssertEqual(SyncIntent.preview.actionTitle(count: 3, quick: true), "Sync 3 items")
        XCTAssertEqual(SyncIntent.preview.actionTitle(count: 0, quick: true), "Sync Folder Now…")
    }

    func testDropSelectsSourceItemsAndOpensDestinationFolder() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let left = ws.left.path, right = ws.right.path
        try createFolder(left + "/folder")
        try createFolder(right + "/inside")
        func url(_ path: String) -> URL { URL(fileURLWithPath: path) }
        // The items were created after the listing. The drop reads it again.
        XCTAssertTrue(ws.drop([url(left + "/folder"), url(left + "/café")], on: .left))
        try await waitFor { ws.canPreview }
        XCTAssertEqual(ws.left.path, left)
        XCTAssertEqual(Set(try ws.left.checkedItems().map(\.name)), ["folder", "café"])
        XCTAssertTrue(ws.drop([url(right + "/inside")], on: .right))
        try await waitFor { ws.canPreview }
        XCTAssertEqual(ws.right.path, right + "/inside")
        XCTAssertNil(ws.sheet)
        XCTAssertFalse(ws.isWorking)
        XCTAssertNil(try FileID.read(right + "/inside/café"))
    }

    func testIncompleteDropSelectsNothingAndCannotWidenToTheFolder() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        func url(_ name: String) -> URL { URL(fileURLWithPath: ws.left.path + "/" + name) }
        XCTAssertTrue(ws.drop([url("café"), url(".hidden")], on: .left))
        try await waitFor { ws.error != nil }
        XCTAssertTrue(ws.left.selection.isEmpty)
        XCTAssertThrowsError(try ws.left.scope())
        ws.error = nil
        ws.showHidden = true
        XCTAssertTrue(ws.drop([url("café"), url(".hidden")], on: .left))
        try await waitFor { ws.canPreview }
        XCTAssertEqual(Set(try ws.left.checkedItems().map(\.name)), ["café", ".hidden"])
    }

    func testUnsupportedDropsLeaveBothPanesAlone() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        ws.left.selectAll()
        let revisions = [ws.left.revision, ws.right.revision]
        let file = URL(fileURLWithPath: ws.left.path + "/café"), other = URL(fileURLWithPath: ws.right.path + "/stale")
        XCTAssertFalse(ws.drop([], on: .left))
        XCTAssertFalse(ws.drop([file], on: .right), "A file is not a destination folder")
        XCTAssertFalse(ws.drop([file, other], on: .left), "One selection cannot span two folders")
        XCTAssertFalse(ws.drop([URL(fileURLWithPath: ws.left.path + "/missing")], on: .left))
        XCTAssertFalse(ws.drop([URL(string: "https://example.com/file")!], on: .left))
        ws.copySelection()
        XCTAssertNotNil(ws.sheet)
        XCTAssertFalse(ws.drop([file], on: .left), "An open confirmation keeps its own scope")
        XCTAssertEqual([ws.left.revision, ws.right.revision], revisions)
    }

    func testDismissedPromptCannotAffectNextSheetOrApproveItsJob() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        ws.left.selectAll()
        ws.copySelection()
        let first = try XCTUnwrap(ws.copyPrompt)
        ws.dismissSheet(id: first.id)
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        ws.dismissSheet(id: first.id)
        ws.confirm(first, dontAskAgain: true)
        XCTAssertEqual(ws.sheet?.id, review.id)
        XCTAssertTrue(ws.confirmNewCopies)
        XCTAssertTrue(ws.locked)
        ws.dismissSheet(id: review.id)
        XCTAssertTrue(ws.canPreview)
        XCTAssertNil(try FileID.read(ws.right.path + "/café"))
        do {
            _ = try await review.job.page(offset: 0, limit: 1)
            XCTFail("A dismissed review kept its job")
        } catch is CancellationError {}
    }

    func testPendingConfirmationDoesNotAdoptDifferentVerificationOrRoute() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        ws.left.selectAll()
        ws.copySelection()
        let copy = try XCTUnwrap(ws.copyPrompt)
        ws.verifyContents.toggle()
        XCTAssertNil(ws.sheet)
        ws.confirm(copy, dontAskAgain: true)
        XCTAssertTrue(ws.confirmNewCopies)
        XCTAssertFalse(ws.isWorking)
        ws.left.deselectAll()
        ws.syncNow()
        let folder = try XCTUnwrap(ws.folderPrompt)
        ws.useThunderbolt.toggle()
        XCTAssertNil(ws.sheet)
        ws.confirm(folder)
        XCTAssertFalse(ws.isWorking)
        XCTAssertTrue(ws.log.entries.isEmpty)
        XCTAssertNil(try FileID.read(ws.right.path + "/café"))
    }

    func testCopyConfirmationIsImmediateAndOptOutRequiresApproval() async throws {
        let domain = "WhiskTestCopy.\(UUID())"
        let prefs = try XCTUnwrap(UserDefaults(suiteName: domain))
        defer { prefs.removePersistentDomain(forName: domain) }
        let ws = try await workspace(defaults: prefs)
        ws.left.selectAll()
        ws.copySelection()
        let first = try XCTUnwrap(ws.copyPrompt)
        XCTAssertEqual(first.items.map(\.name), ["café"])
        XCTAssertTrue(ws.locked)
        XCTAssertTrue(ws.log.entries.isEmpty)
        XCTAssertFalse(ws.isWorking)
        ws.dismissSheet(id: first.id)
        ws.confirm(first, dontAskAgain: true)
        XCTAssertTrue(ws.confirmNewCopies)
        XCTAssertFalse(ws.isWorking)
        ws.copySelection()
        let stale = try XCTUnwrap(ws.copyPrompt)
        ws.right.refresh()
        try await waitFor { ws.right.isReady }
        ws.confirm(stale, dontAskAgain: true)
        XCTAssertNotNil(ws.error)
        XCTAssertTrue(ws.confirmNewCopies)
        XCTAssertFalse(ws.isWorking)
        ws.error = nil
        ws.copySelection()
        ws.confirm(try XCTUnwrap(ws.copyPrompt), dontAskAgain: true)
        try await waitFor { ws.canPreview }
        XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
        let reopened = try await workspace(defaults: prefs)
        XCTAssertFalse(reopened.confirmNewCopies)
        reopened.left.selectAll()
        reopened.copySelection()
        XCTAssertNil(reopened.copyPrompt)
        try await waitFor { reopened.canPreview }
        XCTAssertNotNil(reopened.transferResult)
        reopened.confirmNewCopies = true
        XCTAssertTrue(prefs.bool(forKey: "confirmNewCopies"))
        reopened.syncNow()
        XCTAssertNotNil(reopened.folderPrompt)
    }

    func testOnlyExtrasNeedsAnExplicitChoiceAndChangingOptionsInvalidatesReview() async throws {
        let ws = try await workspace()
        let left = ws.left.path + "/album", right = ws.right.path + "/album"
        try createFolder(left)
        try createFolder(right)
        try write(right + "/.extra")
        let date = Date(timeIntervalSince1970: 1_650_000_000)
        for folder in [left, right] {
            try FileManager.default.setAttributes([.modificationDate: date], ofItemAtPath: folder)
        }
        ws.left.refresh()
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "album" }))
        XCTAssertTrue(ws.quickMode)
        XCTAssertFalse(ws.deleteExtras)
        for deleting in [false, true] {
            ws.preview()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review, ws.error ?? "")
            XCTAssertEqual(review.summary.deletions, deleting ? 1 : 0)
            // Removing a child changes its parent's mtime. Whisk restores that metadata.
            XCTAssertEqual(review.summary.changes, deleting ? 2 : 0)
            XCTAssertEqual(review.firstPage.first { $0.path == "album" }?.action, deleting ? "Metadata" : nil)
            XCTAssertEqual(review.firstPage.first { $0.path == "album/.extra" }?.action, deleting ? "Delete" : "Keep")
            ws.apply(review)
            XCTAssertEqual(ws.review?.id, review.id)
            XCTAssertFalse(ws.isWorking)
            if deleting { ws.quickMode = false } else { ws.deleteExtras = true }
            XCTAssertNil(ws.review)
            ws.apply(review, consent: WhiskConsent(deletions: 1))
            XCTAssertFalse(ws.isWorking)
            XCTAssertTrue(FileManager.default.fileExists(atPath: right + "/.extra"))
        }
    }

    func testPreviewCanDeleteOrKeepExtrasWithoutChangingTheSettingOrStartingATransfer() async throws {
        for (intent, nested) in [(SyncIntent.preview, false), (.syncNow, false), (.preview, true)] {
            let ws = try await workspace()
            defer { ws.stop() }
            let left = ws.left.path + "/album", right = ws.right.path + "/album"
            try createFolder(left)
            try createFolder(right)
            try write(left + "/new")
            try write(left + "/same", "new contents")
            try write(right + "/same", "old")
            if nested {
                try createFolder(right + "/extra")
                for name in ["a", "b", ".c"] { try write(right + "/extra/" + name) }
            } else {
                try write(right + "/extra")
            }
            ws.left.refresh()
            ws.right.refresh()
            try await waitFor { ws.canPreview }
            ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "album" }))
            if intent == .preview { ws.preview() } else { ws.syncNow() }
            try await waitFor { !ws.isWorking }
            let kept = try XCTUnwrap(ws.review, ws.error ?? "")
            XCTAssertEqual(kept.summary.deletions, 0)
            XCTAssertEqual(kept.extras, 1, "A kept folder is one extra until its contents are listed")

            ws.reviewExtras(kept, deleting: true)
            XCTAssertEqual(ws.review?.id, kept.id, "The sheet stays open while comparing")
            ws.apply(kept, consent: WhiskConsent())
            try await waitFor { !ws.isWorking }
            let mirrored = try XCTUnwrap(ws.review, ws.error ?? "")
            XCTAssertNotEqual(mirrored.id, kept.id)
            XCTAssertEqual(mirrored.presentation, kept.presentation)
            XCTAssertEqual(mirrored.summary.deletions, nested ? 4 : 1)
            XCTAssertEqual(mirrored.requestedDeletions, 1)
            XCTAssertFalse(ws.deleteExtras)
            ws.apply(kept, consent: WhiskConsent())
            ws.apply(mirrored, consent: WhiskConsent())
            XCTAssertEqual(ws.review?.id, mirrored.id)
            XCTAssertFalse(ws.isWorking)

            // Leave only additions. A quick sync would apply those without a review.
            try FileManager.default.removeItem(atPath: right + "/same")
            ws.reviewExtras(mirrored, deleting: false)
            try await waitFor { !ws.isWorking }
            let restored = try XCTUnwrap(ws.review, ws.error ?? "Returning to additions must not start a transfer")
            XCTAssertEqual(restored.summary.deletions, 0)
            XCTAssertNil(ws.transferResult)
            XCTAssertFalse(FileManager.default.fileExists(atPath: right + "/new"))

            ws.reviewExtras(restored, deleting: true)
            try await waitFor { !ws.isWorking }
            let last = try XCTUnwrap(ws.review, ws.error ?? "")
            ws.apply(last, consent: WhiskConsent(deletions: last.summary.deletions))
            try await waitFor { !ws.isWorking && ws.right.isReady }
            XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: right).sorted(), ["new", "same"])
            XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/stale"), "Deletion left the selection's scope")
            XCTAssertFalse(ws.deleteExtras)
        }
    }

    func testClosingAReviewStopsItsNewComparison() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        try createFolder(ws.left.path + "/album")
        try createFolder(ws.right.path + "/album")
        try write(ws.right.path + "/album/extra")
        ws.left.refresh()
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "album" }))
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        ws.reviewExtras(review, deleting: true)
        ws.dismissSheet(id: review.id)
        XCTAssertNil(ws.review)
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.review, "A closed preview must not reopen")
        XCTAssertNil(ws.error)
        XCTAssertTrue(ws.canPreview)
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/album/extra"))
    }

    func testDefaultSyncKeepsExtras() async throws {
        let ws = try await workspace()
        try createFolder(ws.left.path + "/album")
        try createFolder(ws.right.path + "/album")
        try write(ws.left.path + "/album/new")
        try write(ws.right.path + "/album/extra")
        ws.left.refresh()
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        XCTAssertEqual(ws.selectionSummary.existing, 1)
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.firstPage.filter { $0.action == "Keep" }.map(\.path), ["album/extra"])
        XCTAssertEqual(review.plan.mode, .update)
        XCTAssertEqual(review.summary.deletions, 0)
        ws.apply(review, consent: WhiskConsent())
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/album/extra"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/album/new"))
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path + "/album").sorted(), ["extra", "new"])
    }

    func testCopyLabelChecksBothPanesAndNeverOverwritesALateArrival() async throws {
        let ws = try await workspace()
        XCTAssertEqual(ws.selectionSummary.intent, .preview)
        ws.left.selectAll()
        XCTAssertEqual(ws.selectionSummary.intent, .copy)
        try write(ws.right.path + "/café", "late arrival")
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.review)
        XCTAssertEqual(ws.transferResult?.outcome.skipped, [.init(path: "café", kind: "already at the destination")])
        XCTAssertTrue(ws.statusNeedsAttention)
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/café", encoding: .utf8), "late arrival")
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        XCTAssertEqual(ws.selectionSummary.intent, .preview)
        ws.chooseDirection(.rightToLeft)
        ws.right.selectAll()
        XCTAssertEqual(ws.selectionSummary.intent, .preview)
    }

    func testNewFolderCopyStartsAtOnceAndCanBeCancelled() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        try createFolder(ws.left.path + "/Code")
        try write(ws.left.path + "/Code/file", "new")
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "Code" }))
        XCTAssertEqual(ws.selectionSummary.intent, .copy)
        for prompted in [true, false] {
            ws.copySelection(skippingConfirmation: !prompted)
            if prompted { ws.confirm(try XCTUnwrap(ws.copyPrompt)) }
            XCTAssertEqual(ws.activityTitle, "Copying…")
            XCTAssertTrue(ws.activity.canCancel)
            ws.cancel()
            XCTAssertEqual(ws.activity, .stopping)
            try await waitFor { !ws.isWorking }
            XCTAssertEqual(ws.status, "Copy stopped • Sync to finish")
            try await waitFor { ws.canPreview }
            XCTAssertNil(try FileID.read(ws.right.path + "/Code"))
            XCTAssertEqual(ws.selectionSummary.intent, .copy)
        }
    }

    func testCopySelectionCountsExactBytesAndClearsTransferState() async throws {
        let ws = try await workspace()
        ws.left.selectAll()
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.transferResult)
        XCTAssertNil(ws.review)
        XCTAssertNil(ws.transferProgress)
        XCTAssertEqual(ws.transferResult?.outcome.bytes, 3)
        XCTAssertEqual(ws.status, "Copy completed")
        XCTAssertEqual(ws.transferResult?.title, ws.status)
        XCTAssertTrue(try XCTUnwrap(ws.transferResult).detail.hasPrefix("1 item copied to "))
        XCTAssertEqual(ws.log.entries.last?.message, "✓ Copy completed • 1 item copied to right  ·  3B")
        XCTAssertTrue(ws.log.entries.contains { $0.message.hasPrefix("In Terminal: whisk '") && $0.message.contains("/left/café' ") })
    }

    func testCompletionListsSkippedItemsWithoutOpeningLog() async throws {
        let ws = try await workspace()
        try createFolder(ws.left.path + "/project")
        XCTAssertEqual(mkfifo(ws.left.path + "/project/pipe", 0o600), 0)
        try write(ws.left.path + "/project/readme", "ok")
        ws.left.refresh()
        try await waitFor { ws.canPreview && ws.left.items.contains { $0.name == "project" } }
        ws.left.selectAll()
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertEqual(ws.transferResult?.outcome.skipped, [.init(path: "project/pipe", kind: "named pipe")])
        XCTAssertTrue(ws.log.entries.contains { $0.message.contains("project/pipe") })
        XCTAssertFalse(ws.log.isVisible)
        XCTAssertNil(try FileID.read(ws.right.path + "/project/pipe"))
    }

    func testLogVisibilityRemembersBothChoices() async throws {
        let domain = "WhiskTestLog.\(UUID())"
        let preferences = try XCTUnwrap(UserDefaults(suiteName: domain))
        defer { preferences.removePersistentDomain(forName: domain) }
        let first = TransferLog(defaults: preferences)
        XCTAssertFalse(first.isVisible)
        first.isVisible = true
        let reopened = TransferLog(defaults: preferences)
        XCTAssertTrue(reopened.isVisible)
        reopened.isVisible = false
        XCTAssertFalse(TransferLog(defaults: preferences).isVisible)
    }

    func testSyncedBytesExcludeUnchangedFiles() async throws {
        let ws = try await workspace()
        try FileManager.default.copyItem(atPath: ws.left.path + "/café", toPath: ws.right.path + "/café")
        try write(ws.left.path + "/other", "payload")
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        XCTAssertEqual(review.summary.bytes, 7)
        ws.apply(review)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertEqual(ws.transferResult?.outcome.bytes, 7)
        XCTAssertNil(ws.transferProgress)
    }

    func testViewSizeDefaultsToLargeAndPersistsWithoutChangingTheTransfer() async throws {
        let domain = "WhiskTestSize.\(UUID())"
        let preferences = try XCTUnwrap(UserDefaults(suiteName: domain))
        defer { preferences.removePersistentDomain(forName: domain) }
        let ws = try await workspace(defaults: preferences)
        defer { ws.stop() }
        XCTAssertEqual(ws.browserSize, .large)
        ws.left.selectAll()
        let revision = ws.left.revision
        let scope = try ws.left.scope()
        ws.browserSize = .small
        XCTAssertEqual(ws.left.revision, revision)
        XCTAssertEqual(try ws.left.scope(), scope)
        XCTAssertTrue(ws.canPreview)
        let next = try await workspace(defaults: preferences)
        defer { next.stop() }
        XCTAssertEqual(next.browserSize, .small)
        next.browserSize = .medium
        let reset = try await workspace(defaults: preferences)
        defer { reset.stop() }
        XCTAssertEqual(reset.browserSize, .medium)
    }

    func testUpdaterWaitsForCopyReplacementAndAlertsBeforeRelaunching() async throws {
        let ws = try await workspace()
        let updates = ws.updates
        XCTAssertFalse(updates.postponeIfBusy { XCTFail("An idle updater handles its own installation") })
        var completions = [String]()
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review))
        XCTAssertTrue(updates.postponeIfBusy { completions.append(ws.status) })
        XCTAssertTrue(completions.isEmpty)
        try await waitFor { ws.canPreview && completions.count == 1 }
        XCTAssertEqual(completions, ["Sync completed"])

        try write(ws.left.path + "/café", "changed")
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let replacement = try XCTUnwrap(ws.review)
        XCTAssertEqual(replacement.summary.counts["Replace"], 1)
        ws.apply(replacement, consent: WhiskConsent())
        XCTAssertTrue(updates.postponeIfBusy { completions.append(ws.status) })
        try await waitFor { ws.canPreview && completions.count == 2 }
        XCTAssertEqual(completions, ["Sync completed", "Sync completed"])
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/café", encoding: .utf8), "changed")

        ws.showingSettings = true
        XCTAssertTrue(updates.postponeIfBusy { completions.append("ready") })
        ws.error = "A warning to review"
        ws.showingSettings = false
        await Task.yield()
        XCTAssertEqual(completions.count, 2)
        ws.error = nil
        try await waitFor { completions.count == 3 }
        XCTAssertEqual(completions.last, "ready")
    }

    func testNavigationClearsRowsAndGatesBothCommandPaths() async throws {
        let ws = try await workspace()
        ws.left.selectAll()
        let old = ws.left.path
        ws.left.open(ws.right.path)
        XCTAssertTrue(ws.left.isLoading)
        XCTAssertTrue(ws.left.items.isEmpty)
        ws.left.selectAll()
        XCTAssertTrue(ws.left.selection.isEmpty)
        XCTAssertThrowsError(try ws.left.scope())
        ws.preview()
        ws.preview(direction: .rightToLeft)
        XCTAssertFalse(ws.isWorking)
        XCTAssertNil(ws.review)
        ws.left.open(old + "/missing")
        try await waitFor { !ws.left.isLoading }
        XCTAssertNotNil(ws.left.loadError)
        XCTAssertTrue(ws.left.selection.isEmpty)
        XCTAssertFalse(ws.canPreview)
        ws.left.open(ws.right.path)
        ws.left.open(old)
        try await waitFor { ws.canPreview }
        XCTAssertEqual(ws.left.visibleItems.map(\.name), ["café"])
    }

    func testNavigationKeepsOneListingOnScreenUntilTheReplacementIsReady() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let pane = ws.left
        let previous = pane.visibleItems
        let first = try XCTUnwrap(previous.first)
        let hidden = pane.hiddenCount
        pane.selectAll()
        let oldEndpoint = pane.endpoint
        let oldSelection = pane.selection
        pane.open(ws.right.path)
        XCTAssertTrue(pane.isLoading)
        XCTAssertEqual(pane.visibleItems, previous)
        XCTAssertEqual(pane.hiddenCount, hidden)
        XCTAssertEqual(pane.displayedEndpoint, oldEndpoint)
        XCTAssertEqual(pane.displayedSelection, oldSelection)
        XCTAssertTrue(pane.items.isEmpty)
        XCTAssertTrue(pane.selection.isEmpty)
        pane.toggle(first)
        ws.previewFile(first, on: .left)
        ws.requestDeletion(first, on: .left)
        XCTAssertTrue(pane.selection.isEmpty)
        XCTAssertNil(ws.filePreview)
        XCTAssertNil(ws.deletion)
        XCTAssertFalse(ws.isWorking)
        XCTAssertThrowsError(try pane.scope())
        try await waitFor { ws.canPreview }
        XCTAssertEqual(pane.visibleItems.map(\.name), ["stale"])
        XCTAssertEqual(pane.hiddenCount, 0)
        XCTAssertEqual(pane.displayedEndpoint, ws.right.endpoint)
        XCTAssertEqual(pane.displayedSelection, [])
    }

    func testFailedNavigationRetainsTheLastCompleteViewButNeverItsPermissions() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let pane = ws.left
        pane.selectAll()
        let original = pane.endpoint
        let visible = pane.visibleItems
        let checked = pane.selection
        pane.open(ws.right.path)
        pane.open(ws.right.path + "/missing")
        try await waitFor { !pane.isLoading }
        XCTAssertNotNil(pane.loadError)
        XCTAssertFalse(ws.canPreview)
        XCTAssertTrue(pane.selection.isEmpty)
        XCTAssertEqual(pane.visibleItems, visible)
        XCTAssertEqual(pane.displayedEndpoint, original)
        XCTAssertEqual(pane.displayedSelection, checked)
        XCTAssertThrowsError(try pane.scope())
        pane.open(original.dir)
        try await waitFor { ws.canPreview }
        XCTAssertFalse(pane.hasPreviousListing)
        XCTAssertEqual(pane.visibleItems, visible)
        XCTAssertTrue(pane.displayedSelection.isEmpty)
    }

    func testRefreshKeepsRowsVisibleButInactiveUntilTheReplacementArrives() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let pane = ws.left
        let rows = pane.visibleItems
        let first = try XCTUnwrap(rows.first)
        try write(pane.path + "/added")
        pane.refresh()
        XCTAssertTrue(pane.isLoading)
        XCTAssertEqual(pane.visibleItems, rows)
        pane.toggle(first)
        ws.previewFile(first, on: .left)
        XCTAssertTrue(pane.selection.isEmpty)
        XCTAssertNil(ws.filePreview)
        XCTAssertFalse(ws.canPreview)
        try await waitFor { ws.canPreview }
        XCTAssertEqual(pane.visibleItems.map(\.name), ["added", "café"])
        try FileManager.default.removeItem(atPath: pane.path)
        pane.refresh()
        try await waitFor { !pane.isLoading }
        XCTAssertNotNil(pane.loadError)
        XCTAssertTrue(pane.visibleItems.isEmpty)
        XCTAssertTrue(pane.items.isEmpty)
    }

    func testCancelledNavigationRestoresOnlySurvivingChecksAndRetiresDelayedIndicator() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let pane = ws.left
        let original = pane.endpoint
        pane.selectAll()
        let checked = pane.selection
        pane.open(ws.right.path)
        XCTAssertFalse(pane.showsLoadingIndicator)
        pane.returnToListing()
        XCTAssertFalse(ws.canPreview)
        try await waitFor { ws.canPreview }
        XCTAssertEqual(pane.endpoint, original)
        XCTAssertEqual(pane.selection, checked)
        pane.open(ws.right.path)
        try FileManager.default.removeItem(atPath: try XCTUnwrap(checked.first))
        pane.returnToListing()
        try await waitFor { ws.canPreview }
        XCTAssertEqual(pane.endpoint, original)
        XCTAssertTrue(pane.selection.isEmpty)
        XCTAssertTrue(pane.selectionNeedsReview)
        XCTAssertTrue(pane.hasListing)
        XCTAssertTrue(pane.visibleItems.isEmpty)
        try await Task.sleep(for: .milliseconds(180))
        XCTAssertFalse(pane.showsLoadingIndicator)
    }

    func testSortingPreservesSelectionAndUsesVisibleOrderForRanges() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let pane = ws.left
        try createFolder(pane.path + "/folder")
        try write(pane.path + "/longer", "six123")
        try write(pane.path + "/a", "1")
        pane.refresh()
        try await waitFor { pane.isReady }
        pane.toggle(try XCTUnwrap(pane.visibleItems.last))
        let checked = pane.selection
        pane.sort(by: .size)
        XCTAssertEqual(pane.visibleItems.map(\.name), ["folder", "longer", "café", "a"])
        XCTAssertEqual(pane.selection, checked)
        pane.sort(by: .size)
        XCTAssertEqual(pane.visibleItems.map(\.name), ["folder", "a", "café", "longer"])
        pane.selectRange(to: 2, from: 1, adding: false)
        XCTAssertEqual(try pane.scope(), .selection(["a", "café"]))
    }

    func testWideListingKeepsFinderOrderOnTiesAndSelectionAcrossSorts() async throws {
        let root = try temporaryDirectory()
        let count = ProcessInfo.processInfo.environment["WHISK_WIDE_PROFILE"] == "1" ? 32_768 : 128
        let stamp = Date(timeIntervalSince1970: 1_700_000_000)
        for name in ["folder2", "folder10"] {
            try createFolder(root + "/" + name)
            try FileManager.default.setAttributes([.modificationDate: stamp], ofItemAtPath: root + "/" + name)
        }
        for i in 0..<count {
            let path = root + "/file\(i)"
            try Data(repeating: 1, count: i % 3).write(to: URL(fileURLWithPath: path))
            try FileManager.default.setAttributes([.modificationDate: stamp], ofItemAtPath: path)
        }
        try write(root + "/.hidden")
        let start = ContinuousClock.now
        let pane = FileBrowserViewModel(path: root)
        defer { pane.stop() }
        try await waitFor { pane.isReady }
        let listing = ContinuousClock.now - start
        let folders = ["folder2", "folder10"]
        let files = (0..<count).map { "file\($0)" }
        XCTAssertEqual(pane.visibleItems.map(\.name), folders + files)
        let chosen = pane.visibleItems[8]
        pane.toggle(chosen, at: 8)
        let first = ContinuousClock.now
        XCTAssertEqual(pane.existingCount(for: [root + "/FILE6", root + "/.hidden"]), 2)
        let index = ContinuousClock.now - first
        for _ in 0..<(count > 128 ? 5 : 1) {
            let size = ContinuousClock.now
            pane.sort(by: .size)
            let bySize = ContinuousClock.now - size
            let ordered = [2, 1, 0].flatMap { n in stride(from: n, to: count, by: 3).map { files[$0] } }
            XCTAssertEqual(pane.visibleItems.map(\.name), folders + ordered)
            let modified = ContinuousClock.now
            pane.sort(by: .modified)
            let byModified = ContinuousClock.now - modified
            XCTAssertEqual(pane.visibleItems.map(\.name), folders + files)
            pane.sort(by: .name)
            let name = ContinuousClock.now
            pane.sort(by: .name)
            let reverse = ContinuousClock.now - name
            XCTAssertEqual(pane.visibleItems.map(\.name), Array(folders.reversed()) + files.reversed())
            XCTAssertEqual(pane.selection, [chosen.id])
            if count > 128 {
                print("WIDE rows=\(count) listing=\(listing) index=\(index) size=\(bySize) modified=\(byModified) reverse=\(reverse)")
            }
        }
        if count > 128 {
            let plan = try SyncPlan(from: pane.endpoint, to: SyncEndpoint(dir: temporaryDirectory()),
                                    mode: .update, scope: .folder)
            let review = try await plan.compared().review
            for term in ["FILE", "file32767", "absent"] {
                let began = ContinuousClock.now
                let page = try await review.filteredPage(action: "", search: term, offset: 0)
                print("WIDE search=\(term) elapsed=\(ContinuousClock.now - began)")
                XCTAssertEqual(page.rows.count, term == "FILE" ? 256 : term == "absent" ? 0 : 1)
            }
        }
    }

    func testQuickLookKeepsSelectionAndOnlyOpensVisibleRegularFiles() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let file = try XCTUnwrap(ws.left.visibleItems.first)
        ws.left.selectAll()
        let revision = ws.left.revision
        ws.previewFile(file, on: .right)
        XCTAssertNil(ws.filePreview)
        ws.previewFile(file, on: .left)
        let request = try XCTUnwrap(ws.filePreview)
        XCTAssertTrue(ws.locked)
        ws.preview()
        XCTAssertFalse(ws.isWorking)
        XCTAssertFalse(request.needsConsent)
        let local = try await request.load()
        XCTAssertEqual(local.url.path, file.path)
        local.discardTemporaryCopy()
        ws.dismissSheet(id: request.id)
        XCTAssertTrue(ws.canPreview)
        XCTAssertEqual(ws.left.revision, revision)
        XCTAssertEqual(ws.left.selection, [file.path])
        XCTAssertEqual(try String(contentsOf: local.url, encoding: .utf8), "new")

        try FileManager.default.removeItem(atPath: file.path)
        try FileManager.default.createSymbolicLink(atPath: file.path, withDestinationPath: ws.right.path + "/stale")
        do {
            _ = try await request.load()
            XCTFail("A replaced file must not redirect the preview through a symlink")
        } catch { XCTAssertTrue(error is UserError) }
    }

    func testLargeSSHPreviewRequiresConsentBeforeConnecting() async throws {
        let endpoint = SyncEndpoint(host: try XCTUnwrap(RemoteHost("invalid.test")), dir: "/data")
        let item = FileItem(path: "/data/movie.mov", name: "movie.mov", isDirectory: false, isHidden: false,
                            size: 15_000_000_000, modified: nil)
        let request = FilePreview(item: item, side: .right, endpoint: endpoint)
        XCTAssertTrue(request.needsConsent)
        XCTAssertFalse(FilePreview(item: item, side: .right, endpoint: SyncEndpoint(dir: "/data")).needsConsent)
        do {
            _ = try await request.load()
            XCTFail("A large download started without approval")
        } catch { XCTAssertTrue(error.localizedDescription.contains("Confirm the download")) }
    }

    func testHiddenItemsCannotStaySelectedWhileInvisible() async throws {
        let ws = try await workspace()
        XCTAssertEqual(ws.left.hiddenCount, 1)
        ws.showHidden = true
        ws.left.selectAll()
        XCTAssertEqual(ws.left.selection.count, 2)
        ws.showHidden = false
        XCTAssertEqual(try ws.left.scope(), .selection(["café"]))
        ws.left.refresh()
        try await waitFor { ws.left.isReady }
        XCTAssertEqual(try ws.left.scope(), .selection(["café"]))
    }

    func testKeyboardSelectionRejectsStaleRowPositions() async throws {
        let ws = try await workspace()
        let first = try XCTUnwrap(ws.left.visibleItems.first)
        ws.left.toggle(first, at: -1)
        ws.left.toggle(first, at: 1)
        ws.showHidden = true
        XCTAssertNotEqual(ws.left.visibleItems[0], first)
        ws.left.toggle(first, at: 0)
        XCTAssertTrue(ws.left.selection.isEmpty)
        ws.left.toggle(first, at: 1)
        XCTAssertEqual(try ws.left.scope(), .selection(["café"]))
        ws.left.toggle(first, at: 1)
        XCTAssertTrue(ws.left.selection.isEmpty)
    }

    func testChecksOnlyInTheReceivingFolderAskFirstAndCanMove() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        try write(ws.right.path + "/café", "old")
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        ws.right.toggle(try XCTUnwrap(ws.right.items.first { $0.name == "café" }))
        XCTAssertEqual(ws.sourceSummary, "all of left")
        ws.preview()
        XCTAssertFalse(ws.isWorking)
        let prompt = try XCTUnwrap(ws.folderPrompt)
        XCTAssertEqual(prompt.misplaced?.names, ["café"])
        ws.moveChecks(prompt)
        XCTAssertEqual(ws.sourceSummary, "café")
        XCTAssertTrue(ws.right.selection.isEmpty)
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.review?.plan.scope, .selection(["café"]))
        XCTAssertEqual(ws.review?.summary.rows, 1)
    }

    func testTrashLiftsOnlyTheMacOSDeleteRuleAndNeverInTheHomeFolder() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let dir = ws.right.path
        func rule(_ arguments: String...) throws {
            let process = try Process.run(URL(fileURLWithPath: "/bin/chmod"), arguments: arguments)
            process.waitUntilExit()
            XCTAssertEqual(process.terminationStatus, 0)
        }
        func deletion(_ name: String) async throws -> Deletion {
            ws.right.refresh()
            try await waitFor { ws.right.isReady && ws.right.items.contains { $0.name == name } }
            return try await Deletion(item: try XCTUnwrap(ws.right.items.first { $0.name == name }), on: .right,
                                      endpoint: ws.right.endpoint, revision: UUID())
        }
        for name in ["Documents", "Other"] {
            try FileManager.default.createDirectory(atPath: dir + "/" + name, withIntermediateDirectories: false)
            try write(dir + "/\(name)/file", "kept")
        }
        try rule("+a", "everyone deny delete", dir + "/Documents")
        try rule("+a", "everyone deny delete,writeattr", dir + "/Other")
        defer { try? rule("-N", dir + "/Other") }

        let request = try await deletion("Documents")
        do {
            try await request.perform(home: dir)
            XCTFail("A home folder moved to the Trash")
        } catch { XCTAssertTrue(error.localizedDescription.contains("macOS protects"), error.localizedDescription) }
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir + "/Documents/file"))

        let trashed = try await request.perform()
        XCTAssertFalse(FileManager.default.fileExists(atPath: dir + "/Documents"))
        // Remove only the item that this test put in the Trash.
        try FileManager.default.removeItem(at: try XCTUnwrap(trashed))

        let other = try await deletion("Other")
        do {
            try await other.perform()
            XCTFail("Another rule was lifted")
        } catch {}
        XCTAssertTrue(FileManager.default.fileExists(atPath: dir + "/Other/file"))
    }

    func testLostSelectionNeverExpandsToEntireFolder() async throws {
        let ws = try await workspace()
        ws.showHidden = true
        ws.left.toggle(try XCTUnwrap(ws.left.items.first(where: \.isHidden)))
        ws.showHidden = false
        XCTAssertTrue(ws.left.selectionNeedsReview)
        XCTAssertThrowsError(try ws.left.scope())
        ws.preview()
        XCTAssertFalse(ws.isWorking)
        XCTAssertNil(ws.review)
        let prompt = try XCTUnwrap(ws.folderPrompt)
        XCTAssertEqual(prompt.plan.scope, .folder)
        ws.dismissSheet(id: prompt.id)
        ws.confirm(prompt)
        XCTAssertFalse(ws.isWorking)
        XCTAssertTrue(ws.left.selectionNeedsReview)
        ws.left.selectAll()
        XCTAssertEqual(try ws.left.scope(), .selection(["café"]))
        try FileManager.default.removeItem(atPath: ws.left.path + "/café")
        ws.left.refresh()
        try await waitFor { ws.left.isReady }
        ws.left.selectAll()
        XCTAssertThrowsError(try ws.left.scope())
        ws.left.deselectAll()
        XCTAssertEqual(try ws.left.scope(), .folder)
    }

    func testRangeSelectionShrinksReversesAndKeepsDisjointGroups() async throws {
        let ws = try await workspace()
        let pane = ws.left
        for i in 1...6 { try write(pane.path + "/file\(i)") }
        pane.refresh()
        try await waitFor { pane.isReady }
        let rows = pane.visibleItems
        pane.toggle(rows[3])
        pane.selectRange(to: 6, from: 3, adding: false)
        XCTAssertEqual(pane.selection, Set(rows[3...6].map(\.id)))
        pane.selectRange(to: 4, from: 6, adding: false)
        XCTAssertEqual(pane.selection, Set(rows[3...4].map(\.id)))
        pane.selectRange(to: 1, from: 4, adding: false)
        XCTAssertEqual(pane.selection, Set(rows[1...3].map(\.id)))
        pane.toggle(rows[6])
        pane.selectRange(to: 4, from: 6, adding: true)
        XCTAssertEqual(pane.selection, Set(rows[1...6].map(\.id)))
        pane.selectRange(to: 5, from: 4, adding: true)
        XCTAssertEqual(pane.selection, Set([1, 2, 3, 5, 6].map { rows[$0].id }))
        pane.deselectAll()
        pane.selectRange(to: 2, from: 0, adding: false)
        XCTAssertEqual(pane.selection, Set(rows[0...2].map(\.id)))
        ws.showHidden = true
        pane.selectRange(to: 3, from: 3, adding: false)
        XCTAssertEqual(pane.selection, [pane.visibleItems[3].id])
        let revision = pane.revision
        pane.selectRange(to: 999, from: 3, adding: false)
        XCTAssertEqual(pane.revision, revision)
    }

    func testQuickSyncOfAWholeFolderAsksEveryTimeAndIsBoundToBothPanes() async throws {
        let ws = try await workspace()
        for direction in SyncDirection.allCases {
            ws.chooseDirection(direction)
            ws.syncNow()
            let prompt = try XCTUnwrap(ws.folderPrompt)
            XCTAssertEqual(prompt.plan.scope, .folder)
            XCTAssertEqual(prompt.plan.direction, direction)
            XCTAssertTrue(ws.locked)
            XCTAssertFalse(ws.isWorking)
            XCTAssertTrue(ws.log.entries.isEmpty)
            ws.dismissSheet(id: prompt.id)
            ws.confirm(prompt)
            XCTAssertTrue(ws.canPreview)
            XCTAssertNil(ws.review)
        }
        ws.chooseDirection(.leftToRight)
        ws.syncNow()
        let stale = try XCTUnwrap(ws.folderPrompt)
        ws.right.refresh()
        try await waitFor { ws.right.isReady }
        ws.confirm(stale)
        XCTAssertNotNil(ws.error)
        XCTAssertNil(ws.review)
        XCTAssertFalse(ws.isWorking)
        ws.error = nil
        ws.left.selectAll()
        ws.preview()
        XCTAssertNil(ws.folderPrompt)
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.review?.plan.scope, .selection(["café"]))
        ws.dismissSheet(id: try XCTUnwrap(ws.review).id)
        XCTAssertEqual(ws.left.selection.count, 1)
    }

    func testDirectionalShortcutsAlwaysOpenReview() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        XCTAssertFalse(ws.locked)
        XCTAssertTrue(ws.log.entries.isEmpty)
        ws.right.selectAll()
        ws.preview(direction: .rightToLeft)
        ws.chooseDirection(.leftToRight)
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.direction, .rightToLeft)
        XCTAssertEqual(ws.review?.intent, .preview)
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.left.path + "/stale"))
    }

    func testQuickSyncShowsReplacementsBeforeAnythingChanges() async throws {
        for checksum in [false, true] {
            for direction in SyncDirection.allCases {
                let ws = try await workspace()
                defer { ws.stop() }
                ws.chooseDirection(direction)
                XCTAssertFalse(ws.verifyContents)
                ws.verifyContents = direction == .leftToRight
                ws.checksum = checksum
                ws.source.selectAll()
                let item = try XCTUnwrap(ws.source.visibleItems.first)
                let output = ws.destination.path + "/" + item.name
                try write(output, "old destination content")
                ws.destination.refresh()
                try await waitFor { ws.canPreview }
                ws.syncNow()
                XCTAssertTrue(ws.locked)
                XCTAssertFalse(ws.canPreview)
                try await waitFor { !ws.isWorking && ws.destination.isReady }
                XCTAssertNil(ws.error)
                let review = try XCTUnwrap(ws.review)
                XCTAssertEqual(review.plan.checksum, checksum)
                XCTAssertEqual(review.verify, ws.verifyContents)
                XCTAssertTrue(review.summary.changesExisting)
                XCTAssertEqual(try String(contentsOfFile: output, encoding: .utf8), "old destination content")
                ws.apply(review)
                try await waitFor { !ws.isWorking && ws.destination.isReady }
                XCTAssertNil(ws.error)
                XCTAssertEqual(ws.status, "Sync completed")
                let result = try XCTUnwrap(ws.transferResult)
                XCTAssertTrue(result.detail.hasSuffix("1 added") || result.detail.hasSuffix("1 replaced"), result.detail)
                XCTAssertEqual(result.destination, ws.destination.endpoint)
                XCTAssertTrue(item.size == 0 || result.detail.contains(item.size.formattedFileSize), result.detail)
                XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: output)),
                               try Data(contentsOf: URL(fileURLWithPath: item.path)))
                XCTAssertTrue(ws.source.selection.isEmpty)
                ws.source.selectAll()
                XCTAssertNil(ws.transferResult, "A new selection should reveal the mode and direction controls")
                ws.source.refresh()
                XCTAssertNil(ws.transferResult, "A stale outcome must not flash during refresh")
            }
        }
    }

    func testSyncKeepsANewArrivalAndListsIt() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        let path = ws.right.path + "/café"
        try write(path, "late arrival")
        ws.apply(review)
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.error)
        XCTAssertEqual(ws.transferResult?.outcome.skipped, [.init(path: "café", kind: "changed at the destination")])
        XCTAssertEqual(ws.status, "Sync completed with skips")
        XCTAssertTrue(ws.statusNeedsAttention)
        XCTAssertFalse(ws.left.selection.isEmpty, "Keep the selection so another sync is one click away")
        XCTAssertEqual(try String(contentsOfFile: path, encoding: .utf8), "late arrival")
    }

    /// A changed source is copied as it is now. A file changed at the
    /// destination after the review stays, and is listed.
    func testSyncMovesPastLateEdits() async throws {
        for sourceChanged in [true, false] {
            let ws = try await workspace()
            defer { ws.stop() }
            let name = "café"
            let target = ws.right.path + "/" + name
            try write(target, "old content")
            ws.right.refresh()
            try await waitFor { ws.canPreview }
            ws.left.selectAll()
            ws.preview()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review)
            try write(sourceChanged ? ws.left.path + "/" + name : target, "late edit")
            ws.apply(review, consent: WhiskConsent())
            try await waitFor { !ws.isWorking }
            XCTAssertNil(ws.error)
            XCTAssertEqual(ws.transferResult?.outcome.skipped,
                           sourceChanged ? [] : [.init(path: name, kind: "changed at the destination")])
            XCTAssertEqual(ws.statusNeedsAttention, !sourceChanged)
            XCTAssertEqual(try text(target), "late edit")
        }
    }

    func testReviewPausesForEveryDeletionUntilApproved() async throws {
        let ws = try await workspace()
        ws.deleteExtras = true
        defer { ws.stop() }
        try createFolder(ws.left.path + "/selected")
        try createFolder(ws.right.path + "/selected")
        let extra = ws.right.path + "/selected/extra"
        try write(extra)
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let first = try XCTUnwrap(ws.review)
        XCTAssertEqual(first.intent, .preview)
        XCTAssertEqual(first.summary.deletions, 1)
        XCTAssertTrue(FileManager.default.fileExists(atPath: extra))
        ws.dismissSheet(id: first.id)
        ws.apply(first)
        XCTAssertTrue(ws.canPreview)
        XCTAssertTrue(FileManager.default.fileExists(atPath: extra))
        ws.preview()
        try await waitFor { !ws.isWorking }
        let second = try XCTUnwrap(ws.review)
        XCTAssertNotEqual(first.id, second.id)
        XCTAssertEqual(second.summary.deletions, 1)
        XCTAssertEqual(second.firstPage.filter { $0.action == "Delete" }.map(\.path), ["selected/extra"])
        for consent in [WhiskConsent(), WhiskConsent(deletions: 2)] {
            ws.apply(second, consent: consent)
            XCTAssertFalse(ws.isWorking)
            XCTAssertTrue(FileManager.default.fileExists(atPath: extra))
        }
        ws.apply(second, consent: WhiskConsent(deletions: 1))
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
        XCTAssertFalse(FileManager.default.fileExists(atPath: extra))
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/stale"))
    }

    func testSkipConflictsRequiresNewReviewEvenForQuickSync() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        try createFolder(ws.left.path + "/stale")
        try write(ws.left.path + "/stale/child")
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.syncNow()
        try await waitFor { !ws.isWorking }
        let blocked = try XCTUnwrap(ws.review)
        XCTAssertEqual(blocked.summary.conflicts, 1)
        ws.skipConflicts(blocked)
        try await waitFor { !ws.isWorking }
        let reduced = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertNotEqual(reduced.id, blocked.id)
        XCTAssertEqual(reduced.summary.conflicts, 0)
        XCTAssertEqual(reduced.summary.skippedConflicts, 1)
        XCTAssertEqual(reduced.firstPage.first { $0.path == "stale" }?.action, "Protect")
        let consent = WhiskConsent(skippedConflicts: 1)
        ws.dismissSheet(id: blocked.id)
        ws.apply(blocked, consent: consent)
        ws.apply(reduced)
        ws.apply(reduced, consent: WhiskConsent(skippedConflicts: 2))
        XCTAssertEqual(ws.review?.id, reduced.id)
        XCTAssertFalse(ws.isWorking)
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.right.path + "/café"))
        ws.apply(reduced, consent: consent)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let outcome = try XCTUnwrap(ws.transferResult?.outcome, ws.error ?? "")
        XCTAssertEqual(outcome.skipped, [SkippedItem(path: "stale", kind: "conflict")])
        XCTAssertEqual(outcome.skippedConflicts, 1)
        XCTAssertTrue(ws.statusNeedsAttention)
        XCTAssertFalse(ws.left.selection.isEmpty)
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/café", encoding: .utf8), "new")
        XCTAssertTrue(ws.log.entries.contains { $0.message.contains("Skipped conflict") && $0.message.contains("stale") })
    }

    func testSkipConflictsStillRequiresDeletionAndEmptyScopeConsent() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        try FileManager.default.removeItem(atPath: ws.left.path + "/.hidden")
        try createFolder(ws.right.path + "/café")
        try write(ws.right.path + "/café/keep", "preserved")
        ws.left.refresh()
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        ws.deleteExtras = true
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.skipConflicts(try XCTUnwrap(ws.review))
        try await waitFor { !ws.isWorking }
        let reduced = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertTrue(reduced.summary.requiresEmptyConfirmation)
        XCTAssertEqual(reduced.summary.deletions, 1)
        XCTAssertEqual(reduced.firstPage.filter { $0.action == "Delete" }.map(\.path), ["stale"])
        let consent = WhiskConsent(deletions: 1, confirmEmpty: true, skippedConflicts: 1)
        XCTAssertTrue(reduced.permits(consent))
        for invalid in [WhiskConsent(confirmEmpty: true, skippedConflicts: 1),
                        WhiskConsent(deletions: 1, skippedConflicts: 1),
                        WhiskConsent(deletions: 1, confirmEmpty: true)] {
            ws.apply(reduced, consent: invalid)
            XCTAssertFalse(ws.isWorking)
            XCTAssertEqual(ws.review?.id, reduced.id)
        }
        ws.apply(reduced, consent: consent)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.right.path + "/stale"))
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/café/keep", encoding: .utf8), "preserved")
    }

    func testQuickSyncBlocksReplacingNonemptyFolder() async throws {
        let ws = try await workspace()
        let target = ws.right.path + "/café"
        try createFolder(target)
        try write(target + "/inside")
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.syncNow()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        XCTAssertEqual(review.summary.deletions, 0)
        XCTAssertEqual(review.summary.conflicts, 1)
        XCTAssertEqual(review.firstPage.first?.reason, "TypeMismatch")
        XCTAssertTrue(FileManager.default.fileExists(atPath: target + "/inside"))
        ws.apply(review, consent: WhiskConsent())
        XCTAssertFalse(ws.isWorking)
        XCTAssertEqual(ws.review?.id, review.id)
        XCTAssertNil(ws.transferResult)
        XCTAssertEqual(try String(contentsOfFile: ws.left.path + "/café", encoding: .utf8), "new")
        XCTAssertTrue(FileManager.default.fileExists(atPath: target + "/inside"))
    }

    func testQuickSyncNeverApprovesTypeReplacementsEvenWithoutDeletions() async throws {
        for checksum in [false, true] {
            let ws = try await workspace()
            defer { ws.stop() }
            try createFolder(ws.left.path + "/stale")
            try write(ws.left.path + "/stale/child")
            ws.left.refresh()
            try await waitFor { ws.canPreview }
            ws.left.selectAll()
            ws.checksum = checksum
            let before = try Data(contentsOf: URL(fileURLWithPath: ws.right.path + "/stale"))
            ws.syncNow()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review)
            XCTAssertEqual(review.summary.conflicts, 1)
            XCTAssertEqual(review.firstPage.first { $0.path == "stale" }?.reason, "TypeMismatch")
            XCTAssertEqual(review.intent, .syncNow)
            XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: ws.right.path + "/stale")), before)
            XCTAssertFalse(FileManager.default.fileExists(atPath: ws.right.path + "/café"))
        }
    }

    func testElapsedClockCarriesComparisonAcrossApproval() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        let prior = review.comparisonTime / .seconds(1)
        XCTAssertGreaterThan(prior, 0)
        let before = Date()
        ws.apply(review)
        let after = Date()
        XCTAssertLessThan(ws.started, before)
        XCTAssertEqual(after.timeIntervalSince(ws.started), prior, accuracy: after.timeIntervalSince(before) + 0.0001)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let result = try XCTUnwrap(ws.transferResult)
        XCTAssertGreaterThanOrEqual(result.elapsed, prior)
    }

    func testQuickSyncWholeFolderRequiresSeparateConsentForDestruction() async throws {
        for checksum in [false, true] {
            let ws = try await workspace()
            defer { ws.stop() }
            ws.checksum = checksum
            ws.syncNow()
            let first = try XCTUnwrap(ws.folderPrompt)
            XCTAssertEqual(first.intent, .syncNow)
            XCTAssertTrue(ws.log.entries.isEmpty)
            ws.dismissSheet(id: first.id)
            ws.confirm(first)
            XCTAssertTrue(ws.canPreview)
            ws.syncNow()
            ws.confirm(try XCTUnwrap(ws.folderPrompt))
            try await waitFor { !ws.isWorking && ws.right.isReady }
            XCTAssertNil(ws.error)
            XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/stale"))
            XCTAssertNil(ws.review)
            XCTAssertNotNil(ws.transferResult, ws.error ?? ws.status)
            XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/.hidden"))
        }
    }

    func testQuickSyncWithNoChangesAndCancellationAreNonDestructive() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        ws.left.selectAll()
        ws.syncNow()
        ws.cancel()
        try await waitFor { !ws.isWorking }
        XCTAssertTrue(ws.canPreview)
        let file = try XCTUnwrap(ws.left.visibleItems.first)
        try FileManager.default.copyItem(atPath: file.path, toPath: ws.right.path + "/" + file.name)
        ws.syncNow()
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.status, "Everything matches")
        XCTAssertEqual(ws.left.selection, [], "A sync with nothing to do is finished too")
        XCTAssertEqual(ws.transferResult?.title, "Everything matches")
        XCTAssertNil(ws.review)
    }

    func testVerifiedRightToLeftSyncClearsOnlySourceAndHonorsSavedPreference() async throws {
        let key = "WhiskTestSelection.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: key))
        defer { defaults.removePersistentDomain(forName: key) }
        for keep in [false, true] {
            let ws = try await workspace(defaults: defaults)
            XCTAssertEqual(ws.keepSelection, keep)
            ws.left.selectAll()
            ws.right.selectAll()
            let left = ws.left.selection, right = ws.right.selection
            ws.preview(direction: .rightToLeft)
            try await waitFor { !ws.isWorking }
            ws.apply(try XCTUnwrap(ws.review))
            try await waitFor { !ws.isWorking && ws.left.isReady }
            XCTAssertEqual(ws.status, "Sync completed")
            XCTAssertNil(ws.transfer)
            XCTAssertEqual(try XCTUnwrap(ws.transferResult).detail, "1 added", "Empty files copy no data")
            XCTAssertEqual(ws.left.selection, left)
            XCTAssertEqual(ws.right.selection, keep ? right : [])
            ws.preview()
            if keep {
                try await waitFor { !ws.isWorking }
                XCTAssertNil(ws.review, "Nothing to decide needs no window")
                XCTAssertEqual(ws.transferResult?.title, "Everything matches")
            } else {
                // The checks just went away by themselves, so ask before using the whole folder.
                ws.dismissSheet(id: try XCTUnwrap(ws.folderPrompt).id)
            }
            ws.keepSelection = true
        }
    }

    func testComparisonAndVerificationPreferencesPersistIndependently() async throws {
        let key = "WhiskTestOptions.\(UUID())"
        defer { UserDefaults.standard.removePersistentDomain(forName: key) }
        let defaults = try XCTUnwrap(UserDefaults(suiteName: key))
        let first = try await workspace(defaults: defaults)
        first.quickMode = false
        first.verifyContents = true
        first.deleteExtras = true
        first.stop()
        let ws = try await workspace(defaults: defaults)
        XCTAssertFalse(ws.quickMode)
        XCTAssertTrue(ws.verifyContents)
        XCTAssertFalse(ws.deleteExtras)
        ws.quickMode = true
        XCTAssertTrue(ws.verifyContents)
    }

    func testSelectedItemsSurviveCancellationAndPartialSync() async throws {
        let ws = try await workspace()
        let blocked = ws.left.path + "/unreadable"
        try write(blocked, "incomplete")
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: blocked)
        ws.left.refresh()
        try await waitFor { ws.left.isReady }
        ws.left.selectAll()
        let original = ws.left.selection
        XCTAssertEqual(original.count, 2)
        for cancel in [true, false] {
            ws.preview()
            try await waitFor { !ws.isWorking }
            ws.apply(try XCTUnwrap(ws.review))
            if cancel { ws.cancel() }
            try await waitFor { !ws.isWorking && ws.right.isReady }
            XCTAssertTrue(ws.status.contains(cancel ? "Sync stopped • Sync again to finish" : "completed with skips"), ws.status)
            XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path).sorted(),
                           cancel ? ["stale"] : ["café", "stale"])
            XCTAssertEqual(ws.left.selection, original)
            XCTAssertTrue(ws.statusNeedsAttention)
            if cancel {
                XCTAssertNil(ws.transferResult)
            } else {
                XCTAssertEqual(ws.transferResult?.outcome.skipped, [.init(path: "unreadable", kind: "permission denied")])
            }
        }
    }

    func testFailedOrPendingSSHNeverTargetsLocalFolder() async throws {
        let ws = try await workspace()
        let original = ws.right.endpoint
        ws.right.beginConnection()
        ws.preview()
        XCTAssertFalse(ws.canPreview)
        ws.right.hostInput = "-invalid"
        ws.right.connect()
        XCTAssertEqual(ws.right.connectError?.reason, .address)
        ws.right.hostInput = "valid"
        XCTAssertNil(ws.right.connectError)
        ws.preview(direction: .rightToLeft)
        XCTAssertFalse(ws.isWorking)
        XCTAssertFalse(ws.canPreview)
        ws.right.cancelConnect()
        XCTAssertEqual(ws.right.endpoint, original)
        XCTAssertTrue(ws.canPreview)
    }

    /// An extra can be the only copy of what cannot be read.
    func testExtrasStayWhileSomethingElseCannotBeCopied() async throws {
        let ws = try await workspace()
        ws.deleteExtras = true
        let locked = ws.left.path + "/locked"
        try write(locked, "unreadable")
        XCTAssertEqual(chmod(locked, 0), 0)
        defer { _ = chmod(locked, 0o600) }
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        XCTAssertEqual(review.summary.deletions, 1)
        ws.apply(review, consent: WhiskConsent(deletions: 1))
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.error)
        let reason = "extra, kept because something else could not be copied"
        let extra = try XCTUnwrap(ws.transferResult?.outcome.skipped.first { $0.kind == reason }?.path)
        XCTAssertEqual(ws.transferResult?.outcome.skippedCount, 2)
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/" + extra))
        XCTAssertTrue(ws.statusNeedsAttention)

        // A folder that cannot be read is known in advance, so nothing is offered for deletion.
        XCTAssertEqual(chmod(locked, 0o600), 0)
        let folder = ws.left.path + "/folder"
        try createFolder(folder)
        XCTAssertEqual(chmod(folder, 0), 0)
        defer { _ = chmod(folder, 0o700) }
        try await waitFor { ws.canPreview }
        ws.preview()
        try await waitFor { !ws.isWorking }
        let known = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(known.summary.deletions, 0)
        XCTAssertEqual(known.summary.kept, 1)
        ws.apply(known, consent: WhiskConsent())
        try await waitFor { !ws.isWorking }
        XCTAssertTrue(ws.transferResult?.detail.contains("1 extra kept") == true, ws.transferResult?.detail ?? "")
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/" + extra))

        // Once everything can be copied, the extra goes.
        XCTAssertEqual(chmod(folder, 0o700), 0)
        try await waitFor { ws.canPreview }
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review, ws.error ?? ""), consent: WhiskConsent(deletions: 1))
        try await waitFor { !ws.isWorking }
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.right.path + "/" + extra))
        XCTAssertFalse(ws.statusNeedsAttention)
    }

    func testSkippedFileKeepsWarning() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let locked = ws.left.path + "/locked"
        try write(ws.right.path + "/café", "original bytes")
        try write(locked, "unreadable")
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: locked)
        ws.left.refresh()
        try await waitFor { ws.left.isReady }
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        let before = ws.right.revision
        ws.apply(review, consent: WhiskConsent())
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(ws.right.items.contains { $0.name == "café" })
        XCTAssertFalse(ws.right.items.contains { $0.name == "locked" })
        XCTAssertNotEqual(ws.right.revision, before)
        XCTAssertTrue(ws.log.entries.last?.isError == true)
        XCTAssertTrue(ws.statusNeedsAttention)
        XCTAssertEqual(ws.transferResult?.outcome.skipped, [.init(path: "locked", kind: "permission denied")])
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/café", encoding: .utf8), "new")
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/.hidden"))
    }

    /// A folder that cannot be read is named, even if nothing else is different.
    func testAnUnreadableFolderIsNeverAFullMatch() async throws {
        let ws = try await workspace()
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review))
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let locked = ws.left.path + "/locked"
        for path in [locked, ws.right.path + "/locked"] {
            try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: false)
            try FileManager.default.setAttributes([.modificationDate: Date(timeIntervalSince1970: 1_700_000_000)], ofItemAtPath: path)
        }
        XCTAssertEqual(chmod(locked, 0), 0)
        XCTAssertEqual(chmod(ws.right.path + "/locked", 0), 0)
        defer { _ = chmod(locked, 0o700); _ = chmod(ws.right.path + "/locked", 0o700) }
        ws.left.refresh()
        ws.right.refresh()
        try await waitFor { ws.left.isReady && ws.right.isReady }
        let skipped = [SkippedItem(path: "locked", kind: "permission denied")]
        for preview in [true, false] {
            ws.left.selectAll()
            if preview { ws.preview() } else { ws.syncNow() }
            try await waitFor { !ws.isWorking }
            if let review = ws.review {
                XCTAssertTrue(review.summary.needsAttention)
                XCTAssertEqual(review.skipped, skipped)
                ws.dismissSheet(id: review.id)
            } else {
                let result = try XCTUnwrap(ws.transferResult, ws.error ?? "")
                XCTAssertEqual(result.outcome.skipped, skipped)
                XCTAssertTrue(result.title.contains("else"), result.title)
                XCTAssertTrue(ws.statusNeedsAttention)
            }
        }
    }

    func testStoppingRightAwayChangesNothing() async throws {
        let ws = try await workspace()
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review))
        XCTAssertEqual(ws.activity, .planning)
        ws.cancel()
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.error)
        XCTAssertEqual(ws.status, "Sync stopped • Sync again to finish")
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), ["stale"])
    }

    func testPreviewDoesNotExecuteOrAllowDirectionChanges() async throws {
        let ws = try await workspace()
        ws.deleteExtras = true
        ws.chooseDirection(.leftToRight)
        ws.chooseDirection(.leftToRight)
        XCTAssertEqual(ws.direction, .leftToRight)
        ws.left.selectAll()
        ws.preview(direction: .rightToLeft)
        // Checks in the receiving folder ask first.
        ws.confirm(try XCTUnwrap(ws.folderPrompt))
        XCTAssertTrue(ws.isWorking)
        ws.preview(direction: .leftToRight)
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.plan.direction, .rightToLeft)
        XCTAssertEqual(review.plan.source, ws.right.endpoint)
        XCTAssertEqual(review.plan.destination, ws.left.endpoint)
        XCTAssertEqual(review.plan.mode, .mirror)
        XCTAssertEqual(review.plan.scope, .folder)
        XCTAssertEqual(review.summary.deletions, 2)
        ws.chooseDirection(.leftToRight)
        XCTAssertEqual(ws.direction, .rightToLeft)
        ws.dismissSheet(id: review.id)
        ws.apply(review)
        XCTAssertFalse(ws.isWorking)
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.left.path + "/café"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.left.path + "/stale"))
    }

    func testSelectedMirrorRequiresConfirmationAndKeepsOtherFiles() async throws {
        let ws = try await workspace()
        ws.deleteExtras = true
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.plan.scope, .selection(["café"]))
        XCTAssertEqual(review.summary.deletions, 0)
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.right.path + "/café"))
        ws.apply(review)
        ws.apply(review)
        try await waitFor { !ws.isWorking && !ws.right.isLoading }
        XCTAssertNil(ws.error)
        XCTAssertEqual(Set(ws.right.items.map(\.name)), ["café", "stale"])
        XCTAssertEqual(review.firstPage.map(\.path), ["café"])
        XCTAssertEqual(ws.log.entries.filter { $0.message.hasPrefix("✓") }.map(\.message),
                       ["✓ Sync completed • 3B copied to right  ·  1 added"])
        XCTAssertFalse(try XCTUnwrap(ws.transferResult).detail.contains("0 uncertain"))
        XCTAssertFalse(ws.log.isVisible, "A transfer must leave a collapsed log closed")
        XCTAssertTrue(ws.left.selection.isEmpty)
        XCTAssertTrue(ws.left.selectionNeedsReview)
        XCTAssertThrowsError(try ws.left.scope(), "Clearing the checks must not select the entire folder")
    }

    func testRefreshInvalidatesConfirmationEvenAtSamePath() async throws {
        let ws = try await workspace()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        ws.left.refresh()
        try await waitFor { ws.left.isReady }
        ws.apply(review)
        try await waitFor { !ws.isWorking }
        XCTAssertNotNil(ws.error)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), ["stale"])
    }

    func testCancellingPreviewKeepsLockUntilCleanup() async throws {
        let ws = try await workspace()
        ws.preview()
        ws.cancel()
        XCTAssertEqual(ws.activity, .stopping)
        ws.preview()
        XCTAssertEqual(ws.activity, .stopping)
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.status, "Preview cancelled")
        XCTAssertNil(ws.error)
        XCTAssertNil(ws.review)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), ["stale"])
    }

    func testStaleDeleteCannotRemoveReplacement() async throws {
        let ws = try await workspace()
        let item = try XCTUnwrap(ws.right.items.first)
        ws.requestDeletion(item, on: .right)
        try await waitFor { !ws.isWorking }
        let request = try XCTUnwrap(ws.deletion)
        try FileManager.default.moveItem(atPath: item.path, toPath: item.path + ".previous")
        try write(item.path, "replacement")
        ws.remove(request)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.error)
        XCTAssertEqual(try String(contentsOfFile: item.path, encoding: .utf8), "replacement")
    }

    func testNewFoldersAndNamesNeverReplaceAnything() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        func give(_ name: String, to old: String?) async throws {
            if let old { ws.requestRename(try XCTUnwrap(ws.left.items.first { $0.name == old }), on: .left) }
            else { ws.requestNewFolder(on: .left) }
            try await waitFor { !ws.isWorking }
            ws.apply(try XCTUnwrap(ws.naming, ws.error ?? ""), name: name)
            try await waitFor { !ws.isWorking && ws.left.isReady }
        }
        func names() throws -> [String] { try FileManager.default.contentsOfDirectory(atPath: ws.left.path).sorted() }

        try await give("new folder", to: nil)
        XCTAssertNil(ws.error)
        XCTAssertEqual(ws.left.shown, ws.left.path + "/new folder")
        XCTAssertTrue(try XCTUnwrap(ws.left.items.first { $0.name == "new folder" }).isDirectory)

        // A renamed item stays checked, and nothing else becomes checked.
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "café" }))
        try await give("tea.txt", to: "café")
        XCTAssertEqual(ws.left.selection, [ws.left.path + "/tea.txt"])
        XCTAssertFalse(ws.left.selectionNeedsReview)
        XCTAssertEqual(try String(contentsOfFile: ws.left.path + "/tea.txt", encoding: .utf8), "new")

        // Only the case changes, for a file and a folder.
        try await give("Tea.txt", to: "tea.txt")
        try await give("New Folder", to: "new folder")
        XCTAssertNil(ws.error)
        XCTAssertEqual(try names(), [".hidden", "New Folder", "Tea.txt"])

        // Names that exist, seen in the list or not yet.
        ws.requestNewFolder(on: .left)
        try await waitFor { !ws.isWorking }
        let request = try XCTUnwrap(ws.naming)
        for bad in ["", "  ", ".", "..", "a/b", "Tea.txt", ".hidden", String(repeating: "é", count: 128)] {
            XCTAssertFalse(request.accepts(bad), bad)
        }
        try write(ws.left.path + "/late", "keep")
        ws.apply(request, name: "late")
        try await waitFor { !ws.isWorking && ws.left.isReady }
        XCTAssertEqual(ws.error, "This name is already taken.")
        ws.error = nil
        ws.requestRename(try XCTUnwrap(ws.left.items.first { $0.name == "Tea.txt" }), on: .left)
        try await waitFor { !ws.isWorking }
        try createFolder(ws.left.path + "/later")
        ws.apply(try XCTUnwrap(ws.naming), name: "later")
        try await waitFor { !ws.isWorking && ws.left.isReady }
        XCTAssertEqual(ws.error, "This name is already taken.")
        XCTAssertEqual(try names(), [".hidden", "New Folder", "Tea.txt", "late", "later"])
        XCTAssertEqual(try String(contentsOfFile: ws.left.path + "/late", encoding: .utf8), "keep")
    }

    func testARenameReachesOnlyTheItemThatWasPicked() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let item = try XCTUnwrap(ws.right.items.first)
        ws.requestRename(item, on: .right)
        try await waitFor { !ws.isWorking }
        let request = try XCTUnwrap(ws.naming)
        try FileManager.default.moveItem(atPath: item.path, toPath: item.path + ".previous")
        try write(item.path, "replacement")
        ws.apply(request, name: "renamed")
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertNotNil(ws.error)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path).sorted(), ["stale", "stale.previous"])
    }

    func testCancellingASyncThatHasStartedIsNotAnError() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        for d in 0..<40 {
            try createFolder(ws.left.path + "/d\(d)")
            for f in 0..<250 { try write(ws.left.path + "/d\(d)/f\(f)", "x\(f)") }
        }
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        ws.apply(review)
        try await waitFor { (review.job.progress()?.itemsDone ?? 0) > 100 }
        ws.cancel()
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.error)
        XCTAssertTrue(ws.statusNeedsAttention)
    }

    func testAnUnreadableFileBehindManySkipsNeedsAttention() async throws {
        let ws = try await workspace()
        defer { ws.stop() }
        let dir = ws.left.path + "/dir"
        try createFolder(dir)
        try write(dir + "/a-secret", "x")
        XCTAssertEqual(chmod(dir + "/a-secret", 0), 0)
        for i in 0..<300 { XCTAssertEqual(mkfifo(dir + "/pipe\(i)", 0o600), 0) }
        ws.left.refresh()
        try await waitFor { ws.canPreview }
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "dir" }))
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking }
        let result = try XCTUnwrap(ws.transferResult)
        XCTAssertEqual(result.outcome.skippedCount, 301)
        XCTAssertTrue(result.outcome.needsAttention)
        XCTAssertFalse(ws.left.selection.isEmpty)
    }
}
