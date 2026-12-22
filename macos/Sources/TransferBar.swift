import Observation
import SwiftUI

extension WhiskReceipt {
    static let sourceWarning = "Some source items changed or disappeared."

    func completionTitle(for intent: SyncIntent?) -> String {
        let action = intent?.actionName ?? "Whisk job"
        if sourceChanged { return "\(action) completed • Review source" }
        if skippedConflicts > 0 { return "\(action) completed • Conflicts skipped" }
        return skippedCount > 0 ? "\(action) completed with skips" : "\(action) completed"
    }
}

/// Keep a compact receipt, never the full change list or the recovery lock.
struct TransferResult {
    let intent: SyncIntent
    let destination: SyncEndpoint
    let id: String
    let receipt: WhiskReceipt?
    let receiptElapsed: TimeInterval
    var listingElapsed: TimeInterval?
    var elapsed: TimeInterval { listingElapsed ?? receiptElapsed }
    let skippedJob: WhiskJob?
    let leftRevision: UUID
    let rightRevision: UUID
    var unpublished = false
    var reviewed: WhiskSummary?

    var verified: Bool { receipt?.complete == true }
    var bytes: Int64? { receipt?.publishedBytes }
    var skippedItems: [SkippedItem] { receipt?.skipped ?? [] }
    var skippedCount: Int { receipt?.skippedCount ?? 0 }
    var title: String {
        if unpublished { return "Destination unchanged" }
        guard let receipt, receipt.complete else { return "Check the destination" }
        if matched { return "Everything matches" }
        return receipt.completionTitle(for: intent)
    }
    /// A comparison that found nothing to do.
    var matched: Bool { intent != .copy && receipt?.planned == 0 && reviewed?.changes == 0 }
    var needsAttention: Bool { !verified || receipt?.needsReview == true }
    var detail: String {
        if unpublished { return "Whisk stopped before changing anything. Check the log before trying again." }
        guard let receipt else { return "Whisk stopped. Check the destination and job \(id) in the log." }
        if matched, let reviewed {
            let count = reviewed.counts["Skip", default: 0]
            return [count == 1 ? "1 item is already the same" : "\(count.formatted()) items are already the same",
                    reviewed.extras > 0 ? "\(reviewed.extras.formatted()) extra in \(destination.folderName)" : "",
                    reviewed.skipped > 0 ? "\(reviewed.skipped.formatted()) special items skipped" : ""]
                .filter { !$0.isEmpty }.joined(separator: "  ·  ")
        }
        if receipt.complete && receipt.sourceChanged { return WhiskReceipt.sourceWarning }
        let prefix = "\(receipt.publishedBytes.formattedFileSize) copied to \(destination.folderName)"
        let count = receipt.published.formatted()
        guard receipt.complete && receipt.uncertain == 0 else {
            return "\(prefix)  ·  \(count) items changed  ·  \(receipt.uncertain) need checking"
        }
        if intent == .copy {
            return prefix + (receipt.published == 1 ? "  ·  1 item copied" : "  ·  \(count) items copied")
        }
        // Items withdrawn during the job make the reviewed counts too high.
        if let reviewed, reviewed.changes == receipt.published { return "\(prefix)  ·  \(reviewed.outcome)" }
        return "\(prefix)  ·  " + (receipt.published == 1 ? "1 item changed" : "\(count) items changed")
    }
}

/// Recent logical progress from the workspace's timed snapshots. Include
/// unchanged samples so a stall doesn't leave a stale peak on screen.
struct TransferRate {
    private var samples: [(time: ContinuousClock.Instant, count: Int64)] = []
    private var phase: WhiskProgress.Phase?
    private var total: Int64 = 0

