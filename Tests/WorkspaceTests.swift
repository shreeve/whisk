import XCTest
@testable import PairSync

@MainActor
final class WorkspaceTests: XCTestCase {
    private func workspace(defaults supplied: UserDefaults? = nil) async throws -> Workspace {
        try requireTools()
        let root = try temporaryDirectory()
        try createFolder(root + "/left")
        try createFolder(root + "/right")
        try write(root + "/left/café", "new")
        try write(root + "/left/.hidden")
        try write(root + "/right/stale")
        let key = "PairSyncTests.\(UUID())"
        let defaults = try XCTUnwrap(supplied ?? UserDefaults(suiteName: key))
        addTeardownBlock { UserDefaults.standard.removePersistentDomain(forName: key) }
        let ws = Workspace(leftPath: root + "/left", rightPath: root + "/right", defaults: defaults,
                           recovery: RecoveryStore(root: URL(fileURLWithPath: root + "/recovery")))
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

    func testCopyConfirmationIsImmediateAndOptOutRequiresApproval() async throws {
        let domain = "PairSyncCopy.\(UUID())"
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
        ws.dismissCopyPrompt()
        ws.confirmCopy(first, dontAskAgain: true)
        XCTAssertTrue(ws.confirmNewCopies)
        XCTAssertFalse(ws.isWorking)
        ws.copySelection()
        let stale = try XCTUnwrap(ws.copyPrompt)
        ws.right.refresh()
        try await waitFor { ws.right.isReady }
        ws.confirmCopy(stale, dontAskAgain: true)
        XCTAssertNotNil(ws.error)
        XCTAssertTrue(ws.confirmNewCopies)
        XCTAssertFalse(ws.isWorking)
        ws.error = nil
        ws.copySelection()
        ws.confirmCopy(try XCTUnwrap(ws.copyPrompt), dontAskAgain: true)
        try await waitFor { ws.canPreview }
        XCTAssertTrue(ws.transferResult?.verified == true)
        let reopened = try await workspace(defaults: prefs)
        XCTAssertFalse(reopened.confirmNewCopies)
        reopened.left.selectAll()
        reopened.copySelection()
        XCTAssertNil(reopened.copyPrompt)
        try await waitFor { reopened.canPreview }
        XCTAssertTrue(reopened.transferResult?.verified == true)
        reopened.confirmNewCopies = true
        XCTAssertTrue(prefs.bool(forKey: "confirmNewCopies"))
        reopened.syncNow()
        XCTAssertNotNil(reopened.folderPrompt)
    }

    func testOnlyExtrasNeedsAnExplicitChoiceAndResetsOnReopen() async throws {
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
        for _ in 0..<2 {
            ws.preview()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review, ws.error ?? "")
            XCTAssertEqual(review.extras, 1)
            XCTAssertTrue(review.keepingExtras.changes.isEmpty)
            XCTAssertEqual(review.preview.paths.removed, ["album/.extra"])
            ws.apply(review)
            XCTAssertEqual(ws.review?.id, review.id)
            XCTAssertFalse(ws.isWorking)
            XCTAssertFalse(ws.hasUndo)
            ws.dismissReview()
            ws.apply(review, deleteExtras: true)
            XCTAssertFalse(ws.isWorking)
            XCTAssertTrue(FileManager.default.fileExists(atPath: right + "/.extra"))
        }
    }

