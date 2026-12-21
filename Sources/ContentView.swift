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
    private var reviewID: UUID? { workspace.review?.id }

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
        .onChange(of: workspace.copyPrompt?.id) {
            if workspace.copyPrompt != nil { returnFocus = .action }
        }
        .onChange(of: workspace.folderPrompt?.id) {
            if workspace.folderPrompt != nil { returnFocus = .action }
        }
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
        .onChange(of: workspace.filePreview?.id) {
            if let preview = workspace.filePreview { returnFocus = .files(preview.side) }
        }
        .onChange(of: reviewID) {
            if reviewID != nil { returnFocus = .action }
        }
        .onChange(of: workspace.interruption?.id) {
            if workspace.interruption != nil { returnFocus = focus ?? .action }
        }
        .onChange(of: workspace.inspectionPrompt?.id) {
            if workspace.inspectionPrompt != nil { returnFocus = focus ?? .action }
        }
        .onChange(of: workspace.deletion?.id) {
            if let deletion = workspace.deletion { returnFocus = .files(deletion.side) }
        }
        .onChange(of: workspace.activity) {
            if !workspace.isWorking && reviewID == nil && workspace.interruption == nil { returnFocus = nil }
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
            .sheet(item: Binding(get: { workspace.filePreview }, set: { _ in workspace.dismissFilePreview() }),
                   onDismiss: restoreFocus) { request in
                FilePreviewSheet(request: request)
            }
            .sheet(item: Binding(get: { workspace.copyPrompt }, set: { _ in workspace.dismissCopyPrompt() }),
                   onDismiss: restoreFocus) { prompt in
                CopyPromptView(prompt: prompt)
            }
            .sheet(item: Binding(get: { workspace.folderPrompt }, set: { _ in workspace.dismissFolderPrompt() }),
                   onDismiss: restoreFocus) { prompt in
                FolderPromptView(prompt: prompt)
            }
            .sheet(item: Binding(get: { workspace.review }, set: { _ in workspace.dismissReview() }),
                   onDismiss: restoreFocus) { review in
                WhiskReviewSheet(review: review)
            }
            .sheet(item: Binding(get: { workspace.inspectionPrompt }, set: { _ in workspace.dismissInspection() }),
                   onDismiss: restoreFocus) { prompt in
                InspectionSheet(prompt: prompt)
            }
            .sheet(item: Binding(get: { workspace.interruption }, set: { _ in workspace.dismissInterruption() }),
                   onDismiss: restoreFocus) { review in
                InterruptionSheet(review: review)
            }
            .sheet(item: Binding(get: { workspace.deletion }, set: { _ in workspace.dismissDeletion() }),
                   onDismiss: restoreFocus) { deletion in
                DeleteSheet(request: deletion)
            }
            .alert("PairSync", isPresented: Binding(get: { workspace.error != nil }, set: { _ in workspace.error = nil })) {
                Button("OK") {}
            } message: {
                Text(workspace.error ?? "")
            }
    }

    private func restoreFocus() {
        // The folder prompt can lead directly to a review on the same button.
        guard !workspace.isWorking, reviewID == nil else { return }
        if !workspace.locked { focus = returnFocus }
        returnFocus = nil
    }

    private var statusBar: some View {
        HStack(spacing: 14) {
            if workspace.isWorking {
                ProgressView().controlSize(.small).accessibilityHidden(true)
                if let target = workspace.transferTarget {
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
            } else if let pane = [workspace.left, workspace.right].first(where: { $0.loadError != nil }) {
                Image(systemName: "exclamationmark.triangle").foregroundStyle(Ink.caution)
                Text(pane.hasPreviousListing
                     ? "Couldn’t open \(pane.endpoint.folderName). \(pane.folderName) is still open."
                     : "Couldn’t open \(pane.endpoint.folderName).")
                    .lineLimit(1).truncationMode(.middle)
                    .help(pane.loadError ?? "")
                Button("Retry", action: pane.refresh)
                    .accessibilityIdentifier("navigation.retry")
                    .buttonStyle(ToolStyle(tint: Ink.link))
                if pane.hasPreviousListing {
                    Button("Back", action: pane.returnToListing).buttonStyle(ToolStyle(tint: Ink.link))
                }
                Spacer()
            } else if let pane = [workspace.left, workspace.right].first(where: \.showsLoadingIndicator) {
                Text("Opening \(pane.endpoint.folderName)…")
                    .lineLimit(1).truncationMode(.middle)
                    .accessibilityIdentifier("navigation.opening")
                if pane.hasPreviousListing {
                    Button("Cancel", action: pane.returnToListing)
                        .keyboardShortcut(.cancelAction)
                        .buttonStyle(ToolStyle(tint: Ink.link))
                }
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
