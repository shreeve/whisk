import Accessibility
import SwiftUI

enum WorkspaceFocus: Hashable {
    case files(Side), address(Side), action, settings
}

typealias WorkspaceFocusBinding = FocusState<WorkspaceFocus?>.Binding

extension FocusedValues {
    @Entry var paneFocus: WorkspaceFocusBinding?
}

func announce(_ message: String) {
    AccessibilityNotification.Announcement(message).post()
}

struct ContentView: View {
    @Environment(Workspace.self) private var workspace
    @FocusState private var focus: WorkspaceFocus?
    @State private var returnFocus: WorkspaceFocus?
    @State private var checkAfterSettings = false

    @ViewBuilder private var mainWindow: some View {
        VStack(spacing: 0) {
            WindowHeader(focus: $focus)
            HStack(spacing: 0) {
                FileBrowserPane(side: .left, focus: $focus)
                FileBrowserPane(side: .right, focus: $focus)
            }
            .overlay { Ink.line.frame(width: 1).allowsHitTesting(false) }
            .frame(minHeight: 216)
            .disabled(workspace.locked)

            if workspace.isWorking {
                TransferBar()
            } else if let result = workspace.transferResult {
                TransferResultBar(result: result)
            }
            statusBar
            if workspace.log.isVisible {
                LogPanel(log: workspace.log)
                    .frame(minHeight: 96, idealHeight: 184, maxHeight: 184)
                    .layoutPriority(1)
            }
        }
        .foregroundStyle(Ink.text)
        .background(Ink.canvas)
        .frame(minWidth: 920, minHeight: 520)
        .ignoresSafeArea(.container, edges: .top)
        .focusedSceneValue(\.paneFocus, $focus)
        // Keep the former Mirror shortcuts as aliases for the same safe review.
        .onKeyPress(keys: ["f", "F"]) { press in
            guard workspace.canPreview else { return .ignored }
            switch press.modifiers {
            case [.command, .shift]: workspace.preview(direction: .leftToRight)
            case [.command, .option]: workspace.preview(direction: .rightToLeft)
            default: return .ignored
            }
            return .handled
        }
        .onChange(of: workspace.sheet?.id) {
            guard let sheet = workspace.sheet else { return }
            switch sheet {
            case .preview(let file): returnFocus = .files(file.side)
            case .deletion(let request): returnFocus = .files(request.side)
            case .prompt, .review: returnFocus = .action
            case .inspection, .interruption: returnFocus = focus ?? .action
            }
        }
        .onChange(of: workspace.activity) {
            if !workspace.isWorking && workspace.sheet == nil { returnFocus = nil }
            // Announce milestones once, never a stream of filenames.
            switch workspace.activity {
            case .idle where !workspace.locked: announce(workspace.status)
            case .transferring, .stopping: announce(workspace.activity.rawValue)
            default: break
            }
        }
    }

    var body: some View {
        @Bindable var workspace = workspace
        let editor: Side? = workspace.left.editingConnection ? .left : workspace.right.editingConnection ? .right : nil
        mainWindow
            .accessibilityHidden(editor != nil)
            .disabled(editor != nil)
            .overlay {
                if let editor {
                    Color.black.opacity(0.2).ignoresSafeArea()
                    ConnectionEditor(side: editor, focus: $focus)
                }
            }
            .sheet(isPresented: $workspace.showingSettings, onDismiss: {
                focus = .settings
                if checkAfterSettings {
                    checkAfterSettings = false
                    workspace.updates.check()
                }
            }) {
                SettingsSheet(onRequestCheck: { checkAfterSettings = true })
            }
            .sheet(item: activeSheet, onDismiss: restoreFocus) { presented in
                switch presented.sheet {
                case .preview(let file): FilePreviewSheet(request: file)
                case .prompt(let prompt): SyncPromptView(prompt: prompt)
                case .review(let review): WhiskReviewSheet(review: workspace.review ?? review)
                case .inspection(let prompt): InspectionSheet(prompt: prompt)
                case .interruption(let review): InterruptionSheet(review: review)
                case .deletion(let request): DeleteSheet(request: request)
                }
            }
            .alert("Whisk", isPresented: Binding(get: { workspace.error != nil }, set: { _ in workspace.error = nil })) {
                Button("OK") {}
            } message: {
                Text(workspace.error ?? "")
            }
    }

