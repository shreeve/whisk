import SwiftUI

/// Search the escaped names people actually see. A newer keystroke cancels
/// the previous pass without touching the immutable plan being reviewed.
struct PreviewFilter: Equatable, Sendable {
    var kind: FileChange.Kind?
    var search = ""
    var isActive: Bool { kind != nil || !search.isEmpty }

    func matching(_ changes: [FileChange]) async throws -> [FileChange] {
        try changes.filter { change in
            try Task.checkCancellation()
            return (kind == nil || kind == change.kind) &&
                   (search.isEmpty || change.displayPath.localizedCaseInsensitiveContains(search))
        }
    }
}

struct PreviewSheet: View {
    @Environment(Workspace.self) private var workspace
    let review: Review
    @State private var filter = PreviewFilter()
    @State private var results: (filter: PreviewFilter, changes: [FileChange])?
    @State private var deleteExtras = false
    @State private var showSelection = false
    @FocusState private var searching: Bool
    @AccessibilityFocusState private var readingTitle: Bool

    private var preview: SyncPreview { review.preview }
    private var plan: SyncPlan { preview.plan }

    private var changes: [FileChange] {
        filter.isActive ? results?.changes ?? preview.changes : preview.changes
    }
    private var pending: Bool { filter.isActive && results?.filter != filter }
    private var effective: SyncPreview { review.selected(deleteExtras: deleteExtras) }
    private var count: Int { effective.changes.count }
    private var changeCount: String { count == 1 ? "1 change" : "\(count.formatted()) changes" }
    private var destructive: Bool { effective.hasDestructiveChanges || plan.isUndo }

    var body: some View {
        Group {
            if preview.changes.isEmpty {
                noChanges
            } else {
                VStack(spacing: 0) {
                    header
                    endpoints
                    filterBar
                    changeList
                    notice
                    footer
                }
                .frame(minWidth: 690, idealWidth: 844, maxWidth: .infinity,
                       minHeight: 530, idealHeight: min(725, 456 + CGFloat(preview.changes.count) * 33), maxHeight: .infinity)
            }
        }
        .foregroundStyle(Ink.text)
        .background(Ink.canvas)
        .task {
            if !preview.changes.isEmpty { searching = true }
            await Task.yield()
            if !Task.isCancelled { readingTitle = true }
        }
        .onKeyPress(keys: ["f"]) { press in
            guard press.modifiers == .command, !preview.changes.isEmpty else { return .ignored }
            searching = true
            return .handled
        }
        .onExitCommand { workspace.dismissReview() }
    }

    private var noChanges: some View {
        VStack(spacing: 15) {
            SheetIcon(symbol: "checkmark.circle", tone: .success, size: 60)
            Text("No changes needed")
                .font(.system(size: 22, weight: .semibold))
                .accessibilityIdentifier("review.title")
                .accessibilityLabel(summary)
                .accessibilityFocused($readingTitle)
            Text("\(plan.scope.label)  ·  \(plan.source.folderName) → \(plan.destination.folderName)")
                .font(.system(size: 15)).lineLimit(2).truncationMode(.middle)
            Text(plan.checksum ? "Compared by checksum." : "Compared by size and modification time.")
                .foregroundStyle(Ink.secondary)
            SkippedItemsButton(paths: preview.skippedItems)
            Button("Done") { workspace.dismissReview() }
                .keyboardShortcut(.defaultAction)
                .accessibilityIdentifier("review.cancel")
                .buttonStyle(ActionStyle())
                .padding(.top, 10)
        }
        .multilineTextAlignment(.center)
        .padding(32)
        .frame(width: 526)
    }

    private var header: some View {
        HStack(spacing: 14) {
            SheetIcon(symbol: plan.isUndo ? "arrow.uturn.backward" : "arrow.left.arrow.right",
                      tone: destructive ? .warning : .neutral, size: 42)
            VStack(alignment: .leading, spacing: 5) {
                Text(title)
                    .font(.system(size: 21, weight: .semibold))
                    .accessibilityLabel(summary)
                    .accessibilityAddTraits(.isHeader)
                    .accessibilityIdentifier("review.title")
                    .accessibilityFocused($readingTitle)
                HStack(spacing: 6) {
                    Text(preview.transferSummary)
                        .accessibilityIdentifier("review.size")
                        .help("\(preview.transferBytes.exactFileSize) of file contents. Sparse files may use less disk space. Compression and reuse of existing data can reduce network traffic. Excludes recovery copies.")
                    Text("·  \(changeCount)")
                }
                .font(.system(size: 13)).foregroundStyle(Ink.secondary)
            }
            Spacer()
            scope
        }
        .padding(.horizontal, 26)
        .frame(height: 87)
        .background(ChromeBar())
        .overlay(alignment: .bottom) { Hairline() }
    }

