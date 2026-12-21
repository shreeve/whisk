import SwiftUI

/// The action row keeps its height through planning, transfer and verification.
/// Only the copying phase has a byte count. Never invent progress for a scan.
struct TransferBar: View {
    @Environment(Workspace.self) private var workspace

    private var activity: Activity { workspace.activity }
    private var target: String { (workspace.transferTarget ?? workspace.destination.displayedEndpoint).folderName }

    private var title: String {
        return switch activity {
        case .planning, .previewing: "Comparing files"
        case .transferring:
            if workspace.transferProgress?.phase == .publishing { "Publishing changes" }
            else if workspace.transferProgress?.phase == .verifying { "Checking the destination" }
            else if workspace.updatingExisting { "Updating existing files" }
            else if workspace.transferBytes == 0 { "Applying changes" }
            else { "Copying new files" }
        default: activity.rawValue
        }
    }

    private var detail: String {
        return switch activity {
        case .transferring: ""
        case .planning: "Checking for deletions and type replacements."
        case .previewing: workspace.checksum ? "Comparing file contents." : "Checking for differences."
        case .stopping: "Waiting for the current operation to stop."
        case .inspecting, .inspectingJob, .acknowledging, .deleting, .idle: ""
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
                        if let progress = workspace.transferProgress, progress.phase == .publishing {
                            Text("\(progress.published.formatted()) of \(progress.entries.formatted()) published")
                                .monospacedDigit()
                        } else if let progress = workspace.transferProgress, progress.phase == .staging, progress.bytes > 0 {
                            Text("\(progress.processed.formattedFileSize) of \(progress.bytes.formattedFileSize)")
                                .monospacedDigit()
                                .help("\(progress.processed.exactFileSize) of \(progress.bytes.exactFileSize)")
                                .accessibilityIdentifier("transfer.bytes")
                        } else if let bytes = workspace.transferBytes, bytes > 0 {
                            Text("\(bytes.formattedFileSize) total")
                                .monospacedDigit()
                                .layoutPriority(1)
                                .help(bytes.exactFileSize)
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
                if let engine = workspace.transferEngine, activity == .transferring {
                    Label(engine.rawValue, systemImage: "bolt.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Ink.link)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Ink.accent.opacity(0.10), in: Capsule())
                        .fixedSize()
                        .accessibilityIdentifier("transfer.engine")
                }
                ProgressView(value: activity == .transferring ? workspace.transferProgress?.fraction : nil)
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
    let total: Int
    let job: WhiskJob?
    @State private var showing = false

    var body: some View {
        if !paths.isEmpty {
            Button(total == 1 ? "1 item skipped" : "\(total.formatted()) items skipped") {
                showing = true
            }
            .buttonStyle(.link)
            .accessibilityIdentifier("result.skippedItems")
            .popover(isPresented: $showing) {
                SkippedItemsList(paths: paths, total: total, job: job)
            }
        }
    }
}

private struct SkippedItemsList: View {
    let paths: [SkippedItem]
    let total: Int
    let job: WhiskJob?
    @State private var offset = 0
    @State private var page: [SkippedItem]?
    @State private var failure: String?

    var body: some View {
        let limit = WhiskReview.pageSize
        VStack(alignment: .leading, spacing: 10) {
            Text("Skipped items").font(.headline)
            if total > paths.count {
                HStack {
                    Button("Previous") { offset -= limit }.disabled(offset == 0)
                    Spacer()
                    Text("\(offset + 1)–\(min(offset + limit, total)) of \(total)")
                    Spacer()
                    Button("Next") { offset += limit }.disabled(offset + limit >= total)
                }
                .controlFocus()
            }
            if let failure {
                Text(failure).foregroundStyle(Ink.danger)
            } else if let rows = total == paths.count ? paths : page {
                ScrollView {
                    Text(verbatim: rows.map(\.description).joined(separator: "\n"))
                        .textSelection(.enabled)
                        .frame(maxWidth: .infinity, alignment: .leading)
                }
                .id(offset)
                .frame(maxHeight: 260)
            } else {
                ProgressView().controlSize(.small)
            }
        }
        .frame(width: 380, alignment: .leading)
        .padding()
        .task(id: offset) { [offset] in
            guard total > paths.count else { return }
            page = nil
            failure = nil
            do {
                guard let rows = try await job?.skippedPage(offset: offset, limit: limit),
                      rows.count == min(limit, total - offset) else {
                    throw UserError("Inspect the job again to read the skipped items.")
                }
                if !Task.isCancelled { page = rows }
            } catch {
                if !Task.isCancelled { failure = error.localizedDescription }
            }
        }
    }
}

struct TransferResultBar: View {
    @Environment(Workspace.self) private var workspace
    let result: TransferResult

    var body: some View {
        HStack(spacing: 14) {
            SheetIcon(symbol: result.verified ? "checkmark.circle" : "exclamationmark.triangle",
                      tone: result.verified ? .success : .warning, size: 42)
            VStack(alignment: .leading, spacing: 5) {
                HStack {
                    Text(result.title)
                        .font(.system(size: 15, weight: .semibold))
                        .accessibilityIdentifier("result.title")
                    SkippedItemsButton(paths: result.skippedItems, total: result.skippedCount, job: result.skippedJob)
                }
                Text(result.detail)
                    .font(.system(size: 13))
                    .foregroundStyle(Ink.secondary)
                    .lineLimit(workspace.browserSize == .small ? 1 : 2).truncationMode(.middle)
                    .help([result.destination.label.displayPath, result.bytes?.exactFileSize].compactMap { $0 }.joined(separator: " · "))
                    .accessibilityIdentifier("result.detail")
            }
            Spacer(minLength: 8)
            if result.destination.host == nil && result.verified {
                Button(action: workspace.showRecoveryFiles) {
                    Label("Show Recovery Files", systemImage: "folder")
                }
                .buttonStyle(ActionStyle(.secondary))
                .accessibilityIdentifier("result.recovery")
            } else {
                Button("Inspect Last Job", action: workspace.inspectLastJob)
                    .buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("result.inspect")
            }
            if !result.verified {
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