    // A review keeps its presentation while it compares again with other options.
    private struct Presented: Identifiable {
        let sheet: WorkspaceSheet
        var id: UUID {
            if case .review(let review) = sheet { return review.presentation }
            return sheet.id
        }
    }

    private var activeSheet: Binding<Presented?> {
        let id = workspace.sheet?.id
        return Binding(get: { workspace.sheet.map(Presented.init) }, set: { value in
            if value == nil, let id { workspace.dismissSheet(id: id) }
        })
    }

    private func restoreFocus() {
        // The folder prompt can lead directly to a review on the same button.
        guard !workspace.isWorking, workspace.sheet == nil else { return }
        if !workspace.locked { focus = returnFocus }
        returnFocus = nil
    }

    private var statusBar: some View {
        HStack(spacing: 14) {
            if workspace.isWorking {
                ProgressView().controlSize(.small).accessibilityHidden(true)
                if let target = workspace.transfer?.plan.destination {
                    Text("To \(target.folderName)")
                        .lineLimit(1).truncationMode(.middle).help(target.label.displayPath)
                        .accessibilityIdentifier("transfer.step")
                } else {
                    Text(workspace.activity.rawValue)
                }
                Text(workspace.started, style: .timer)
                    .monospacedDigit()
                    .accessibilityLabel("Elapsed time")
                Spacer()
            } else if let pane = [workspace.left, workspace.right].first(where: \.showsLoadingIndicator) {
                Text("Opening \(pane.endpoint.folderName)…")
                    .lineLimit(1).truncationMode(.middle)
                    .accessibilityIdentifier("navigation.opening")
                if pane.hasPreviousListing && pane.endpoint != pane.displayedEndpoint {
                    Button("Cancel", action: pane.returnToListing)
                        .keyboardShortcut(.cancelAction)
                        .buttonStyle(ToolStyle(tint: Ink.link))
                }
                Spacer()
            } else if let pane = [workspace.left, workspace.right].first(where: { $0.navigationNotice != nil && $0.isReady }),
                      let notice = pane.navigationNotice {
                Text(notice.message)
                    .lineLimit(1).truncationMode(.middle)
                    .help(notice.detail)
                    .task(id: notice.id) {
                        do { try await Task.sleep(for: .seconds(6)) } catch { return }
                        pane.dismissNotice(notice.id)
                    }
                Button(notice.accessDenied ? "Choose Folder…" : "Retry") {
                    guard pane.navigationNotice?.id == notice.id, pane.isReady else { return }
                    if notice.accessDenied { pane.chooseFolder(startingAt: notice.folder.dir) }
                    else { pane.open(notice.folder.dir) }
                }
                .disabled(workspace.locked)
                .accessibilityIdentifier(notice.accessDenied ? "navigation.choose" : "navigation.retry")
                .buttonStyle(ToolStyle(tint: Ink.link))
                Spacer()
            } else if let failure = workspace.left.loadError ?? workspace.right.loadError {
                Text(failure.message).lineLimit(1).truncationMode(.middle)
                Spacer()
            } else {
                let attention = workspace.statusNeedsAttention
                Image(systemName: attention ? "exclamationmark.triangle" : "checkmark")
                    .fontWeight(.semibold)
                    .foregroundStyle(attention ? Ink.caution : Ink.positive).accessibilityHidden(true)
                Text(workspace.status).lineLimit(1).accessibilityIdentifier("status")
                if let result = workspace.transferResult {
                    let duration = Duration.seconds(result.elapsed).formatted(.units(allowed: [.hours, .minutes, .seconds],
                                                                                  width: .abbreviated, maximumUnitCount: 2))
                    Text(result.elapsed < 1 ? "·  Under a second" : "·  \(duration)")
                }
                Spacer()
            }
            if !workspace.isWorking {
                SyncOptions().disabled(workspace.locked)
            }
            Button { workspace.log.isVisible.toggle() } label: {
                Label(workspace.log.isVisible ? "Hide Log" : "Show Log", systemImage: "sidebar.right")
                    .padding(.horizontal, 8)
            }
            .accessibilityIdentifier("toggleLog")
        }
        .buttonStyle(ToolStyle())
        .font(.system(size: workspace.browserSize.points(12, 12, 13)))
        .foregroundStyle(Ink.secondary)
        .padding(.horizontal, 25)
        .frame(height: workspace.browserSize.statusHeight)
        .background { ChromeBar() }
        .overlay(alignment: .top) { Hairline() }
    }
}