    private var title: String {
        if plan.isUndo { return "Undo Last Sync" }
        if review.intent == .syncNow { return "Review required" }
        return "Sync preview"
    }

    private var applyScope: String {
        if count == 0 { return "No changes will apply." }
        return count == 1 ? "One change will apply." : "All \(count.formatted()) changes will apply."
    }

    private var risk: String {
        if effective.hasDestructiveChanges {
            var effects = [String]()
            if effective.deletions > 0 {
                effects.append(effective.deletions == 1 ? "1 deletion" : "\(effective.deletions.formatted()) deletions")
            }
            if preview.replacements > 0 {
                effects.append(preview.replacements == 1 ? "1 type replacement" : "\(preview.replacements.formatted()) type replacements")
            }
            return "\(effects.joined(separator: " and ")) in \(plan.destination.folderName). These changes bypass the Trash."
        }
        if plan.isUndo { return "Restore saved items from the last successful sync." }
        if count == 0 { return "No changes needed unless you delete extra items." }
        return "Other items stay in \(plan.destination.folderName)."
    }

    private var summary: String {
        let heading = plan.isUndo ? title : "\(title). \(plan.direction.label)"
        let counts = FileChange.Kind.allCases.compactMap { kind in
            effective.counts[kind].map { "\(kind.rawValue) \($0.formatted())" }
        }
        if counts.isEmpty && review.extras == 0 { return "\(heading). No changes needed." }
        return "\(heading). \(plan.scope.label). \(preview.transferSummary). \(counts.joined(separator: ", ")). \(risk)"
    }

    private var actionTitle: String {
        if plan.isUndo { return "Undo Sync" }
        if deleteExtras && review.extras > 0 {
            let items = review.extras == 1 ? "1 item" : "\(review.extras.formatted()) items"
            return count == review.extras ? "Delete \(items)" : "Sync & delete \(items)"
        }
        if preview.replacements > 0 { return count == 1 ? "Replace Item" : "Sync & Replace" }
        return "Sync"
    }

    @ViewBuilder private var scope: some View {
        if case .selection(let names) = plan.scope {
            Button { showSelection.toggle() } label: {
                Label(plan.scope.label, systemImage: "square.3.layers.3d").padding(.horizontal, 16)
            }
            .buttonStyle(ToolStyle(tint: Ink.text, height: 34, raised: true))
            .accessibilityIdentifier("review.selection")
            .popover(isPresented: $showSelection) {
                VStack(alignment: .leading, spacing: 10) {
                    Text("Selected in \(plan.source.folderName)").fontWeight(.semibold).lineLimit(2)
                    Hairline()
                    ScrollView {
                        LazyVStack(alignment: .leading, spacing: 0) {
                            ForEach(names, id: \.self) { name in
                                Text(name.displayPath).lineLimit(1).truncationMode(.middle)
                                    .textSelection(.enabled).help(name.displayPath)
                                    .frame(maxWidth: .infinity, minHeight: 30, alignment: .leading)
                            }
                        }
                    }
                    .frame(height: min(240, CGFloat(names.count) * 30))
                }
                .padding(16)
                .frame(width: 310)
            }
        } else if let point = review.undo {
            Label(point.created.formatted(date: .abbreviated, time: .shortened), systemImage: "clock.arrow.circlepath")
                .foregroundStyle(Ink.secondary)
        } else {
            Label(plan.scope.label, systemImage: "folder")
                .padding(.horizontal, 16).frame(height: 34).raisedCapsule()
        }
    }

    private var endpoints: some View {
        let forward = plan.isUndo || plan.direction == .leftToRight
        return HStack(spacing: 26) {
            endpoint(source: forward)
            Image(systemName: forward ? "arrow.right" : "arrow.left")
                .font(.system(size: 19, weight: .semibold))
                .foregroundStyle(Ink.link)
                .accessibilityLabel(forward ? "Left to right" : "Right to left")
            endpoint(source: !forward)
        }
        .padding(.horizontal, 26)
        .frame(height: 70)
        .overlay(alignment: .bottom) { Hairline().padding(.horizontal, 26) }
    }

