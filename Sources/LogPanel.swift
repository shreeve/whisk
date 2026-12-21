import SwiftUI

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