// MARK: - Toolbar

struct SyncOptions: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        @Bindable var workspace = workspace
        HStack(spacing: 15) {
            Toggle("Quick Mode", isOn: $workspace.quickMode)
                .help("Trust matching sizes and precise modification times where supported. This can miss edits with restored timestamps. Turn off to compare contents.")
                .accessibilityIdentifier("quickMode")
            Toggle("Delete Extras", isOn: $workspace.deleteExtras)
                .foregroundStyle(workspace.deleteExtras ? Ink.danger : Ink.text)
                .help("Review removals within the sync scope. Copy only adds missing items.")
                .accessibilityIdentifier("deleteExtras")
        }
        .toggleStyle(.checkbox)
        .controlFocus()
    }
}

struct WindowHeader: View {
    @Environment(Workspace.self) private var workspace
    @AppStorage("appTheme") private var theme: AppTheme = .system
    let focus: WorkspaceFocusBinding

    private var size: BrowserSize { workspace.browserSize }

    var body: some View {
        HStack(spacing: 10) {
            Image(nsImage: NSApp.applicationIconImage)
                .resizable().interpolation(.high)
                .frame(width: size.points(29, 32, 36), height: size.points(29, 32, 36))
                .accessibilityHidden(true)
            Text("Whisk")
                .font(.system(size: size.points(15, 16, 17), weight: .semibold))
                .foregroundStyle(Ink.text)
            Spacer()
            appearance
            Button { workspace.showingSettings = true } label: {
                Image(systemName: "gearshape").font(.system(size: 17, weight: .medium))
            }
            .buttonStyle(ToolStyle(height: 36, raised: true))
            .accessibilityLabel("Settings")
            .accessibilityIdentifier("settings")
            .help("Settings (⌘,)")
            .focused(focus, equals: .settings)
        }
        .padding(.leading, 98) // Leave the native traffic lights their own space.
        .padding(.trailing, 24)
        .frame(height: size.points(54, 62, 72))
        .background { ChromeBar().gesture(WindowDragGesture()) }
        .overlay(alignment: .bottom) { Hairline() }
        .overlay { SyncControls(focus: focus) }
        .disabled(workspace.locked)
    }

    private var appearance: some View {
        HStack(spacing: 0) {
            Button { workspace.showHidden.toggle() } label: {
                Image(systemName: workspace.showHidden ? "eye" : "eye.slash")
                    .font(.system(size: 15))
            }
            .buttonStyle(ToolStyle(tint: workspace.showHidden ? Ink.link : Ink.secondary, height: 32))
            .accessibilityLabel("Show Hidden Files")
            .accessibilityValue(workspace.showHidden ? "On" : "Off")
            .accessibilityIdentifier("showHidden")
            .help(workspace.showHidden ? "Hide hidden files (⇧⌘.)" : "Show hidden files (⇧⌘.)")
            Menu {
                Picker("Appearance", selection: $theme) {
                    ForEach(AppTheme.allCases, id: \.self) { Text($0.rawValue) }
                }
                .pickerStyle(.inline)
                .labelsHidden()
            } label: {
                Image(systemName: "chevron.down").font(.system(size: 10, weight: .medium))
            }
            .menuStyle(.button).menuIndicator(.hidden)
            .buttonStyle(ToolStyle(height: 30))
            .help("Appearance")
            .accessibilityLabel("Appearance")
            .accessibilityIdentifier("appearance")
        }
        .frame(width: 72, height: 36)
        .raisedCapsule()
    }
}

extension SyncDirection {
    var symbol: String { self == .leftToRight ? "arrow.right" : "arrow.left" }