    mutating func sample(_ progress: WhiskProgress, at now: ContinuousClock.Instant) -> String? {
        let streaming = progress.phase == .streaming
        let copying = streaming || progress.phase == .staging || (progress.phase == .syncing && progress.processed < progress.bytes)
        let count = copying ? progress.processed : Int64(progress.published)
        let target = copying ? progress.bytes : Int64(progress.entries)
        guard streaming || (progress.fraction != nil && count < target) else {
            samples.removeAll(keepingCapacity: true)
            return nil
        }
        // A retry can rewind progress, and a withdrawn item changes the total.
        if phase != progress.phase || (!streaming && total != target) || count < (samples.last?.count ?? 0) {
            samples.removeAll(keepingCapacity: true)
            phase = progress.phase
            total = target
        }
        samples.removeAll { now - $0.time > .seconds(2) }
        samples.append((now, count))
        guard count > 0, let first = samples.first, now - first.time >= .milliseconds(250) else { return nil }
        let speed = Double(count - first.count) / ((now - first.time) / .seconds(1))
        if !copying { return "\(Int(speed.rounded()).formatted()) items/s" }
        if speed == 0 { return "0MB/s" }
        if speed < 100_000 { return "<0.1MB/s" }
        if speed < 999_500 { return String(format: "%.1fMB/s", speed / 1_000_000) }
        return Units.scale(speed, unit: "B/s")
    }
}

extension Activity {
    func preparationCount(_ entries: Int) -> String {
        let items = entries == 1 ? "1 item" : "\(entries.formatted()) items"
        return self == .preparingCopy ? "\(items) scanned" : "\(items) checked"
    }
}

/// The action row keeps its height through planning, transfer, and verification.
/// Only the copying phase has a byte count. Never invent progress for a scan.
struct TransferBar: View {
    @Environment(Workspace.self) private var workspace

    private var activity: Activity { workspace.activity }
    private var streamingCopy: Bool { workspace.transfer?.summary.streaming == true }

    private var folder: String { workspace.transfer?.plan.destination.folderName ?? "the destination" }

    private var title: String {
        return switch activity {
        case .preparingCopy: "Scanning source"
        case .planning: "Preparing sync"
        case .previewing: "Checking for changes"
        case .transferring:
            if let transfer = workspace.transfer, transfer.onePass { "\(transfer.intent == .copy ? "Copying" : "Syncing") to \(folder)" }
            else if workspace.transferProgress?.phase == .streaming { "Copying while scanning" }
            else if streamingCopy && workspace.transferProgress?.phase == .staging { "Checking the copy" }
            else if streamingCopy && workspace.transferProgress?.phase == .publishing { "Moving the copy into \(folder)" }
            else if workspace.transferProgress?.phase == .preparing { "Step 1 of 4: Checking for new changes" }
            else if workspace.transferProgress?.phase == .publishing {
                "Step 3 of 4: Updating \(folder)"
            } else if workspace.transferProgress?.phase == .verifying { "Step 4 of 4: Final check" }
            else { "Step 2 of 4: Copying files" }
        default: activity.rawValue
        }
    }

