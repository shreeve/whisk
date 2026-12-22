import SwiftUI
import XCTest
@testable import WhiskApp

/// Exercise the actual SwiftUI bindings and native controls without opening a
/// window on the user's desktop or sending events to another application.
@MainActor
final class ViewTests: XCTestCase {
    func testReviewExplainsContentAndMetadataDecisions() {
        func label(_ action: String, _ reason: String) -> String {
            WhiskRow(path: "example", action: action, reason: reason, bytes: 0).explanation
        }
        XCTAssertEqual(label("Skip", "QuickMatch"), "Size and date match")
        XCTAssertEqual(label("Metadata", "QuickMatch"), "Dates or permissions")
        XCTAssertEqual(label("Metadata", "Directory"), "Dates or permissions")
        XCTAssertEqual(label("Conflict", "PrivilegedMode"), "Special permissions")
        XCTAssertEqual(label("Protect", "ConflictAlias"), "Linked to a skipped item")
        XCTAssertEqual(label("Replace", "TailMismatch"), "Contents differ")
        XCTAssertEqual(label("Conflict", "Unknown"), "Unknown")
    }

    private func fixtures() async throws -> Workspace {
        let root = try temporaryDirectory()
        try createFolder(root + "/source")
        try createFolder(root + "/target/report")
        try write(root + "/source/report", "new contents")
        try write(root + "/source/notes")
        try write(root + "/target/report/old")
        let defaults = try XCTUnwrap(UserDefaults(suiteName: "PairSyncViews.\(UUID())"))
        let ws = Workspace(leftPath: root + "/source", rightPath: root + "/target", defaults: defaults,
                           recovery: RecoveryStore(root: URL(fileURLWithPath: root + "/recovery")))
        try await waitFor { ws.canPreview }
        return ws
    }

    private func withView<Content: View>(_ content: Content, size: NSSize,
                                         check: (NSView) async throws -> Void) async throws {
        _ = NSApplication.shared
        let frame = NSRect(origin: .zero, size: size)
        let window = NSWindow(contentRect: frame, styleMask: [.titled], backing: .buffered, defer: false)
        window.isReleasedWhenClosed = false
        defer {
            window.contentView = nil
            window.close()
        }
        let view = NSHostingView(rootView: content.frame(width: size.width, height: size.height))
        window.contentView = view
        view.frame = frame
        view.layoutSubtreeIfNeeded()
        window.displayIfNeeded()
        try await check(view)
    }

    func testFocusOutlinesRequireOptInAndFollowInput() async throws {
        struct Probe: View {
            @Environment(\.showFocusOutline) var visible
            let report: (Bool) -> Void
            var body: some View {
                Color.clear.onChange(of: visible, initial: true) { report(visible) }
            }
        }
        let name = "PairSyncFocus.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: name))
        defer { defaults.removePersistentDomain(forName: name) }
        var shown: Bool?
        let probe = Probe { shown = $0 }.modifier(KeyboardFocus()).defaultAppStorage(defaults)
        try await withView(probe, size: NSSize(width: 200, height: 100)) { view in
            let window = try XCTUnwrap(view.window)
            window.alphaValue = 0
            window.ignoresMouseEvents = true
            window.orderBack(nil)
            defer { window.orderOut(nil) }
            try await waitFor { shown == false }

            @MainActor func tab() throws {
                let key = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero,
                    modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime,
                    windowNumber: window.windowNumber, context: nil, characters: "\t",
                    charactersIgnoringModifiers: "\t", isARepeat: false, keyCode: 48))
                NSApp.sendEvent(key)
            }
            try tab()
            try await Task.sleep(for: .milliseconds(60))
            XCTAssertEqual(shown, false)
            defaults.set(true, forKey: "showKeyboardFocus")
            try await Task.sleep(for: .milliseconds(60))
            try tab()
            try await waitFor { shown == true }

