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

    var duration: String {
        elapsed < 1 ? "Under a second" : Duration.seconds(elapsed)
            .formatted(.units(allowed: [.hours, .minutes, .seconds], width: .abbreviated, maximumUnitCount: 2))
    }
    var verified: Bool { receipt?.complete == true }
    var bytes: Int64? { receipt?.publishedBytes }
    var skippedItems: [SkippedItem] { receipt?.skipped ?? [] }
    var skippedCount: Int { receipt?.skippedCount ?? 0 }
    var title: String {
        if unpublished { return "Destination unchanged" }
        guard let receipt, receipt.complete else { return "Check the destination" }
        if matched { return reviewed?.extras ?? 0 > 0 ? "Nothing to update" : "Everything matches" }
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
            return (receipt.published == 1 ? "1 item" : "\(count) items") +
                " copied to \(destination.folderName)  ·  \(receipt.publishedBytes.formattedFileSize)"
        }
        let changed = receipt.published == 1 ? "1 item changed" : "\(count) items changed"
        // Items withdrawn during the job make the reviewed counts too high.
        let outcome = reviewed.flatMap { $0.changes == receipt.published ? $0.outcome : nil } ?? changed
        return receipt.publishedBytes > 0 ? "\(prefix)  ·  \(outcome)" : outcome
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

/// The one bar at the bottom of the window. It keeps its height while idle,
/// working, and finished, so the file lists never move.
struct ActionBar: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        HStack(spacing: 14) {
            if workspace.isWorking {
                WorkingStatus()
            } else {
                IdleStatus()
                Spacer(minLength: 0)
                SyncOptions().disabled(workspace.locked)
            }
            Button { workspace.log.isVisible.toggle() } label: {
                Label("Log", systemImage: workspace.log.isVisible ? "chevron.down" : "chevron.up").padding(.horizontal, 8)
            }
            .buttonStyle(ToolStyle())
            .help(workspace.log.isVisible ? "Hide the log" : "Show the log")
            .accessibilityLabel(workspace.log.isVisible ? "Hide Log" : "Show Log")
            .accessibilityIdentifier("toggleLog")
        }
        .font(.system(size: workspace.browserSize.points(12, 12, 13)))
        .foregroundStyle(Ink.secondary)
        .padding(.leading, 24).padding(.trailing, 16)
        .frame(height: workspace.browserSize.actionHeight)
        .background(ChromeBar())
        .overlay(alignment: .top) { Hairline() }
    }
}

/// Two lines of text: what is happening, then the numbers.
private struct StatusText<Accessory: View>: View {
    @Environment(Workspace.self) private var workspace
    let title: String
    let detail: String
    let identifier: String
    @ViewBuilder var accessory: Accessory

    var body: some View {
        VStack(alignment: .leading, spacing: 3) {
            HStack(spacing: 8) {
                Text(title)
                    .font(.system(size: workspace.browserSize.points(13, 14, 14), weight: .semibold))
                    .foregroundStyle(Ink.text)
                    .accessibilityIdentifier("\(identifier).title")
                accessory.fixedSize()
            }
            if !detail.isEmpty {
                Text(detail).monospacedDigit().help(detail).accessibilityIdentifier("\(identifier).detail")
            }
        }
        .lineLimit(1).truncationMode(.middle)
    }
}

private struct WorkingStatus: View {
    @Environment(Workspace.self) private var workspace

    private var activity: Activity { workspace.activity }
    private var streamingCopy: Bool { workspace.transfer?.summary.streaming == true }

    private var title: String {
        switch activity {
        case .preparingCopy, .planning, .previewing: return "Checking \(workspace.sourceSummary)"
        case .transferring:
            let folder = workspace.transfer?.plan.destination.folderName ?? "the destination"
            return "\(workspace.transfer?.intent == .copy ? "Copying" : "Syncing") to \(folder)"
        default: return activity.rawValue
        }
    }

    private var detail: String {
        guard activity != .stopping, let progress = workspace.transferProgress else {
            return activity == .stopping ? "Finishing the current file" : ""
        }
        let items = progress.entries == 1 ? "1 item" : "\(progress.entries.formatted()) items"
        guard activity == .transferring else {
            guard let folder = progress.waiting else { return "\(items) checked" }
            return "Waiting for \(folder.isEmpty ? workspace.source.endpoint.folderName : folder.displayPath)"
        }
        let data = progress.bytes == 0 ? "" :
            "\(progress.processed.formattedFileSize) of \(progress.bytes.formattedFileSize)"
        let done = "\(progress.published.formatted()) of \(items)"
        let parts: [String] = switch progress.phase {
        case .preparing: [workspace.transfer?.intent == .copy ? "\(items) found" : "\(items) checked"]
        case .syncing: [done, data]
        case .streaming: [progress.processed.formattedFileSize, items]
        case .staging: [streamingCopy ? items : "", data]
        case .publishing: [streamingCopy ? items : done, "Finishing"]
        case .verifying: ["Finishing"]
        }
        return (parts + [workspace.transferRate ?? ""]).filter { !$0.isEmpty }.joined(separator: "  ·  ")
    }