    private func endpoint(source: Bool) -> some View {
        let endpoint = source ? plan.source : plan.destination
        let role = plan.isUndo ? (source ? "Recovery" : "Restore to") : (source ? "From" : "To")
        return HStack(spacing: 12) {
            FileIcon(size: 36)
            VStack(alignment: .leading, spacing: 4) {
                Text("\(role) · \(endpoint.machine.displayPath)")
                    .font(.system(size: 12, weight: .semibold)).foregroundStyle(Ink.secondary)
                Text(endpoint.dir.displayPath).font(.system(size: 14, weight: .semibold))
                    .textSelection(.enabled)
            }
            .lineLimit(1).truncationMode(.middle)
            .accessibilityElement(children: .ignore)
            .accessibilityIdentifier(source ? "review.from" : "review.to")
            .accessibilityLabel("\(role) \(endpoint.label.displayPath)")
            .help(endpoint.label.displayPath)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var filterBar: some View {
        HStack(spacing: 14) {
            Picker("Show changes", selection: $filter.kind) {
                Text("All \(preview.changes.count)").tag(nil as FileChange.Kind?)
                ForEach(FileChange.Kind.allCases, id: \.self) { kind in
                    if let total = preview.counts[kind] {
                        let name = kind == .delete && review.extras > 0
                            ? (review.extras == total ? "Extras" : "Removals") : kind.rawValue
                        Text("\(name) \(total)").tag(Optional(kind))
                    }
                }
            }
            .pickerStyle(.segmented).labelsHidden()
            .controlFocus(radius: 16)
            .accessibilityIdentifier("review.kinds")
            Spacer(minLength: 0)
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass")
                TextField("Filter paths", text: $filter.search)
                    .textFieldStyle(.plain)
                    .focused($searching)
                    .accessibilityLabel("Filter paths")
                    .accessibilityHint("Only filters this view. \(applyScope)")
                    .accessibilityIdentifier("review.filter")
                if filter.isActive {
                    Text(pending ? "Filtering…" : "\(changes.count.formatted()) shown")
                        .font(.system(size: 12).monospacedDigit())
                        .accessibilityIdentifier("review.matches")
                } else {
                    Text("⌘F").font(.caption).accessibilityHidden(true)
                }
            }
            .lineLimit(1)
            .padding(.horizontal, 12)
            .frame(minWidth: 146, idealWidth: 216, maxWidth: 216, minHeight: 32)
            .foregroundStyle(Ink.secondary)
            .background(Ink.surface, in: .capsule)
            .overlay { Capsule(style: .circular).strokeBorder(Ink.edge) }
            .overlay { FocusOutline(active: searching, radius: 16, inset: 0) }
        }
        .padding(.horizontal, 26)
        .frame(height: 58)
    }

    private var changeList: some View {
        let visible = changes
        return List(visible.indices, id: \.self) { index in
            let change = visible[index]
            let keeping = change.kind == .delete && !effective.paths.removed.contains(change.name)
            ChangeRow(change: change, keeping: keeping, undo: plan.isUndo, alternate: !index.isMultiple(of: 2))
                .listRowInsets(EdgeInsets())
                .listRowSeparator(.hidden)
                .listRowBackground(Color.clear)
        }
        .environment(\.defaultMinListRowHeight, 33)
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .padding(.horizontal, 24)
        .controlFocus()
        .accessibilityIdentifier("review.changes")
        .accessibilityHidden(pending)
        .overlay {
            if visible.isEmpty && !pending { Text("No matching paths").foregroundStyle(Ink.secondary) }
        }
        .transaction { $0.animation = nil }
        .task(id: filter) { [filter] in
            guard filter.isActive else { results = nil; return }
            guard let matches = try? await filter.matching(preview.changes), !Task.isCancelled else { return }
            results = (filter, matches)
        }
    }

    private var notice: some View {
        VStack(alignment: .leading, spacing: 10) {
            if review.extras > 0 {
                let extras = review.extras == 1 ? "1 extra item" : "\(review.extras.formatted()) extra items"
                Toggle("Delete \(extras) in \(plan.destination.folderName)", isOn: $deleteExtras)
                    .toggleStyle(.checkbox).controlFocus()
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(deleteExtras ? Ink.danger : Ink.text)
                    .lineLimit(1).truncationMode(.middle)
                    .accessibilityIdentifier("review.deleteExtras")
                    .accessibilityHint("Changes Keep rows to Delete within this scope only. \(risk)")
            }
            details
        }
        .padding(.horizontal, 26)
        .padding(.vertical, 14)
    }

    private var details: some View {
        let danger = effective.hasDestructiveChanges
        return HStack(alignment: .top, spacing: 10) {
            Image(systemName: danger ? "exclamationmark.triangle" : "info.circle")
                .foregroundStyle(danger ? Ink.danger : Ink.link).frame(width: 18)
            VStack(alignment: .leading, spacing: 5) {
                Text(risk).fontWeight(.semibold).foregroundStyle(danger ? Ink.danger : Ink.text)
                    .lineLimit(1).truncationMode(.middle).help(risk)
                    .accessibilityIdentifier("review.warning")
                if plan.isUndo {
                    Text("Restore saved files and remove additions from that sync. Other paths stay in place.")
                } else {
                    if preview.replacements > 0 {
                        Text("Replacing a folder removes its contents. Check each replacement before continuing.")
                    }
                    let scope = plan.scope == .folder ? "Includes hidden files." : "Includes hidden contents of selected folders."
                    Text(scope + " Matching files can be overwritten.")
                        .lineLimit(2)
                }
                Text("Affected items are saved on this Mac first." + (plan.checksum ? " Files are compared by checksum." : " Files are compared by size and modification time."))
                    .help(workspace.recovery.root.path)
                if !plan.source.isLocal || !plan.destination.isLocal {
                    Text("Check that the folders don’t overlap on shared storage.")
                }
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .font(.system(size: 13))
        .foregroundStyle(Ink.secondary)
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var footer: some View {
        SheetFooter {
            if filter.isActive {
                Text("\(applyScope) Filters only change this view.")
                    .foregroundStyle(destructive ? Ink.danger : Ink.secondary)
                    .fontWeight(.medium)
                    .accessibilityIdentifier("review.scopeNotice")
            } else {
                Text("No changes made yet").foregroundStyle(Ink.secondary)
            }
            Spacer()
            Button("Cancel") { workspace.dismissReview() }
                .keyboardShortcut(.cancelAction)
                .buttonStyle(ActionStyle(.secondary))
                .accessibilityIdentifier("review.cancel")
            Button(role: destructive ? .destructive : nil) {
                workspace.apply(review, deleteExtras: deleteExtras)
            } label: {
                Text(actionTitle).lineLimit(1).minimumScaleFactor(0.75).frame(width: 186)
            }
            .buttonStyle(ActionStyle(destructive ? .destructive : .primary))
            .disabled(count == 0)
            .accessibilityIdentifier("review.apply")
            .accessibilityLabel("\(actionTitle). \(applyScope) \(risk)")
        }
    }
}

private struct ChangeRow: View {
    let change: FileChange
    let keeping: Bool
    let undo: Bool
    let alternate: Bool

    private var destructive: Bool { !keeping && (change.kind == .delete || change.kind == .replace) }
    private var label: String {
        if keeping { return "Keep" }
        if undo && change.kind == .delete { return "Remove" }
        if undo && (change.kind == .add || change.kind == .update) { return "Restore" }
        return change.kind.rawValue
    }

    var body: some View {
        HStack(spacing: 10) {
            Label(label, systemImage: keeping ? "minus.circle" : change.kind.symbol)
                .fontWeight(.semibold).foregroundStyle(keeping ? Ink.secondary : change.kind.tint)
                .frame(width: 115, alignment: .leading)
            FileIcon(fileName: change.isDirectory ? nil : change.name, size: 19)
            Text(change.displayPath)
                .lineLimit(1).truncationMode(.middle)
                .help(change.displayPath).textSelection(.enabled)
            Spacer(minLength: 5)
            Text(change.isLink ? "Link" : change.transfersFile ? change.size.formattedFileSize : "—")
                .monospacedDigit()
                .help(change.transfersFile ? change.size.exactFileSize : change.displayPath)
                .foregroundStyle(Ink.secondary)
        }
        .font(.system(size: 13))
        .padding(.horizontal, 12)
        .frame(height: 32)
        .background(destructive ? Ink.riskFill : alternate ? Ink.surface : Ink.canvas, in: .rect(cornerRadius: 7))
        .accessibilityElement(children: .ignore)
        .accessibilityLabel("\(label) \(change.displayPath)")
        .accessibilityValue(change.isLink ? "Link" : change.isDirectory ? "Folder" :
                            change.transfersFile ? change.size.exactFileSize : "File")
        .accessibilityAddTraits(.isStaticText)
    }
}