    private var detail: String {
        if let progress = workspace.transferProgress, progress.phase == .preparing, activity != .stopping, workspace.transfer?.onePass != true {
            if activity == .transferring, let rows = workspace.transfer?.summary.rows {
                return "\(progress.entries.formatted()) of \(rows.formatted()) items checked"
            }
            return activity.preparationCount(progress.entries)
        }
        if activity == .transferring, workspace.transferProgress?.phase == .verifying {
            return "All changes are in place. Making sure they are correct."
        }
        return switch activity {
        case .transferring: ""
        case .preparingCopy: "Checking selected items and destination names."
        case .planning: "Checking the transfer plan."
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
                        if let progress = workspace.transferProgress, progress.phase == .streaming {
                            Text("\(progress.processed.formattedFileSize)  ·  \(Activity.preparingCopy.preparationCount(progress.entries))")
                                .monospacedDigit()
                                .help("The copy appears in the destination when it is complete. The total is still being counted.")
                                .accessibilityIdentifier("transfer.bytes")
                        } else if let progress = workspace.transferProgress, progress.phase == .syncing {
                            Text("\(progress.published.formatted()) of \(progress.entries.formatted()) items" + (progress.bytes == 0 ? "" :
                                 "  ·  \(progress.processed.formattedFileSize) of \(progress.bytes.formattedFileSize)"))
                                .monospacedDigit()
                                .accessibilityIdentifier("transfer.bytes")
                        } else if streamingCopy, let progress = workspace.transferProgress, progress.phase != .preparing {
                            let count = progress.entries == 1 ? "1 item" : "\(progress.entries.formatted()) items"
                            Text("\(progress.bytes.formattedFileSize)  ·  \(count)")
                                .monospacedDigit()
                                .help(progress.bytes.exactFileSize)
                                .accessibilityIdentifier("transfer.bytes")
                        } else if let progress = workspace.transferProgress, progress.phase == .publishing {
                            Text("\(progress.published.formatted()) of \(progress.entries.formatted()) items")
                                .monospacedDigit()
                                .help("Moving copied files into place and updating dates and permissions.")
                        } else if let progress = workspace.transferProgress, progress.phase == .staging, progress.bytes > 0 {
                            Text("\(progress.processed.formattedFileSize) of \(progress.bytes.formattedFileSize)")
                                .monospacedDigit()
                                .help("\(progress.processed.exactFileSize) of \(progress.bytes.exactFileSize)")
                                .accessibilityIdentifier("transfer.bytes")
                        } else if workspace.transferProgress?.phase != .preparing, workspace.transferProgress?.phase != .verifying,
                                  let bytes = workspace.transferBytes, bytes > 0 {
                            Text("\(bytes.formattedFileSize) total")
                                .monospacedDigit()
                                .layoutPriority(1)
                                .help(bytes.exactFileSize)
                                .accessibilityIdentifier("transfer.bytes")
                        }
                        if activity == .transferring, let rate = workspace.transferRate {
                            Text("·  \(rate)")
                                .monospacedDigit()
                                .help(workspace.transferProgress?.phase == .publishing
                                      ? "Items placed or updated per second over the last two seconds."
                                      : "File data processed per second over the last two seconds, including clones.")
                                .accessibilityIdentifier("transfer.rate")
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
                if activity == .transferring {
                    Label("Whisk", systemImage: "bolt.fill")
                        .font(.system(size: 12, weight: .semibold))
                        .foregroundStyle(Ink.link)
                        .padding(.horizontal, 10).padding(.vertical, 5)
                        .background(Ink.accent.opacity(0.10), in: Capsule())
                        .fixedSize()
                        .accessibilityIdentifier("transfer.engine")
                }
                let fraction = activity == .transferring ? workspace.transferProgress?.displayFraction(
                    streamingCopy: streamingCopy, reviewed: workspace.transfer?.summary.rows ?? 0) : nil
                ProgressView(value: fraction)
                    .tint(Ink.accent)
                    .progressViewStyle(.linear)
                    .accessibilityLabel(title)
                    // A moving bar can keep its last frame when it gains a value. Start a new one.
                    .id(fraction == nil)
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
            if result.needsAttention {
                SheetIcon(symbol: "exclamationmark.triangle", tone: .warning, size: 42)
            } else if result.skippedCount > 0 {
                SheetIcon(symbol: "info.circle", tone: .neutral, size: 42)
            } else {
                SheetIcon(symbol: "checkmark.circle", tone: .success, size: 42)
            }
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
                Button { NSWorkspace.shared.open(URL(fileURLWithPath: result.destination.dir, isDirectory: true)) } label: {
                    Label("Show in Finder", systemImage: "folder")
                }
                .buttonStyle(ActionStyle(.secondary))
                .accessibilityIdentifier("result.finder")
            } else if !result.unpublished {
                Button("Inspect Last Job", action: workspace.inspectLastJob)
                    .buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("result.inspect")
            }
            if result.needsAttention {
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

// MARK: - Log

struct LogEntry: Identifiable {
    let id = UUID()
    let time: Date
    let message: String
    let isError: Bool
}

/// The live log is bounded independently of the complete, reviewable preview.
@MainActor @Observable
final class TransferLog {
    private static let limit = 10_000
    private(set) var entries: [LogEntry] = []
    private(set) var omitted = 0
    private(set) var skippedReport: (job: WhiskJob, receipt: WhiskReceipt)?
    private let defaults: UserDefaults?
    var isVisible: Bool {
        didSet { defaults?.set(isVisible, forKey: "showLog") }
    }

    init(defaults: UserDefaults? = nil) {
        self.defaults = defaults
        isVisible = defaults?.bool(forKey: "showLog") ?? false
    }

    func append(_ message: String, isError: Bool = false) {
        append([message], isError: isError)
    }

    func append(_ lines: [String], isError: Bool) {
        let time = Date()
        let tail = lines.suffix(Self.limit)
        omitted += lines.count - tail.count
        if entries.count + tail.count > Self.limit {
            let excess = min(entries.count, max(entries.count + tail.count - Self.limit, Self.limit / 10))
            entries.removeFirst(excess)
            omitted += excess
        }
        entries.append(contentsOf: tail.map { LogEntry(time: time, message: $0, isError: isError) })
    }

    func reportSkippedItems(_ receipt: WhiskReceipt, job: WhiskJob) {
        skippedReport = nil
        guard receipt.skippedCount > 0 else { return }
        let missing = receipt.skippedCount - receipt.skipped.count
        if missing > 0 {
            // An interrupted inspection owns its acknowledgment capability
            // only while the consent sheet is open.
            if receipt.complete { skippedReport = (job, receipt) }
            omitted += missing
            append("Showing the last \(receipt.skipped.count) skipped items • \(missing) omitted")
        }
        if receipt.sourceChanged {
            append(WhiskReceipt.sourceWarning + " Review the source before syncing again.", isError: true)
        }
        if receipt.skippedConflicts > 0 {
            append("Skipped due to conflicts: \(receipt.skippedConflicts.formatted())", isError: true)
        }
        append(receipt.skipped.map { "Skipped " + $0.description }, isError: false)
    }

    func clear() {
        entries.removeAll()
        omitted = 0
        skippedReport = nil
    }
}

struct LogPanel: View {
    let log: TransferLog
    @State private var follow = true

    var body: some View {
        VStack(spacing: 0) {
            Divider()
            HStack {
                Label("Sync log", systemImage: "terminal").fontWeight(.medium)
                if log.omitted > 0 {
                    Text("\(log.omitted) lines omitted").foregroundStyle(.secondary)
                }
                Spacer()
                if let report = log.skippedReport {
                    SkippedItemsButton(paths: report.receipt.skipped, total: report.receipt.skippedCount, job: report.job)
                        .id(ObjectIdentifier(report.job))
                }
                Toggle("Follow output", isOn: $follow)
                    .controlFocus()
                    .accessibilityIdentifier("log.follow")
                Button("Clear", action: log.clear).disabled(log.entries.isEmpty)
                    .controlFocus()
                    .accessibilityIdentifier("log.clear")
            }
            .controlSize(.small)
            .font(.callout)
            .padding(.horizontal, 16)
            .padding(.vertical, 6)
            Divider()
            LogTable(log: log, follow: $follow)
                .controlFocus()
        }
    }
}

/// Keep the transfer stream out of SwiftUI's row diffing. Only the visible
/// cells need formatting, even when thousands of older entries roll off.
private struct LogTable: NSViewRepresentable {
    let log: TransferLog
    @Binding var follow: Bool

    func makeCoordinator() -> Coordinator { Coordinator(follow: $follow) }

    func makeNSView(context: Context) -> NSScrollView {
        let table = NSTableView()
        table.focusRingType = .none
        table.headerView = nil
        table.style = .plain
        // Wrapping after a scroll changes the document height a second time,
        // bouncing the viewport back and forth on every long path.
        table.usesAutomaticRowHeights = false
        table.rowHeight = 18
        table.selectionHighlightStyle = .none
        table.addTableColumn(NSTableColumn(identifier: .init("message")))
        table.columnAutoresizingStyle = .lastColumnOnlyAutoresizingStyle
        table.delegate = context.coordinator
        table.dataSource = context.coordinator
        table.setAccessibilityIdentifier("log.entries")
        table.setAccessibilityLabel("Transfer log")
        let scroll = NSScrollView()
        scroll.focusRingType = .none
        scroll.hasVerticalScroller = true
        scroll.documentView = table
        NotificationCenter.default.addObserver(context.coordinator, selector: #selector(Coordinator.scrolled),
                                               name: NSScrollView.didLiveScrollNotification, object: scroll)
        return scroll
    }

    func updateNSView(_ scroll: NSScrollView, context: Context) {
        guard let table = scroll.documentView as? NSTableView else { return }
        context.coordinator.update(log, table: table, following: follow)
    }

    @MainActor final class Coordinator: NSObject, NSTableViewDataSource, NSTableViewDelegate {
        private var rows: [LogEntry] = []
        private let follow: Binding<Bool>
        private var following = true
        private var pending: Task<Void, Never>?

        init(follow: Binding<Bool>) { self.follow = follow }

        @objc func scrolled(_ notification: Notification) {
            guard let scroll = notification.object as? NSScrollView, let table = scroll.documentView else { return }
            let atBottom = scroll.documentVisibleRect.maxY >= table.bounds.maxY - 2
            if follow.wrappedValue != atBottom { follow.wrappedValue = atBottom }
        }

        func update(_ log: TransferLog, table: NSTableView, following: Bool) {
            let resumed = following && !self.following
            self.following = following
            let last = log.entries.last?.id
            if resumed || last == nil || rows.isEmpty {
                pending?.cancel()
                pending = nil
                render(log, table: table)
            } else if last != rows.last?.id, pending == nil {
                // A burst of log entries needs one layout and scroll per
                // batch. Read the latest snapshot when the batch is due.
                pending = Task { [weak self, weak table] in
                    try? await Task.sleep(for: .milliseconds(500))
                    guard !Task.isCancelled, let self, let table else { return }
                    self.pending = nil
                    self.render(log, table: table)
                }
            }
        }

        private func render(_ log: TransferLog, table: NSTableView) {
            let appended = rows.first?.id == log.entries.first?.id
            let visible = table.visibleRect
            let first = table.rows(in: visible).location
            let anchor = !following && !appended && rows.indices.contains(first) ? rows[first].id : nil
            rows = log.entries
            NSAnimationContext.runAnimationGroup { animation in
                animation.duration = 0
                animation.allowsImplicitAnimation = false
                if appended { table.noteNumberOfRowsChanged() }
                else { table.reloadData() }
                if following, let last = rows.indices.last {
                    table.scrollRowToVisible(last)
                } else if let anchor {
                    // Keep the same text in view when the bounded log rolls over.
                    let index = rows.firstIndex(where: { $0.id == anchor }) ?? 0
                    let offset = CGFloat(first - index) * (table.rowHeight + table.intercellSpacing.height)
                    table.scroll(NSPoint(x: 0, y: max(0, visible.minY - offset)))
                }
            }
        }

        func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

        func tableView(_ table: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
            let id = NSUserInterfaceItemIdentifier("line")
            let label = table.makeView(withIdentifier: id, owner: nil) as? NSTextField
                ?? NSTextField(labelWithString: "")
            label.identifier = id
            label.isSelectable = true
            label.lineBreakMode = .byTruncatingMiddle
            label.font = .monospacedSystemFont(ofSize: NSFont.smallSystemFontSize, weight: .regular)
            let entry = rows[row]
            let time = entry.time.formatted(.dateTime.hour().minute().second())
            let line = NSMutableAttributedString(string: time + "  ", attributes: [.foregroundColor: NSColor.secondaryLabelColor])
            line.append(NSAttributedString(string: entry.message, attributes: [
                .foregroundColor: entry.isError ? NSColor.systemRed : NSColor.labelColor
            ]))
            label.attributedStringValue = line
            label.toolTip = entry.message
            return label
        }
    }
}