    var body: some View {
        GeometryReader { bounds in
            HStack(spacing: 18) {
                StatusText(title: title, detail: detail, identifier: "transfer") {}
                    .frame(width: bounds.size.width * 0.44, alignment: .leading)
                let fraction = activity == .transferring ? workspace.transferProgress?.displayFraction(
                    streamingCopy: streamingCopy, reviewed: workspace.transfer?.summary.rows ?? 0) : nil
                ProgressView(value: fraction)
                    .tint(Ink.accent)
                    .progressViewStyle(.linear)
                    .accessibilityLabel(title)
                    // A moving bar can keep its last frame when it gains a value. Start a new one.
                    .id(fraction == nil)
                Text(workspace.started, style: .timer)
                    .monospacedDigit()
                    .frame(minWidth: 34, alignment: .trailing)
                    .accessibilityLabel("Elapsed time")
                if activity.canCancel {
                    Button("Cancel", action: workspace.cancel)
                        .buttonStyle(ActionStyle(.secondary, height: 32))
                        .keyboardShortcut(.cancelAction)
                        .accessibilityIdentifier("cancelTransfer")
                }
            }
            .frame(height: bounds.size.height)
        }
    }
}

/// The last result, or whatever needs attention in the panes.
private struct IdleStatus: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        let panes = [workspace.left, workspace.right]
        if let pane = panes.first(where: \.showsLoadingIndicator) {
            line("Opening \(pane.endpoint.folderName)…").accessibilityIdentifier("navigation.opening")
            if pane.hasPreviousListing && pane.endpoint != pane.displayedEndpoint {
                Button("Cancel", action: pane.returnToListing)
                    .keyboardShortcut(.cancelAction)
                    .buttonStyle(ToolStyle(tint: Ink.link))
            }
        } else if let pane = panes.first(where: { $0.navigationNotice != nil && $0.isReady }), let notice = pane.navigationNotice {
            line(notice.message)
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
        } else if let failure = panes.compactMap(\.loadError).first {
            line(failure.message)
        } else if let result = workspace.transferResult {
            finished(result)
        } else {
            if workspace.statusNeedsAttention { icon("exclamationmark.triangle.fill", Ink.caution) }
            line(workspace.status).accessibilityIdentifier("status")
        }
    }

    private func line(_ text: String) -> some View { Text(text).lineLimit(1).truncationMode(.middle) }

    private func icon(_ symbol: String, _ color: Color) -> some View {
        Image(systemName: symbol).font(.system(size: 20)).foregroundStyle(color).accessibilityHidden(true)
    }

    @ViewBuilder private func finished(_ result: TransferResult) -> some View {
        if result.needsAttention { icon("exclamationmark.triangle.fill", Ink.caution) }
        else { icon("checkmark.circle.fill", Ink.positive) }
        StatusText(title: result.skippedItems.isEmpty ? result.title : result.title.replacing(" with skips", with: ""), detail: result.detail + "  ·  " + result.duration, identifier: "result") {
            SkippedItemsButton(paths: result.skippedItems, total: result.skippedCount, job: result.skippedJob)
        }
        .help([result.destination.label.displayPath, result.bytes?.exactFileSize].compactMap { $0 }.joined(separator: " · "))
        if result.destination.host == nil && result.verified {
            Button { NSWorkspace.shared.open(URL(fileURLWithPath: result.destination.dir, isDirectory: true)) } label: {
                Image(systemName: "folder").font(.system(size: 15))
            }
            .buttonStyle(ToolStyle(tint: Ink.link))
            .disabled(workspace.locked)
            .help("Show in Finder")
            .accessibilityLabel("Show in Finder")
            .accessibilityIdentifier("result.finder")
        } else if !result.unpublished && !result.verified {
            Button("Inspect Last Job", action: workspace.inspectLastJob)
                .buttonStyle(ActionStyle(.secondary, height: 32))
                .disabled(workspace.locked)
                .accessibilityIdentifier("result.inspect")
        }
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
            .buttonStyle(.plain)
            .foregroundStyle(Ink.link)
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
            append("Skipped because of conflicts: \(receipt.skippedConflicts.formatted())", isError: true)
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
                    Text("\(log.omitted) earlier lines not shown").foregroundStyle(.secondary)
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
