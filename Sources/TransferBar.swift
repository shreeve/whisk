import SwiftUI

/// The action row keeps its height through planning, transfer and verification.
/// Only the copying phase has a byte count. Never invent progress for a scan.
struct TransferBar: View {
    @Environment(Workspace.self) private var workspace

    private var activity: Activity { workspace.activity }
    private var target: String { (workspace.transferTarget ?? workspace.destination.displayedEndpoint).folderName }

    private var title: String {
        if let scan = workspace.scanProgress { return scan.phase }
        return switch activity {
        case .planning, .previewing: "Comparing files"
        case .transferring:
            if workspace.updatingExisting { "Updating existing files" }
            else if let rate = workspace.progress?.stagingRate { "Copying new files  ·  \(rate)" }
            else if workspace.progress?.total == 0 && workspace.transferEngine == .rsync { "Applying changes" }
            else { "Copying new files" }
        case .restoring: "Restoring \(target)"
        case .finishing: "Finalizing changes"
        default: activity.rawValue
        }
    }

    private var detail: String {
        if let scan = workspace.scanProgress { return scan.path ?? "" }
        return switch activity {
        case .saving: "Saving affected destination items on this Mac."
        case .transferring, .restoring: workspace.progress?.item ?? ""
        case .finishing: "Checking the transfer and preparing Undo."
        case .planning: "Checking for deletions and type replacements."
        case .previewing: workspace.checksum ? "Comparing files by checksum." : "Checking for differences."
        case .stopping: "Waiting for the current operation to stop."
        case .inspecting, .deleting, .idle: ""
        }
    }

    var body: some View {
        GeometryReader { bounds in
            HStack(spacing: 30) {
                VStack(alignment: .leading, spacing: 7) {
                    Text(title)
                        .font(.system(size: 15, weight: .semibold))
                        .accessibilityIdentifier("activity")
                    HStack(spacing: 7) {
                        if let scan = workspace.scanProgress {
                            Text(scan.label).monospacedDigit().layoutPriority(1)
                                .accessibilityIdentifier("scan.progress")
                        } else if let progress = workspace.progress, progress.total > 0 || progress.completed != nil {
                            Text(progress.label)
                                .monospacedDigit()
                                .layoutPriority(1)
                                .help(progress.completed?.exactFileSize ?? progress.total.exactFileSize)
                                .accessibilityIdentifier("transfer.bytes")
                        }
                        if !detail.isEmpty {
                            Text(detail).help(detail).accessibilityIdentifier("transfer.detail")
                        }
                    }
                    .foregroundStyle(Ink.secondary)
                    .font(.system(size: 13))
                }
                .lineLimit(1).truncationMode(.middle)
                .frame(width: bounds.size.width * 0.38, alignment: .leading)
                if let engine = workspace.transferEngine, activity == .transferring || activity == .restoring {
                    Label(engine.rawValue, systemImage: engine == .whisk ? "bolt.fill" : "arrow.left.arrow.right")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Ink.link)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Ink.accent.opacity(0.10), in: Capsule())
                        .fixedSize()
                        .accessibilityIdentifier("transfer.engine")
                }
                ProgressView(value: workspace.scanProgress?.fraction ?? workspace.progress?.fraction)
                    .tint(Ink.accent)
                    .progressViewStyle(.linear)
                    .accessibilityLabel(title)
                if activity.canCancel {
                    Button { workspace.cancel() } label: {
                        Label("Cancel", systemImage: "xmark")
                    }
                    .buttonStyle(ActionStyle(.secondary))
                    .keyboardShortcut(.cancelAction)
                    .accessibilityIdentifier("cancelTransfer")
                }
            }
            .padding(.horizontal, 24)
            .frame(height: workspace.browserSize.actionHeight)
        }
        .frame(height: workspace.browserSize.actionHeight)
        .background(ChromeBar())
        .overlay(alignment: .top) { Hairline() }
    }
}

struct SkippedItemsButton: View {
    let paths: [SkippedItem]
    @State private var showing = false

    var body: some View {
        if !paths.isEmpty {
            Button(paths.count == 1 ? "1 item skipped" : "\(paths.count.formatted()) items skipped") {
                showing = true
            }
            .buttonStyle(.link)
            .accessibilityIdentifier("result.skippedItems")
            .popover(isPresented: $showing) {
                VStack(alignment: .leading, spacing: 10) {
                    Text("Skipped special files").font(.headline)
                    ScrollView {
                        Text(verbatim: paths.map(\.description).joined(separator: "\n"))
                            .textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .frame(maxHeight: 260)
                }
                .frame(width: 380, alignment: .leading)
                .padding()
            }
        }
    }
}

struct TransferResultBar: View {
    @Environment(Workspace.self) private var workspace
    let result: TransferResult
    let focus: WorkspaceFocusBinding

    var body: some View {
        HStack(spacing: 14) {
            SheetIcon(symbol: result.verified ? "checkmark.circle" : "exclamationmark.triangle",
                      tone: result.verified ? .success : .warning, size: 42)
            VStack(alignment: .leading, spacing: 5) {
                HStack {
                    Text(result.title)
                        .font(.system(size: 15, weight: .semibold))
                        .accessibilityIdentifier("result.title")
                    SkippedItemsButton(paths: result.skippedItems)
                }
                Text(result.detail)
                    .font(.system(size: 13))
                    .foregroundStyle(Ink.secondary)
                    .lineLimit(workspace.browserSize == .small ? 1 : 2).truncationMode(.middle)
                    .help([result.destination.label.displayPath, result.bytes?.exactFileSize].compactMap { $0 }.joined(separator: " · "))
                    .accessibilityIdentifier("result.detail")
            }
            Spacer(minLength: 8)
            Button(action: workspace.showRecoveryFiles) {
                Label("Show Recovery Files", systemImage: "folder")
            }
            .buttonStyle(ActionStyle(.secondary))
            .accessibilityIdentifier("result.recovery")
            if result.verified && !result.undo && workspace.hasUndo {
                Button(action: workspace.undoLastSync) {
                    Label("Undo Last Sync…", systemImage: "arrow.uturn.backward")
                }
                .focused(focus, equals: .undo)
                .buttonStyle(ActionStyle())
                .help("Preview the changes needed to undo the last sync")
                .accessibilityIdentifier("undo")
            } else if !result.verified && !result.undo {
                Button { workspace.preview() } label: {
                    Label("Preview Again", systemImage: "arrow.clockwise")
                }
                .buttonStyle(ActionStyle())
                .accessibilityIdentifier("result.preview")
                .disabled(!workspace.canPreview)
            }
            Button(action: workspace.dismissTransferResult) {
                Image(systemName: "xmark").fontWeight(.medium)
            }
            .buttonStyle(ToolStyle(height: 28))
            .accessibilityIdentifier("result.close")
            .accessibilityLabel("Return to sync controls")
            .help("Return to sync controls")
        }
        .padding(.horizontal, 24)
        .frame(height: workspace.browserSize.actionHeight)
        .background(ChromeBar())
        .overlay(alignment: .top) { Hairline() }
        .disabled(workspace.locked)
    }
}