            let click = try XCTUnwrap(NSEvent.mouseEvent(with: .leftMouseDown, location: .zero,
                modifierFlags: [], timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, eventNumber: 1, clickCount: 1, pressure: 1))
            NSApp.sendEvent(click)
            try await waitFor { shown == false }
            try tab()
            try await waitFor { shown == true }
            defaults.set(false, forKey: "showKeyboardFocus")
            try await waitFor { shown == false }
        }
    }

    func testOnlyMirroringCanDeleteExtras() async throws {
        let plan = try localPlan()
        try write(plan.destination.dir + "/extra")
        for mode in SyncMode.allCases {
            let request = try SyncPlan(from: plan.source, to: plan.destination, mode: mode, scope: .folder)
            let preview = try await request.preview()
            XCTAssertEqual(preview.summary.deletions, mode == .mirror ? 1 : 0)
            XCTAssertEqual(preview.rows.map(\.action), [mode == .mirror ? "Delete" : "Keep"])
        }
    }

    private func clickToolbar(_ window: NSWindow, size: BrowserSize, offset: CGFloat = 0, quick: Bool = false) async throws {
        let bounds = try XCTUnwrap(window.contentView).bounds
        let center = NSPoint(x: bounds.midX + offset, y: bounds.height - size.points(54, 62, 72) / 2)
        try await click(window, at: center, quick: quick)
    }

    private func click(_ window: NSWindow, at center: NSPoint, quick: Bool = false) async throws {
        for type in [NSEvent.EventType.leftMouseDown, .leftMouseUp] {
            let click = try XCTUnwrap(NSEvent.mouseEvent(
                with: type, location: center, modifierFlags: quick ? .option : [],
                timestamp: ProcessInfo.processInfo.systemUptime, windowNumber: window.windowNumber,
                context: nil, eventNumber: 1, clickCount: 1, pressure: type == .leftMouseDown ? 1 : 0))
            NSApp.postEvent(click, atStart: true)
            let event = try XCTUnwrap(NSApp.nextEvent(matching: [.leftMouseDown, .leftMouseUp],
                                                      until: nil, inMode: .default, dequeue: true))
            XCTAssertEqual(event.windowNumber, window.windowNumber)
            NSApp.sendEvent(event)
        }
        try await Task.sleep(for: .milliseconds(80))
    }

    func testDirectionArrowsAndConnectionEditor() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        try await withView(ContentView().environment(ws), size: NSSize(width: 920, height: 520)) { view in
            let window = try XCTUnwrap(view.window)
            window.alphaValue = 0
            window.ignoresMouseEvents = true
            window.orderBack(nil)
            defer { window.orderOut(nil) }
            XCTAssertEqual(ws.direction, .leftToRight)
            for size in BrowserSize.allCases {
                ws.browserSize = size
                try await Task.sleep(for: .milliseconds(100))
                for offset: CGFloat in [-125, -125, 125] {
                    try await clickToolbar(window, size: size, offset: offset)
                    XCTAssertEqual(ws.direction, offset < 0 ? .rightToLeft : .leftToRight)
                    XCTAssertTrue(ws.canPreview)
                    XCTAssertNil(ws.folderPrompt)
                    XCTAssertFalse(ws.isWorking)
                }
            }
            ws.right.beginConnection()
            try await waitFor { view.firstControl(NSTextField.self) != nil }
            XCTAssertFalse(ws.canPreview)
            ws.right.cancelConnect()
            try await waitFor { view.firstControl(NSTextField.self) == nil }
            XCTAssertTrue(ws.canPreview)
        }
    }

    func testToolbarIgnoresLongMatchingFolderNames() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        @MainActor func toolbar() async throws -> Data {
            var pixels = Data()
            try await withView(ContentView().environment(ws), size: NSSize(width: 920, height: 520)) { view in
                let height = ws.browserSize.points(54, 62, 72)
                let rect = NSRect(x: 300, y: view.isFlipped ? 0 : view.bounds.height - height, width: 320, height: height)
                let image = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: rect))
                view.cacheDisplay(in: rect, to: image)
                pixels = Data(bytes: try XCTUnwrap(image.bitmapData), count: image.bytesPerRow * image.pixelsHigh)
            }
            return pixels
        }
        let before = try await toolbar()
        let name = String(repeating: "Camera Masters and Audio ", count: 9) + "December"
        for pane in [ws.left, ws.right] {
            let path = pane.path + "/" + name
            try createFolder(path)
            pane.open(path)
        }
        try await waitFor { ws.canPreview }
        XCTAssertEqual(ws.left.folderName, name)
        XCTAssertEqual(ws.right.folderName, name)
        let after = try await toolbar()
        XCTAssertEqual(before, after)
        ws.chooseDirection(.rightToLeft)
        let reversed = try await toolbar()
        XCTAssertNotEqual(after, reversed)
    }

    func testFolderTitleUsesAvailableHeaderWidth() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        let path = ws.left.path + "/Applications"
        try createFolder(path)
        ws.left.open(path)
        try await waitFor { ws.canPreview }

        @MainActor func title(width: CGFloat) async throws -> Data {
            var result = Data()
            try await withView(ContentView().environment(ws), size: NSSize(width: width, height: 902)) { view in
                let top = ws.browserSize.points(54, 62, 72)
                let height = ws.browserSize.points(48, 58, 69)
                let y = view.isFlipped ? top : view.bounds.height - top - height
                // Compare the rendered title and chevron, excluding the adaptive toolbar.
                let rect = NSRect(x: 56, y: y, width: 160, height: height)
                let image = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: rect))
                view.cacheDisplay(in: rect, to: image)
                result = Data(bytes: try XCTUnwrap(image.bitmapData), count: image.bytesPerRow * image.pixelsHigh)
            }
            return result
        }
        for size in BrowserSize.allCases {
            ws.browserSize = size
            let wide = try await title(width: 1224)
            let narrow = try await title(width: 920)
            XCTAssertEqual(narrow, wide, "Applications should fit at minimum width in \(size.rawValue)")
        }
    }

    func testOpeningFolderPreservesTheDisplayedFrameUntilTheListingArrives() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        ws.chooseDirection(.rightToLeft)
        let pane = ws.source
        pane.selectAll()
        try await withView(ContentView().environment(ws), size: NSSize(width: 920, height: 520)) { view in
            @MainActor func frame() throws -> Data {
                view.layoutSubtreeIfNeeded()
                view.window?.displayIfNeeded()
                let image = try XCTUnwrap(view.bitmapImageRepForCachingDisplay(in: view.bounds))
                view.cacheDisplay(in: view.bounds, to: image)
                return Data(bytes: try XCTUnwrap(image.bitmapData), count: image.bytesPerRow * image.pixelsHigh)
            }

            let before = try frame()
            pane.open(pane.path + "/report")
            // Stay on the main actor until the pending frame is captured.
            // The listing task can't commit its result between these checks.
            XCTAssertFalse(ws.canPreview)
            XCTAssertEqual(try frame(), before)
            try await waitFor { ws.canPreview }
            XCTAssertEqual(pane.visibleItems.map(\.name), ["old"])
            XCTAssertNotEqual(try frame(), before)
        }
    }

    func testDeniedFolderReturnsToFreshListingWithOriginalChecks() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        let pane = ws.left
        let original = pane.endpoint
        let denied = pane.path + "/Downloads"
        try createFolder(denied)
        XCTAssertEqual(chmod(denied, 0), 0)
        defer { chmod(denied, 0o700) }
        pane.refresh()
        try await waitFor { ws.canPreview }
        pane.toggle(try XCTUnwrap(pane.items.last))
        let checked = pane.selection
        XCTAssertEqual(pane.visibleItems.first?.path, denied)
        try await withView(ContentView().environment(ws), size: NSSize(width: 920, height: 520)) { _ in
            try write(original.dir + "/arrived")
            pane.open(denied)
            XCTAssertFalse(ws.canPreview)
            try await waitFor { ws.canPreview && !ws.log.entries.isEmpty }
            XCTAssertEqual(pane.displayedSelection, checked)
            XCTAssertEqual(pane.endpoint, original)
            XCTAssertNil(pane.loadError)
            let notice = try XCTUnwrap(pane.navigationNotice)
            XCTAssertTrue(notice.accessDenied)
            XCTAssertEqual(notice.folder.dir, denied)
            XCTAssertTrue(ws.canPreview)
            XCTAssertEqual(pane.selection, checked)
            XCTAssertTrue(pane.items.contains { $0.name == "arrived" })
            XCTAssertTrue(ws.log.entries.contains { $0.isError && $0.message.contains("Downloads") })
            XCTAssertNil(ws.sheet)
            XCTAssertFalse(ws.isWorking)
            XCTAssertEqual(chmod(denied, 0o700), 0)
            pane.open(denied)
            try await waitFor { ws.canPreview }
            XCTAssertNil(pane.navigationNotice)
            XCTAssertEqual(pane.path, denied)
            XCTAssertTrue(pane.selection.isEmpty)
        }
    }

    func testRemovedFolderAndCheckedItemCannotWidenScopeOnReturn() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        let pane = ws.left
        let item = try XCTUnwrap(pane.items.first)
        pane.toggle(item)
        try await withView(ContentView().environment(ws), size: NSSize(width: 920, height: 520)) { _ in
            try FileManager.default.removeItem(atPath: item.path)
            pane.open(pane.path + "/removed")
            try await waitFor { ws.canPreview }
            let notice = try XCTUnwrap(pane.navigationNotice)
            XCTAssertFalse(notice.accessDenied)
            XCTAssertTrue(pane.selection.isEmpty)
            XCTAssertTrue(pane.selectionNeedsReview)
            XCTAssertThrowsError(try pane.scope())

            pane.open(pane.path + "/another")
            try await waitFor { ws.canPreview }
            pane.dismissNotice(notice.id)
            XCTAssertEqual(pane.navigationNotice?.folder.folderName, "another")
            XCTAssertTrue(pane.selectionNeedsReview)
            XCTAssertThrowsError(try pane.scope())
            try await waitFor { pane.navigationNotice == nil }
            XCTAssertEqual(ws.log.entries.count, 2)
        }
    }

    func testUnavailableReturnFolderStopsAfterOneAttemptAndClearsRows() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        let pane = ws.right
        let original = pane.endpoint
        pane.selectAll()
        try await withView(ContentView().environment(ws), size: NSSize(width: 920, height: 520)) { _ in
            try FileManager.default.removeItem(atPath: original.dir)
            pane.open(original.dir + "/report")
            try await waitFor { !pane.isLoading && ws.log.entries.count >= 2 }
            XCTAssertEqual(ws.log.entries.count, 2)
            XCTAssertEqual(pane.loadError?.folder, original)
            XCTAssertNil(pane.navigationNotice)
            XCTAssertFalse(pane.hasPreviousListing)
            XCTAssertFalse(pane.hasListing)
            XCTAssertTrue(pane.visibleItems.isEmpty)
            XCTAssertTrue(pane.displayedSelection.isEmpty)
            XCTAssertFalse(ws.canPreview)
            XCTAssertThrowsError(try pane.scope())
            try createFolder(original.dir)
            pane.refresh()
            try await waitFor { ws.canPreview }
            XCTAssertTrue(pane.selectionNeedsReview)
            XCTAssertThrowsError(try pane.scope())
        }
    }

    func testPreviewReadsOptionFromTheMouseClick() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        let size = NSSize(width: 1224, height: 760)
        for direction in SyncDirection.allCases {
            ws.chooseDirection(direction)
            for quick in [false, true] {
                try await withView(ContentView().environment(ws), size: size) { view in
                    // Deliver genuine AppKit events to our own invisible window.
                    // An AXPress has no modifier flags. Never move the user's mouse.
                    let window = try XCTUnwrap(view.window)
                    window.alphaValue = 0
                    window.ignoresMouseEvents = true
                    window.orderBack(nil)
                    defer { window.orderOut(nil) }
                    try await Task.sleep(for: .milliseconds(100))
                    try await clickToolbar(window, size: ws.browserSize, quick: quick)
                    guard quick else {
                        XCTAssertNil(ws.folderPrompt)
                        try await waitFor { !ws.isWorking }
                        let review = try XCTUnwrap(ws.review, ws.error ?? "")
                        XCTAssertEqual(review.plan.direction, direction)
                        XCTAssertEqual(review.plan.mode, .update)
                        ws.dismissSheet(id: review.id)
                        return
                    }
                    let prompt = try XCTUnwrap(ws.folderPrompt)
                    XCTAssertEqual(prompt.intent, .syncNow)
                    XCTAssertEqual(prompt.plan.direction, direction)
                    XCTAssertEqual(prompt.plan.mode, .update)
                    XCTAssertNil(ws.review)
                    XCTAssertFalse(ws.isWorking)
                    ws.dismissSheet(id: prompt.id)
                }
            }
        }
    }

    func testScopeSheetCancelsFolderAndCommitsCopyPreferenceOnlyOnApproval() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        ws.syncNow()
        let folder = try XCTUnwrap(ws.folderPrompt)
        let size = NSSize(width: 558, height: 520)
        let content = SyncPromptView(prompt: folder).environment(ws).frame(height: size.height, alignment: .bottom)
        try await withView(content, size: size) { view in
            let window = try XCTUnwrap(view.window)
            window.alphaValue = 0
            window.ignoresMouseEvents = true
            window.orderBack(nil)
            defer { window.orderOut(nil) }
            try await Task.sleep(for: .milliseconds(100))
            try await click(window, at: NSPoint(x: 312, y: 37))
            XCTAssertNil(ws.sheet)
            XCTAssertTrue(ws.log.entries.isEmpty)
            XCTAssertNil(try FileID.read(ws.recovery.root.path))
        }
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "notes" }))
        ws.confirmNewCopies = true
        for approve in [false, true] {
            ws.copySelection()
            let prompt = try XCTUnwrap(ws.copyPrompt)
            let sheet = SyncPromptView(prompt: prompt).environment(ws).frame(height: 420, alignment: .bottom)
            try await withView(sheet, size: NSSize(width: 576, height: 420)) { view in
                let window = try XCTUnwrap(view.window)
                window.alphaValue = 0
                window.ignoresMouseEvents = true
                window.orderBack(nil)
                defer { window.orderOut(nil) }
                try await Task.sleep(for: .milliseconds(100))
                try await click(window, at: NSPoint(x: 34, y: 37))
                XCTAssertTrue(ws.confirmNewCopies)
                try await click(window, at: NSPoint(x: approve ? 510 : 410, y: 37))
                try await waitFor { !ws.isWorking && ws.right.isReady }
                XCTAssertNil(ws.sheet)
                XCTAssertEqual(ws.confirmNewCopies, !approve)
                XCTAssertEqual(FileManager.default.fileExists(atPath: ws.right.path + "/notes"), approve)
                XCTAssertEqual(ws.transferResult?.verified == true, approve)
            }
        }
    }

    func testReviewAppliesInOneClickUnlessItDeletes() async throws {
        for (replacing, deleting) in [(false, false), (true, false), (false, true)] {
            let ws = try await fixtures()
            defer { ws.stop() }
            let src = ws.left.path + "/folder", dst = ws.right.path + "/folder"
            let fm = FileManager.default
            try createFolder(src)
            try write(src + "/same", "unchanged")
            try fm.copyItem(atPath: src, toPath: dst)
            try fm.setAttributes([.posixPermissions: 0o700], ofItemAtPath: src)
            try fm.setAttributes([.posixPermissions: 0o750], ofItemAtPath: dst)
            if replacing { try write(ws.right.path + "/notes", "previous contents") }
            if deleting { try write(dst + "/extra") }
            ws.deleteExtras = deleting
            let original = try FileID.read(dst + "/same")
            ws.left.refresh()
            ws.right.refresh()
            try await waitFor { ws.canPreview }
            for item in ws.left.items where item.name == "folder" || (replacing && item.name == "notes") {
                ws.left.toggle(item)
            }
            ws.preview()
            try await waitFor { !ws.isWorking }
            let review = try XCTUnwrap(ws.review, ws.error ?? "")
            XCTAssertEqual(review.summary.counts["Metadata"], 1)
            XCTAssertEqual(review.summary.changes, replacing || deleting ? 2 : 1)
            XCTAssertFalse(review.permits(WhiskConsent()))
            try await withView(WhiskReviewSheet(review: review).environment(ws),
                               size: NSSize(width: 840, height: 680)) { view in
                let window = try XCTUnwrap(view.window)
                window.alphaValue = 0
                window.ignoresMouseEvents = true
                window.orderBack(nil)
                defer { window.orderOut(nil) }
                let table = try XCTUnwrap(view.firstControl(NSTableView.self))
                let segments = view.firstControl(NSSegmentedControl.self)
                XCTAssertEqual(segments == nil, !replacing && !deleting, "One kind of change needs no choice")
                if let picker = segments {
                    picker.selectedSegment = try XCTUnwrap((0..<picker.segmentCount).first { picker.label(forSegment: $0) == "Details 1" })
                    XCTAssertTrue(picker.sendAction(picker.action, to: picker.target))
                }
                try await waitFor { table.numberOfRows == 1 }
                try await click(window, at: NSPoint(x: 774, y: 37))
                try await waitFor { !ws.isWorking && ws.right.isReady }
                if deleting {
                    XCTAssertEqual(ws.review?.id, review.id)
                    XCTAssertNil(ws.transferResult)
                    XCTAssertTrue(fm.fileExists(atPath: dst + "/extra"))
                    ws.dismissSheet(id: review.id)
                } else {
                    XCTAssertNil(ws.sheet?.id)
                    XCTAssertEqual(ws.transferResult?.verified, true, ws.error ?? ws.status)
                }
                if replacing {
                    XCTAssertEqual(try String(contentsOfFile: ws.right.path + "/notes", encoding: .utf8),
                                   try String(contentsOfFile: ws.left.path + "/notes", encoding: .utf8))
                }
                XCTAssertEqual(try fm.attributesOfItem(atPath: dst)[.posixPermissions] as? Int, deleting ? 0o750 : 0o700)
                XCTAssertEqual(try FileID.read(dst + "/same"), original)
                XCTAssertEqual(try String(contentsOfFile: dst + "/same", encoding: .utf8), "unchanged")
            }
        }
    }

    func testReviewCountsAndFilterLeaveApprovedScopeIntact() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        try FileManager.default.removeItem(atPath: ws.right.path + "/report")
        try write(ws.right.path + "/report", "previous")
        try write(ws.right.path + "/old")
        ws.right.refresh()
        try await waitFor { ws.canPreview }
        ws.deleteExtras = true
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.summary.deletions, 1)
        let content = WhiskReviewSheet(review: review).environment(ws)
        try await withView(content, size: NSSize(width: 840, height: 680)) { view in
            let picker = try XCTUnwrap(view.firstControl(NSSegmentedControl.self))
            let table = try XCTUnwrap(view.firstControl(NSTableView.self))
            XCTAssertNotNil(view.firstControl(NSTextField.self))
            XCTAssertEqual(table.numberOfRows, 3)
            XCTAssertEqual((0..<picker.segmentCount).compactMap(picker.label(forSegment:)),
                           ["All 3", "Delete 1", "Replace 1", "New 1"])
            picker.selectedSegment = 1
            XCTAssertTrue(picker.sendAction(picker.action, to: picker.target))
            try await waitFor { table.numberOfRows == 1 }
            XCTAssertEqual(ws.review?.id, review.id)
            XCTAssertEqual(ws.review?.summary.changes, 3)
            XCTAssertEqual(ws.review?.summary.deletions, 1)
            XCTAssertFalse(review.permits(WhiskConsent(quiescent: true)))
            XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/old"))
        }
        ws.dismissSheet(id: review.id)
    }

    func testExtrasCheckboxUpdatesTheOpenSheetAndConfirmsOnlyTheFullCount() async throws {
        struct Live: View {
            let ws: Workspace
            var body: some View { if let review = ws.review { WhiskReviewSheet(review: review).environment(ws) } }
        }
        for nested in [false, true] {
            let ws = try await fixtures()
            defer { ws.stop() }
            let src = ws.left.path + "/folder", dst = ws.right.path + "/folder"
            try createFolder(src)
            try createFolder(dst)
            try write(src + "/new")
            if nested { try createFolder(dst + "/old") }
            try write(dst + (nested ? "/old/child" : "/old"))
            ws.left.refresh()
            ws.right.refresh()
            try await waitFor { ws.canPreview }
            ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "folder" }))
            ws.preview()
            try await waitFor { !ws.isWorking }
            let kept = try XCTUnwrap(ws.review, ws.error ?? "")
            try await withView(Live(ws: ws), size: NSSize(width: 840, height: 680)) { view in
                let window = try XCTUnwrap(view.window)
                window.alphaValue = 0
                window.ignoresMouseEvents = true
                window.orderBack(nil)
                defer { window.orderOut(nil) }
                try await Task.sleep(for: .milliseconds(100))
                let checkbox = NSPoint(x: 34, y: 96)
                try await click(window, at: checkbox)
                try await waitFor { !ws.isWorking && ws.review?.id != kept.id }
                try await Task.sleep(for: .milliseconds(100))
                XCTAssertFalse(ws.deleteExtras)
                XCTAssertEqual(ws.review?.summary.deletions, nested ? 2 : 1)
                try await click(window, at: NSPoint(x: 764, y: 37))
                if nested {
                    XCTAssertFalse(ws.isWorking, "A larger count needs its own confirmation")
                    XCTAssertTrue(FileManager.default.fileExists(atPath: dst + "/old/child"))
                    try await click(window, at: checkbox)
                    try await Task.sleep(for: .milliseconds(100))
                    try await click(window, at: NSPoint(x: 764, y: 37))
                }
                try await waitFor { !ws.isWorking && ws.right.isReady && ws.sheet == nil }
                XCTAssertEqual(ws.transferResult?.verified, true, ws.error ?? ws.status)
                XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: dst), ["new"])
            }
        }
    }

    func testInterruptionSheetRequiresSeparateConfirmation() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "notes" }))
        ws.verifyContents = true
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let fm = FileManager.default
        let root = ws.recovery.root.path
        let complete = try XCTUnwrap(fm.contentsOfDirectory(atPath: root).first { $0.hasPrefix(".whisk-complete-") })
        let pending = root + "/.whisk-transaction"
        try fm.moveItem(atPath: root + "/" + complete, toPath: pending)
        ws.inspectLastJob()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.interruption, ws.error ?? ws.status)
        XCTAssertTrue(review.canAcknowledge)
        let sheet = InterruptionSheet(review: review).environment(ws).frame(height: 510, alignment: .bottom)
        try await withView(sheet, size: NSSize(width: 600, height: 510)) { view in
            let window = try XCTUnwrap(view.window)
            window.alphaValue = 0
            window.ignoresMouseEvents = true
            window.orderBack(nil)
            defer { window.orderOut(nil) }
            try await Task.sleep(for: .milliseconds(100))
            let button = NSPoint(x: 484, y: 37)
            try await click(window, at: button)
            XCTAssertEqual(ws.interruption?.id, review.id)
            try await click(window, at: NSPoint(x: 34, y: 109))
            XCTAssertTrue(fm.fileExists(atPath: pending))
            try await click(window, at: button)
            try await waitFor { !ws.isWorking && ws.interruption == nil }
        }
        XCTAssertNil(ws.error)
        XCTAssertFalse(fm.fileExists(atPath: pending))
        XCTAssertTrue(fm.fileExists(atPath: root + "/.whisk-interrupted-" + review.record.id))
        XCTAssertNil(ws.transferResult)
    }

    func testInspectByIDRequiresValidInputAndOpensASeparateReview() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "notes" }))
        ws.verifyContents = true
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let root = ws.recovery.root.path, fm = FileManager.default
        let complete = try XCTUnwrap(fm.contentsOfDirectory(atPath: root).first { $0.hasPrefix(".whisk-complete-") })
        let id = String(complete.suffix(32))
        let pending = root + "/.whisk-transaction"
        try fm.moveItem(atPath: root + "/" + complete, toPath: pending)
        ws.requestInspection()
        let prompt = try XCTUnwrap(ws.inspectionPrompt)
        let sheet = InspectionSheet(prompt: prompt).environment(ws).frame(height: 340, alignment: .bottom)
        try await withView(sheet, size: NSSize(width: 500, height: 340)) { view in
            let window = try XCTUnwrap(view.window)
            window.alphaValue = 0
            window.ignoresMouseEvents = true
            window.orderBack(nil)
            defer { window.orderOut(nil) }
            try await Task.sleep(for: .milliseconds(100))
            let inspect = NSPoint(x: 434, y: 37)
            try await click(window, at: inspect)
            XCTAssertEqual(ws.inspectionPrompt?.id, prompt.id)
            let field = try XCTUnwrap(view.firstControl(NSTextField.self))
            field.stringValue = "  " + id.uppercased() + "  "
            NotificationCenter.default.post(name: NSControl.textDidChangeNotification, object: field)
            try await Task.sleep(for: .milliseconds(60))
            try await click(window, at: inspect)
            try await waitFor { ws.inspectionPrompt == nil && !ws.isWorking }
        }
        XCTAssertNil(ws.error)
        XCTAssertEqual(ws.interruption?.record.id, id)
        XCTAssertTrue(try XCTUnwrap(ws.interruption).canAcknowledge)
        ws.dismissSheet(id: try XCTUnwrap(ws.interruption).id)
        XCTAssertTrue(fm.fileExists(atPath: pending))
    }

    func testMatchingItemsReportWithoutAWindow() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        let item = try XCTUnwrap(ws.left.items.first { $0.name == "notes" })
        try FileManager.default.copyItem(atPath: item.path, toPath: ws.right.path + "/notes")
        ws.left.toggle(item)
        ws.preview()
        try await waitFor { !ws.isWorking }
        XCTAssertNil(ws.sheet)
        let result = try XCTUnwrap(ws.transferResult, ws.error ?? ws.status)
        XCTAssertEqual(result.title, "Everything matches")
        XCTAssertEqual(result.detail, "1 item is already the same")
        XCTAssertFalse(result.needsAttention)
        XCTAssertEqual(ws.status, result.title)
    }

    func testNativeSheetShowsConflictsAndBlocksAllWrites() async throws {
        for deleting in [false, true] {
            try await checkConflictSheet(deleting: deleting)
        }
    }

    private func checkConflictSheet(deleting: Bool) async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        ws.deleteExtras = deleting
        ws.left.selectAll()
        ws.preview()
        try await waitFor { !ws.isWorking }
        let review = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertEqual(review.summary.conflicts, 1)
        XCTAssertEqual(review.summary.deletions, 0, "Children of a conflicting directory must never become extras")
        XCTAssertEqual(review.firstPage.map(\.action), ["Add", "Conflict"])
        let visible = WhiskReviewSheet(review: review).environment(ws)
        try await withView(visible, size: NSSize(width: 820, height: 650)) { view in
            let picker = try XCTUnwrap(view.firstControl(NSSegmentedControl.self))
            let table = try XCTUnwrap(view.firstControl(NSTableView.self))
            let labels = (0..<picker.segmentCount).compactMap(picker.label(forSegment:))
            XCTAssertEqual(table.numberOfRows, review.summary.rows)
            XCTAssertEqual(labels, ["All 2", "Conflict 1", "New 1"])
            picker.selectedSegment = 1
            XCTAssertTrue(picker.sendAction(picker.action, to: picker.target))
            try await waitFor { table.numberOfRows == 1 }
            XCTAssertEqual(ws.review?.id, review.id)
            XCTAssertEqual(try String(contentsOfFile: ws.left.path + "/report", encoding: .utf8), "new contents")
        }
        ws.apply(review, consent: WhiskConsent(quiescent: true))
        XCTAssertFalse(ws.isWorking)
        XCTAssertEqual(ws.review?.id, review.id)
        XCTAssertNil(ws.error)
        XCTAssertEqual(ws.right.items.map(\.name), ["report"])
        XCTAssertTrue(FileManager.default.fileExists(atPath: ws.right.path + "/report/old"))
        XCTAssertNil(try FileID.read(ws.recovery.root.path))
        ws.skipConflicts(review)
        try await waitFor { !ws.isWorking }
        let reduced = try XCTUnwrap(ws.review, ws.error ?? "")
        XCTAssertNotEqual(reduced.id, review.id)
        let remaining = WhiskReviewSheet(review: reduced).environment(ws)
        try await withView(remaining, size: NSSize(width: 820, height: 650)) { view in
            let picker = try XCTUnwrap(view.firstControl(NSSegmentedControl.self))
            let table = try XCTUnwrap(view.firstControl(NSTableView.self))
            XCTAssertEqual((0..<picker.segmentCount).compactMap(picker.label(forSegment:)),
                           ["All 2", "New 1", "Skip 1"])
            XCTAssertEqual(table.numberOfRows, 2)
            XCTAssertFalse(reduced.permits(WhiskConsent()))
            XCTAssertTrue(reduced.permits(WhiskConsent(skippedConflicts: 1)))
        }
        ws.dismissSheet(id: reduced.id)
        XCTAssertNil(try FileID.read(ws.recovery.root.path))
    }

    func testAppearancePickerUsesTheSelectedPreferenceDomain() async throws {
        let ws = try await fixtures()
        defer { ws.stop() }
        let key = "PairSyncSettings.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: key))
        defer { defaults.removePersistentDomain(forName: key) }
        let settings = SettingsSheet().environment(ws).defaultAppStorage(defaults)
        try await withView(settings, size: NSSize(width: 490, height: 580)) { view in
            let picker = try XCTUnwrap(view.firstControl(NSSegmentedControl.self))
            XCTAssertEqual(picker.segmentCount, AppTheme.allCases.count)
            for (i, theme) in AppTheme.allCases.enumerated().reversed() {
                picker.selectedSegment = i
                XCTAssertTrue(picker.sendAction(picker.action, to: picker.target))
                try await waitFor { defaults.string(forKey: "appTheme") == theme.rawValue }
            }
        }
    }

    func testStreamingLogDisplaysNewLinesAndClears() async throws {
        let log = TransferLog()
        try await withView(LogPanel(log: log), size: NSSize(width: 920, height: 190)) { view in
            let scroll = try XCTUnwrap(view.firstControl(NSScrollView.self))
            let document = try XCTUnwrap(scroll.documentView)
            log.append((1...120).map { "Update  file-\($0)" }, isError: false)
            log.append("A transfer warning", isError: true)
            try await waitFor { document.frame.height > scroll.bounds.height }
            // The last line is followed by eight points of vertical padding.
            try await waitFor { scroll.documentVisibleRect.maxY >= document.bounds.maxY - 9 }
            log.clear()
            try await waitFor { document.frame.height <= scroll.bounds.height }
        }
    }

    func testLogFollowsTheFinalBatchAfterHistoryRollsOver() async throws {
        let log = TransferLog()
        try await withView(LogPanel(log: log), size: NSSize(width: 920, height: 190)) { view in
            let table = try XCTUnwrap(view.firstControl(NSTableView.self))
            let scroll = try XCTUnwrap(table.enclosingScrollView)
            log.append((1...10_000).map { "Add  file-\($0)" }, isError: false)
            try await waitFor { table.numberOfRows == 10_000 }
            log.append("After rollover")
            log.append("Done")
            try await waitFor {
                table.numberOfRows == 9_002 && table.rows(in: scroll.documentVisibleRect).upperBound == 9_002
            }
            let last = try XCTUnwrap(table.view(atColumn: 0, row: table.numberOfRows - 1,
                                                makeIfNecessary: true) as? NSTextField)
            XCTAssertTrue(last.stringValue.hasSuffix("Done"))
            XCTAssertTrue(last.isSelectable)
            XCTAssertGreaterThan(last.bounds.width, 600)
            XCTAssertEqual(log.omitted, 1_000)
            XCTAssertEqual(log.entries.last?.message, "Done")
            log.append("Another batch")
            log.clear()
            try await waitFor { table.numberOfRows == 0 }
            log.append("Fresh start")
            try await waitFor { table.numberOfRows == 1 }
            XCTAssertEqual(log.entries.first?.message, "Fresh start")
            XCTAssertEqual(log.omitted, 0)
        }
    }

    func testLogStaysAtTheLineBeingReadUntilScrollingBackToBottom() async throws {
        let log = TransferLog()
        try await withView(LogPanel(log: log), size: NSSize(width: 920, height: 190)) { view in
            let table = try XCTUnwrap(view.firstControl(NSTableView.self))
            let scroll = try XCTUnwrap(table.enclosingScrollView)
            log.append((1...200).map { "Add  file-\($0)" }, isError: false)
            try await waitFor { table.rows(in: scroll.documentVisibleRect).upperBound == 200 }

            @MainActor func scrollTo(_ y: CGFloat) {
                scroll.contentView.scroll(to: NSPoint(x: 0, y: y))
                scroll.reflectScrolledClipView(scroll.contentView)
                NotificationCenter.default.post(name: NSScrollView.didLiveScrollNotification, object: scroll)
                NotificationCenter.default.post(name: NSScrollView.didEndLiveScrollNotification, object: scroll)
            }
            scrollTo(440)
            let reading = scroll.documentVisibleRect.minY
            log.append("New activity")
            try await waitFor { table.numberOfRows == 201 }
            XCTAssertEqual(scroll.documentVisibleRect.minY, reading, accuracy: 1)
            scrollTo(table.bounds.height)
            log.append("Back at the bottom")
            try await waitFor { table.rows(in: scroll.documentVisibleRect).upperBound == 202 }
            let longPath = "Update  " + String(repeating: "Photos/", count: 80) + "Mountain.png"
            log.append(longPath)
            try await waitFor { table.rows(in: scroll.documentVisibleRect).upperBound == 203 }
            let label = try XCTUnwrap(table.view(atColumn: 0, row: 202, makeIfNecessary: true) as? NSTextField)
            XCTAssertEqual(table.rect(ofRow: 202).height, table.rect(ofRow: 201).height)
            XCTAssertLessThanOrEqual(table.rect(ofRow: 202).maxY, scroll.documentVisibleRect.maxY + 1)
            XCTAssertEqual(label.toolTip, longPath)
            XCTAssertTrue(label.stringValue.hasSuffix(longPath))
            XCTAssertTrue(label.isSelectable)
        }
    }
}

private extension NSView {
    func firstControl<T: NSView>(_ type: T.Type) -> T? {
        if let match = self as? T { return match }
        for view in subviews {
            if let match = view.firstControl(type) { return match }
        }
        return nil
    }
}