    func testDefaultSyncExcludesExtrasFromTransferAndUndo() async throws {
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
        XCTAssertEqual(review.extras, 1)
        XCTAssertEqual(review.selected(deleteExtras: true).paths.removed, ["album/extra"])
        let kept = review.selected(deleteExtras: false)
        XCTAssertEqual(kept.plan.mode, .update)
        XCTAssertFalse(kept.paths.all.contains("album/extra"))
        XCTAssertEqual(kept.deletions, 0)
        ws.apply(review)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(ws.transferResult?.verified == true, ws.error ?? ws.status)
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/album/extra"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/album/new"))
        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        let undo = try XCTUnwrap(ws.review)
        XCTAssertEqual(undo.extras, 0)
        XCTAssertFalse(undo.preview.paths.all.contains("album/extra"))
        ws.apply(undo)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path + "/album"), ["extra"])
    }

    func testCopyLabelChecksBothPanesAndNeverOverwritesALateArrival() async throws {
        let ws = try await workspace()
        XCTAssertEqual(ws.selectionSummary.intent, .preview)
        ws.left.selectAll()
        XCTAssertEqual(ws.selectionSummary.intent, .copy)
        try write(ws.right.path + "/café", "late arrival")
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking }
        XCTAssertNotNil(ws.review)
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/café", encoding: .utf8), "late arrival")
        ws.dismissReview()
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        XCTAssertEqual(ws.selectionSummary.intent, .preview)
        ws.chooseDirection(.rightToLeft)
        ws.right.selectAll()
        XCTAssertEqual(ws.selectionSummary.intent, .preview)
    }

    func testCopySelectionWithNoMatchesAndIndeterminateProgress() async throws {
        let ws = try await workspace()
        ws.left.selectAll()
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertEqual(ws.transferResult?.verified, true)
        XCTAssertNil(ws.review)
        var progress = TransferProgress(total: 0)
        progress.stage(bytes: 1234, name: "New items")
        XCTAssertEqual(progress.completed, 1234)
        XCTAssertNil(progress.fraction)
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
        XCTAssertEqual(ws.transferResult?.skippedItems, [.init(path: "project/pipe", kind: .pipe)])
        XCTAssertTrue(ws.log.entries.last?.message.contains("project/pipe") == true)
        XCTAssertFalse(ws.log.isVisible)
        XCTAssertNil(try FileID.read(ws.right.path + "/project/pipe"))
    }

    func testLogVisibilityRemembersBothChoices() async throws {
        let domain = "PairSyncLog.\(UUID())"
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

    func testProgressShowsFirstThenLatestFileAndByteCountInBurst() async throws {
        let display = ProgressDisplay(total: 20_000, staged: 500)
        XCTAssertEqual(display.visible.completed, 500)
        display.update { $0.update(bytes: 501, item: "First") }
        for file in 502...10_000 {
            display.update { $0.update(bytes: Int64(file), item: "File \(file)") }
        }
        display.update { $0.update(bytes: 10_001, item: nil) }
        XCTAssertEqual(display.visible.item, "First")
        XCTAssertEqual(display.visible.completed, 501)
        try await waitFor { display.visible.item == "File 10000" }
        XCTAssertEqual(display.visible.completed, 10_001)
    }

    func testViewSizeDefaultsToLargeAndPersistsWithoutChangingTheTransfer() async throws {
        let domain = "PairSyncSize.\(UUID())"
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

    func testUpdaterWaitsForSyncUndoAndAlertsBeforeRelaunching() async throws {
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

        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review))
        XCTAssertTrue(updates.postponeIfBusy { completions.append(ws.status) })
        try await waitFor { ws.canPreview && completions.count == 2 }
        XCTAssertEqual(completions, ["Sync completed", "Last sync undone"])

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
        ws.dismissFilePreview()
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
        ws.dismissFolderPrompt()
        ws.confirmFolder(prompt)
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

    func testWholeFolderPromptIsRequiredEveryTimeAndBoundToBothPanes() async throws {
        let ws = try await workspace()
        for direction in SyncDirection.allCases {
            ws.preview(direction: direction)
            let prompt = try XCTUnwrap(ws.folderPrompt)
            XCTAssertEqual(prompt.plan.scope, .folder)
            XCTAssertEqual(prompt.plan.direction, direction)
            XCTAssertTrue(ws.locked)
            XCTAssertFalse(ws.isWorking)
            XCTAssertTrue(ws.log.entries.isEmpty)
            ws.dismissFolderPrompt()
            ws.confirmFolder(prompt)
            XCTAssertTrue(ws.canPreview)
            XCTAssertNil(ws.review)
        }
        ws.preview(direction: .leftToRight)
        let stale = try XCTUnwrap(ws.folderPrompt)
        ws.right.refresh()
        try await waitFor { ws.right.isReady }
        ws.confirmFolder(stale)
        XCTAssertNotNil(ws.error)
        XCTAssertNil(ws.review)
        XCTAssertFalse(ws.isWorking)
        ws.error = nil
        ws.left.selectAll()
        ws.preview()
        XCTAssertNil(ws.folderPrompt)
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.review?.preview.plan.scope, .selection(["café"]))
        ws.dismissReview()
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
        XCTAssertFalse(ws.hasUndo)
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.left.path + "/stale"))
    }

    func testQuickSyncBothChecksumSettingsAndDirectionsKeepRecoveryAndVerification() async throws {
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
                XCTAssertNil(ws.review)
                XCTAssertEqual(ws.status, "Sync completed")
                XCTAssertTrue(ws.hasUndo)
                let result = try XCTUnwrap(ws.transferResult)
                XCTAssertTrue(result.verified)
                XCTAssertFalse(result.undo)
                XCTAssertEqual(result.destination, ws.destination.endpoint)
                XCTAssertTrue(result.detail.contains(item.size.formattedFileSize))
                XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: output)),
                               try Data(contentsOf: URL(fileURLWithPath: item.path)))
                XCTAssertTrue(ws.source.selection.isEmpty)
                ws.undoLastSync()
                try await waitFor { !ws.isWorking }
                let reverse = try XCTUnwrap(ws.review)
                XCTAssertNotNil(reverse.undo)
                ws.apply(reverse)
                try await waitFor { !ws.isWorking && ws.destination.isReady }
                XCTAssertEqual(try String(contentsOfFile: output, encoding: .utf8), "old destination content")
                XCTAssertEqual(ws.transferResult?.undo, true)
                XCTAssertEqual(ws.transferResult?.verified, true)
                XCTAssertFalse(ws.hasUndo)
                ws.source.selectAll()
                XCTAssertNil(ws.transferResult, "A new selection should reveal the mode and direction controls")
                ws.source.refresh()
                XCTAssertNil(ws.transferResult, "A stale receipt must not flash during refresh")
            }
        }
    }

    func testLogNamesNewArrivalBeforeTransfer() async throws {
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
        let entry = try XCTUnwrap(ws.log.entries.last)
        XCTAssertTrue(entry.isError)
        XCTAssertTrue(entry.message.contains("Destination item appeared: café (This Mac)"), entry.message)
        XCTAssertEqual(try String(contentsOfFile: path, encoding: .utf8), "late arrival")
    }

    func testLogNamesChangedItemAndMachineBeforeTransfer() async throws {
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
            ws.apply(review)
            try await waitFor { !ws.isWorking }
            let entry = try XCTUnwrap(ws.log.entries.last)
            let side = sourceChanged ? "Source" : "Destination"
            XCTAssertTrue(entry.isError)
            XCTAssertTrue(entry.message.contains("\(side) item changed: café (This Mac)"), entry.message)
            XCTAssertEqual(try String(contentsOfFile: target, encoding: .utf8), sourceChanged ? "old content" : "late edit")
        }
    }

    func testReviewPausesForEveryDeletionUntilApproved() async throws {
        let ws = try await workspace()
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
        XCTAssertEqual(first.preview.deletions, 1)
        XCTAssertFalse(ws.hasUndo)
        XCTAssertTrue(FileManager.default.fileExists(atPath: extra))
        ws.dismissReview()
        ws.apply(first)
        XCTAssertTrue(ws.canPreview)
        XCTAssertTrue(FileManager.default.fileExists(atPath: extra))
        ws.preview()
        try await waitFor { !ws.isWorking }
        let second = try XCTUnwrap(ws.review)
        XCTAssertNotEqual(first.id, second.id)
        XCTAssertEqual(second.extras, 1)
        XCTAssertEqual(second.selected(deleteExtras: false).deletions, 0)
        ws.apply(second, deleteExtras: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(ws.hasUndo)
        XCTAssertFalse(FileManager.default.fileExists(atPath: extra))
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/stale"))
    }

    func testQuickSyncRequiresReviewOfAllReplacedFolderContents() async throws {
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
        XCTAssertEqual(review.extras, 0)
        XCTAssertTrue(review.selected(deleteExtras: false).paths.removed.contains("café/inside"))
        XCTAssertTrue(FileManager.default.fileExists(atPath: target + "/inside"))
        ws.apply(review)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(ws.transferResult?.verified == true, ws.error ?? ws.status)
        XCTAssertEqual(try String(contentsOfFile: target, encoding: .utf8), "new")
        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review))
        try await waitFor { !ws.isWorking && ws.right.isReady }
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
            XCTAssertEqual(review.preview.replacements, 1)
            XCTAssertTrue(review.preview.hasDestructiveChanges)
            XCTAssertEqual(review.intent, .syncNow)
            XCTAssertFalse(ws.hasUndo)
            XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: ws.right.path + "/stale")), before)
            XCTAssertFalse(FileManager.default.fileExists(atPath: ws.right.path + "/café"))
        }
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
            ws.dismissFolderPrompt()
            ws.confirmFolder(first)
            XCTAssertTrue(ws.canPreview)
            XCTAssertFalse(ws.hasUndo)
            ws.syncNow()
            ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
            try await waitFor { !ws.isWorking && ws.right.isReady }
            XCTAssertNil(ws.error)
            XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/stale"))
            XCTAssertNil(ws.review)
            XCTAssertTrue(ws.hasUndo)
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
        XCTAssertFalse(ws.hasUndo)
        XCTAssertTrue(ws.canPreview)
        let file = try XCTUnwrap(ws.left.visibleItems.first)
        try FileManager.default.copyItem(atPath: file.path, toPath: ws.right.path + "/" + file.name)
        ws.syncNow()
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.status, "No changes needed")
        XCTAssertEqual(ws.left.selection, [file.id])
        XCTAssertNil(ws.review)
        XCTAssertFalse(ws.hasUndo)
    }

    func testVerifiedRightToLeftSyncClearsOnlySourceAndHonorsSavedPreference() async throws {
        let key = "PairSync.Selection.\(UUID())"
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
            XCTAssertNil(ws.transferEngine)
            XCTAssertTrue(try XCTUnwrap(ws.transferResult).detail.hasPrefix("rsync  ·  "))
            XCTAssertEqual(ws.left.selection, left)
            XCTAssertEqual(ws.right.selection, keep ? right : [])
            ws.preview()
            if keep {
                try await waitFor { !ws.isWorking }
                XCTAssertEqual(ws.review?.preview.changes, [])
            } else {
                XCTAssertNotNil(ws.folderPrompt)
                ws.dismissFolderPrompt()
            }
            ws.keepSelection = true
        }
    }

    func testSparseCopiesDefaultOnAndOptOutPersistsThroughUndo() async throws {
        let key = "PairSync.Sparse.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: key))
        defer { defaults.removePersistentDomain(forName: key) }
        let first = try await workspace(defaults: defaults)
        XCTAssertTrue(first.sparseFiles)
        first.sparseFiles = false
        first.stop()
        let ws = try await workspace(defaults: defaults)
        defer { ws.stop() }
        XCTAssertFalse(ws.sparseFiles)
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        for dryRun in [true, false] {
            XCTAssertFalse(review.preview.plan.command(dryRun: dryRun).arguments.contains("-S"))
        }
        ws.apply(review)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(ws.hasUndo)
        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        let undo = try XCTUnwrap(ws.review)
        XCTAssertFalse(undo.preview.plan.sparseFiles)
        ws.dismissReview()
        ws.sparseFiles = true
        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        let sparse = try XCTUnwrap(ws.review)
        XCTAssertTrue(sparse.preview.plan.command(dryRun: false).arguments.contains("-S"))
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
            XCTAssertTrue(ws.status.contains(cancel ? "Cancelled" : "Partial"), ws.status)
            XCTAssertEqual(ws.left.selection, original)
            XCTAssertTrue(ws.statusNeedsAttention)
            if cancel {
                XCTAssertNil(ws.transferResult)
            } else {
                XCTAssertEqual(ws.transferResult?.verified, false)
                ws.dismissTransferResult()
                XCTAssertNil(ws.transferResult)
                XCTAssertFalse(ws.hasUndo)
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

    func testOptingIntoDeletionRejectsUnreadableSource() async throws {
        let ws = try await workspace()
        let locked = ws.left.path + "/locked"
        try write(locked, "unreadable")
        XCTAssertEqual(chmod(locked, 0), 0)
        defer { _ = chmod(locked, 0o600) }
        ws.preview()
        ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review)
        XCTAssertEqual(review.extras, 1)
        ws.apply(review, deleteExtras: true)
        try await waitFor { !ws.isWorking }
        XCTAssertTrue(ws.error?.contains("locked") == true, ws.error ?? ws.status)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), ["stale"])
    }

    func testPartialTransferRefreshesDestinationAndKeepsWarning() async throws {
        let ws = try await workspace()
        let locked = ws.left.path + "/locked"
        try write(ws.right.path + "/café", "original bytes")
        try write(locked, "unreadable")
        try FileManager.default.setAttributes([.posixPermissions: 0], ofItemAtPath: locked)
        ws.left.refresh()
        try await waitFor { ws.left.isReady }
        ws.preview()
        ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        ws.apply(review)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(ws.right.items.contains { $0.name == "café" })
        XCTAssertFalse(ws.right.items.contains { $0.name == "locked" })
        XCTAssertTrue(ws.log.entries.last?.message.contains("exit 23") == true)
        XCTAssertTrue(ws.status.contains("Partial"))
        XCTAssertFalse(ws.hasUndo)
        let folders = try FileManager.default.contentsOfDirectory(at: ws.recovery.root, includingPropertiesForKeys: nil,
                                                                options: .skipsHiddenFiles)
        let saved = try XCTUnwrap(folders.first).appending(path: "Before/café")
        XCTAssertEqual(try String(contentsOf: saved, encoding: .utf8), "original bytes")
    }

    func testUndoRequiresReviewAfterNavigationAndRefreshesOnlyOriginalDestination() async throws {
        let ws = try await workspace()
        let target = ws.right.path
        ws.preview()
        ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
        try await waitFor { !ws.isWorking }
        XCTAssertFalse(ws.hasUndo)
        ws.apply(try XCTUnwrap(ws.review), deleteExtras: true)
        try await waitFor { ws.canPreview }
        XCTAssertTrue(ws.hasUndo, ws.error ?? ws.status)
        XCTAssertEqual(Set(ws.right.items.map(\.name)), [".hidden", "café"])
        ws.left.open(target)
        ws.right.open(ws.left.home + "/this-path-should-not-exist-\(UUID())")
        try await waitFor { ws.left.isReady && !ws.right.isLoading }
        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        let dismissed = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertTrue(dismissed.preview.plan.isUndo)
        XCTAssertEqual(dismissed.preview.plan.destination.dir, target)
        XCTAssertEqual(dismissed.preview.deletions, 2)
        ws.dismissReview()
        ws.apply(dismissed)
        XCTAssertFalse(ws.isWorking)
        XCTAssertTrue(ws.hasUndo)
        XCTAssertFalse(FileManager.default.fileExists(atPath: target + "/stale"))
        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        let undo = try XCTUnwrap(ws.review, ws.error ?? "")
        ws.apply(undo)
        try await waitFor { !ws.isWorking && ws.left.isReady }
        XCTAssertNil(ws.error)
        XCTAssertEqual(ws.left.items.map(\.name), ["stale"])
        XCTAssertEqual(ws.status, "Last sync undone")
        XCTAssertFalse(ws.hasUndo)
        ws.undoLastSync()
        XCTAssertFalse(ws.isWorking)
    }

    func testCancellationBeforeCopyKeepsOriginalAndNoUndo() async throws {
        let ws = try await workspace()
        ws.preview()
        ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review))
        XCTAssertEqual(ws.activity, .saving)
        ws.cancel()
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.error)
        XCTAssertTrue(ws.status.contains("Destination unchanged"))
        XCTAssertFalse(ws.hasUndo)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), ["stale"])
    }

    func testBackupFailureDoesNotStartTransfer() async throws {
        let ws = try await workspace()
        ws.preview()
        ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
        try await waitFor { !ws.isWorking }
        let approval = try XCTUnwrap(ws.review)
        try write(ws.recovery.root.path, "occupied")
        ws.apply(approval)
        try await waitFor { !ws.isWorking }
        XCTAssertNotNil(ws.error)
        XCTAssertFalse(ws.hasUndo)
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: ws.right.path), ["stale"])
        XCTAssertEqual(try String(contentsOf: ws.recovery.root, encoding: .utf8), "occupied")
    }

    func testLaterEditBetweenUndoPreviewAndConfirmationIsPreserved() async throws {
        let ws = try await workspace()
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        ws.apply(try XCTUnwrap(ws.review))
        try await waitFor { !ws.isWorking && ws.right.isReady }
        ws.undoLastSync()
        try await waitFor { !ws.isWorking }
        let undo = try XCTUnwrap(ws.review, ws.error ?? "")
        try write(ws.right.path + "/café", "newer work")
        ws.apply(undo)
        try await waitFor { !ws.isWorking }
        XCTAssertNotNil(ws.error)
        XCTAssertTrue(ws.hasUndo)
        XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/café", encoding: .utf8), "newer work")
    }

    func testPreviewDoesNotExecuteOrAllowDirectionChanges() async throws {
        let ws = try await workspace()
        ws.chooseDirection(.leftToRight)
        ws.chooseDirection(.leftToRight)
        XCTAssertEqual(ws.direction, .leftToRight)
        ws.left.selectAll()
        ws.preview(direction: .rightToLeft)
        let prompt = try XCTUnwrap(ws.folderPrompt)
        XCTAssertEqual(prompt.plan.source, ws.right.endpoint)
        XCTAssertEqual(prompt.plan.destination, ws.left.endpoint)
        XCTAssertFalse(ws.isWorking)
        ws.confirmFolder(prompt)
        ws.preview(direction: .leftToRight)
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.preview.plan.direction, .rightToLeft)
        XCTAssertEqual(review.preview.plan.mode, .mirror)
        XCTAssertEqual(review.preview.plan.scope, .folder)
        XCTAssertEqual(review.preview.deletions, 2)
        ws.chooseDirection(.leftToRight)
        XCTAssertEqual(ws.direction, .rightToLeft)
        ws.dismissReview()
        ws.apply(review)
        XCTAssertFalse(ws.isWorking)
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.left.path + "/café"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.left.path + "/stale"))
    }

    func testSelectedMirrorRequiresConfirmationAndKeepsOtherFiles() async throws {
        let ws = try await workspace()
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.preview.plan.scope, .selection(["café"]))
        XCTAssertFalse(FileManager.default.fileExists(atPath: ws.right.path + "/café"))
        ws.apply(review)
        ws.apply(review)
        try await waitFor { !ws.isWorking && !ws.right.isLoading }
        XCTAssertNil(ws.error)
        XCTAssertEqual(Set(ws.right.items.map(\.name)), ["café", "stale"])
        XCTAssertTrue(ws.log.entries.contains { $0.message.contains("café") })
        XCTAssertTrue(ws.log.entries.contains { $0.message.hasPrefix("$ ") && $0.message.contains(" -S ") })
        XCTAssertEqual(ws.log.entries.dropLast().last?.message, "Transferred with rsync")
        XCTAssertEqual(ws.log.entries.last?.message, "✓ Sync completed")
        XCTAssertFalse(ws.log.isVisible, "A transfer must leave a collapsed log closed")
        XCTAssertTrue(ws.left.selection.isEmpty)
        XCTAssertTrue(ws.left.selectionNeedsReview)
        XCTAssertThrowsError(try ws.left.scope(), "Clearing the checks must not select the entire folder")
    }

    func testRefreshInvalidatesConfirmationEvenAtSamePath() async throws {
        let ws = try await workspace()
        ws.preview()
        ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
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
        ws.confirmFolder(try XCTUnwrap(ws.folderPrompt))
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
}