    var shortcut: String { self == .leftToRight ? "⇧⌘S" : "⌥⌘S" }
}

struct SyncControls: View {
    @Environment(Workspace.self) private var workspace
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.appearsActive) private var active
    @State private var optionDown = false
    let focus: WorkspaceFocusBinding

    private var size: BrowserSize { workspace.browserSize }
    private var direction: SyncDirection { workspace.direction }
    private var destination: FileBrowserViewModel { workspace.destination }
    private var shortLoad: Bool {
        [workspace.left, workspace.right].contains { $0.isLoading } &&
        ![workspace.left, workspace.right].contains { $0.showsLoadingIndicator || $0.loadError != nil }
    }

    var body: some View {
        if workspace.left.displayedEndpoint == workspace.right.displayedEndpoint, destination.remote == nil {
            Button { destination.chooseFolder() } label: {
                Label("Choose Destination…", systemImage: "folder")
            }
            .buttonStyle(ActionStyle(height: min(38, size.buttonHeight)))
            .accessibilityIdentifier("chooseDestination")
            .help("Both panes show the same folder. Choose another folder to start.")
        } else {
            let selection = workspace.selectionSummary
            HStack(spacing: 10) {
                arrow(.rightToLeft)
                previewButton(intent: selection.intent, count: selection.count, quick: optionDown && workspace.canPreview)
                arrow(.leftToRight)
            }
            .environment(\.layoutDirection, .leftToRight)
            .onModifierKeysChanged(mask: .option) { _, modifiers in
                optionDown = active && modifiers.contains(.option)
            }
            .onChange(of: active) { if !active { optionDown = false } }
        }
    }

    private func arrow(_ choice: SyncDirection) -> some View {
        let selected = choice == direction
        let target = choice == .leftToRight ? workspace.right : workspace.left
        return Button { workspace.chooseDirection(choice) } label: {
            Image(systemName: choice.symbol)
                .font(.system(size: 16, weight: selected ? .bold : .medium))
                .frame(width: 36, height: 36)
                .background(selected ? Ink.selection : Color.clear, in: Circle())
        }
        .buttonStyle(ToolStyle(tint: selected ? Ink.link : Ink.secondary, height: 36, raised: true))
        .accessibilityIdentifier(choice.symbol)
        .accessibilityLabel("\(choice.label). To \(target.displayedEndpoint.label.displayPath)")
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help("Set direction to \(target.displayedEndpoint.label.displayPath)")
    }

    private func previewButton(intent: SyncIntent, count: Int, quick: Bool) -> some View {
        let copy = intent == .copy
        let title = intent.actionTitle(count: count, quick: quick || (copy && !workspace.confirmNewCopies))
        let route = "To \(destination.displayedEndpoint.label.displayPath)"
        let hint = copy ? "Option-click skips confirmation. Existing items require review."
            : "Preview Sync \(direction.arrow) (\(direction.shortcut))\n\(SyncIntent.quickHint)"
        func perform(quick: Bool) {
            if copy { workspace.copySelection(skippingConfirmation: quick) }
            else if quick { workspace.syncNow() }
            else { workspace.preview() }
        }
        return Button {
            // A stale modifier must never turn a normal click into an overwrite.
            let event = NSApp.currentEvent
            let mouse = event?.type == .leftMouseDown || event?.type == .leftMouseUp
            perform(quick: mouse && event?.modifierFlags.contains(.option) == true)
        } label: {
            Text(title).minimumScaleFactor(0.8).frame(width: 158)
        }
        .buttonStyle(ActionStyle(quick ? .quick : .primary, height: max(36, size.buttonHeight), preserveColorWhileLoading: shortLoad))
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.1), value: optionDown)
        .accessibilityIdentifier("sync.preview")
        .accessibilityLabel("\(title). \(direction.label). \(route).")
        .accessibilityHint(hint)
        .accessibilityAction(named: copy ? "Copy Now" : "Sync Now") { perform(quick: true) }
        .help("\(route)\n\(hint)")
        .focused(focus, equals: .action)
        .disabled(!workspace.canPreview)
    }
}
