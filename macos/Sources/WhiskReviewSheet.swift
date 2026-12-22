import SwiftUI

extension WhiskRow {
    // The engine's reason describes the content comparison. A content
    // match can still require a change to timestamps or permissions.
    var explanation: String {
        if action == "Metadata" {
            return "Dates or permissions"
        }
        switch reason {
        case "SourceOnly": return ""
        case "DestinationOnly": return "Only at destination"
        case "Occupied": return "Name already in use"
        case "TypeMismatch": return "Different item types"
        case "Excluded": return "Excluded"
        case "Special": return "Special file"
        case "ProtectedChild": return "Contains skipped items"
        case "HardLink": return "Shared files differ"
        case "PrivilegedMode": return "Special permissions"
        case "Directory": return "Matching folder"
        case "LinkEqual": return "Same link target"
        case "LinkMismatch": return "Different link target"
        case "Size": return "Different sizes"
        case "Empty": return "Both empty"
        case "QuickMatch": return "Size and date match"
        case "HeadMismatch", "TailMismatch", "ContentMismatch": return "Contents differ"
        case "ContentEqual": return "Same contents"
        case "SkippedConflict": return "Skipped"
        case "ConflictAlias": return "Linked to a skipped item"
        default: return reason
        }
    }

    var symbol: String {
        switch action {
        case "Add": "plus.circle"
        case "Replace": "arrow.triangle.2.circlepath"
        case "Delete": "minus.circle"
        case "Conflict": "exclamationmark.triangle"
        case "Metadata": "info.circle"
        case "Protect": "lock"
        default: "equal.circle"
        }
    }

    var tint: Color {
        switch action {
        case "Add": Ink.positive
        case "Replace": Ink.link
        case "Delete", "Conflict": Ink.danger
        default: Ink.secondary
        }
    }
}

struct WhiskReviewSheet: View {
    @Environment(Workspace.self) private var workspace
    let review: WhiskReview
    @State private var consent = WhiskConsent()
    @State private var search = ""
    @State private var action = ""
    @State private var offsets = [0]
    @State private var page: [WhiskRow]?
    @State private var next: Int?
    @State private var loading = false
    @State private var showSpinner = false
    @State private var failure: String?
    /// The checkbox position while Whisk compares again.
    @State private var deleting: Bool?
    @FocusState private var searching: Bool

    private var updating: Bool { workspace.isWorking }
    private var plan: SyncPlan { review.plan }
    private var summary: WhiskSummary { review.summary }
    private var changeCount: String {
        summary.changes == 1 ? "1 change" : "\(summary.changes.formatted()) changes"
    }
    private var same: String {
        let count = summary.counts["Skip", default: 0]
        return count > 0 ? "  ·  \(count.formatted()) already the same" : ""
    }
    private var actions: [String] {
        ["Conflict", "Delete", "Replace", "Metadata", "Add", "Protect", "Keep"].filter { summary.counts[$0] != nil }
    }
    private var title: String {
        if summary.skippedConflicts > 0 { return "Remaining changes" }
        return review.intent == .copy ? "Copy preview" : "Sync preview"
    }
    // Only the complete, unreduced plan can offer this combined confirmation.
    private var detailsOnly: Bool {
        summary.conflicts == 0 && summary.skippedConflicts == 0 && summary.deletions == 0 &&
            summary.changes > 0 && summary.counts["Metadata"] == summary.changes
    }
    // Choosing the action accepts responsibility for other writers. The engine
    // still checks each item's identity and stops if one changed.
    private var applyConsent: WhiskConsent {
        var approved = consent
        approved.quiescent = true
        return approved
    }
    private var applyTitle: String {
        if detailsOnly { return "Update Details" }
        if summary.deletions > 0 { return "Sync & Delete \(summary.deletions.formatted())" }
        return review.intent == .copy ? "Copy" : "Sync"
    }
    // A one-pass sync moves past anything that changes. The staged method stops.
    private var quietNotice: String { review.onePass ? "" : " Avoid changing either folder until it finishes." }
    private var warning: String {
        if let failure { return failure }
        if summary.conflicts > 0 {
            return summary.changes == 0 ? "These items can’t be synced. Fix the conflicts and preview again." :
                "Items in conflict can’t be synced. Skip them to continue with the rest."
        }
        if detailsOnly {
            return "Only dates or permissions will change. File contents stay the same.\(quietNotice)"
        }
        if summary.requiresQuiet {
            if summary.deletions == 0 && summary.counts["Replace", default: 0] == 0 {
                return "Only dates or permissions of existing items will change. Their contents stay the same.\(quietNotice)"
            }
            let changes = summary.deletions == 0 ? "Replaced files" : "Replacements and deletions"
            let recount = review.requestedDeletions.map { $0 != summary.deletions } == true && consent.deletions == 0
            return recount ? "The full count is \(summary.deletions.formatted()). Check the list, then confirm. \(changes) do not go to the Trash." :
                "\(changes) do not go to the Trash.\(quietNotice)"
        }
        if summary.skippedConflicts > 0 && summary.changes == 0 { return "No changes remain after skipping conflicts." }
        if summary.changes == 0 && review.extras > 0 {
            let extras = review.extras == 1 ? "1 extra item is" : "\(review.extras.formatted()) extra items are"
            return "Nothing to update. \(extras) only in \(plan.destination.folderName)."
        }
        if summary.changes == 0 { return "Everything matches." }
        return ""
    }

    /// Fit a short list without a large empty area.
    private var height: CGFloat { 400 + 33 * CGFloat(min(max(summary.different, 3), 9)) }
    private var needsConfirmations: Bool {
        !warning.isEmpty || summary.skippedConflicts > 0 || (!plan.checksum && !summary.quickAvailable) ||
            (summary.conflicts == 0 && review.extras > 0 && review.intent != .copy)
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            endpoints
            if summary.different > 0 {
                filters
                rows
                if summary.different > WhiskReview.pageSize { pager }
            } else {
                Spacer(minLength: 0)
            }
            if needsConfirmations { confirmations }
            SheetFooter {
                if updating && showSpinner { ProgressView().controlSize(.small).accessibilityHidden(true) }
                Text(updating && showSpinner ? "Updating preview…" : summary.conflicts == 0 && summary.changes > 0 && (filtered || summary.different > WhiskReview.pageSize) ?
                        "\(changeCount) will apply across all pages and filters." : "")
                    .foregroundStyle(Ink.secondary).accessibilityIdentifier("review.scopeNotice")
                Spacer()
                Button(summary.changes == 0 ? "Close" : "Cancel") { workspace.dismissSheet(id: review.id) }
                    .keyboardShortcut(.cancelAction).buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("review.cancel")
                if summary.changes > 0 && summary.conflicts > 0 {
                    Button("Skip Conflicts…") { workspace.skipConflicts(review) }
                        .buttonStyle(ActionStyle())
                        .disabled(updating || loading || failure != nil)
                        .accessibilityIdentifier("review.skipConflicts")
                } else if summary.changes > 0 {
                    Button(applyTitle) {
                        workspace.apply(review, consent: applyConsent)
                    }
                    .buttonStyle(ActionStyle(summary.deletions > 0 ? .destructive : .primary))
                    .disabled(updating || loading || failure != nil || !review.permits(applyConsent))
                    .accessibilityHint(summary.requiresQuiet ? quietNotice : "")
                    .accessibilityIdentifier("review.apply")
                }
            }
        }
        .foregroundStyle(Ink.text).background(Ink.canvas)
        .frame(minWidth: 740, idealWidth: 840, minHeight: summary.different == 0 ? 340 : min(610, height), idealHeight: height)
        .onAppear {
            searching = true
            begin()
        }
        .onChange(of: review.id) {
            begin()
            announce("\(changeCount). \(warning)")
        }
        .onKeyPress(keys: ["f"]) { press in
            guard press.modifiers == .command else { return .ignored }
            searching = true
            return .handled
        }
        .task(id: query) { await load(query) }
        .task(id: loading || updating) {
            showSpinner = false
            guard loading || updating else { return }
            try? await Task.sleep(for: .milliseconds(125))
            if !Task.isCancelled { showSpinner = true }
        }
        .onExitCommand { workspace.dismissSheet(id: review.id) }
    }

    /// Start from this review. A choice made on the sheet carries over only
    /// if the full count matches the one beside the checkbox.
    private func begin() {
        page = nil
        offsets = [0]
        next = summary.different > WhiskReview.pageSize ? WhiskReview.pageSize : nil
        action = ""
        failure = nil
        deleting = nil
        consent = WhiskConsent(deletions: review.requestedDeletions == summary.deletions ? summary.deletions : 0)
    }

    private var header: some View {
        HStack(spacing: 14) {
            SheetIcon(symbol: review.intent == .copy ? "doc.on.doc" : "arrow.left.arrow.right",
                      tone: summary.deletions > 0 || summary.conflicts > 0 ? .warning : .neutral, size: 42)
            VStack(alignment: .leading, spacing: 5) {
                Text(title)
                    .font(.system(size: 21, weight: .semibold))
                    .accessibilityLabel("\(title) · \(plan.direction.label)")
                    .accessibilityAddTraits(.isHeader)
                    .accessibilityIdentifier("review.title")
                Text("\(summary.bytes.formattedFileSize)  ·  \(changeCount)\(summary.skipped > 0 ? "  ·  \(summary.skipped.formatted()) skipped" : "")\(same)")
                    .font(.system(size: 13)).foregroundStyle(Ink.secondary)
                    .help(summary.bytes.exactFileSize)
                    .accessibilityIdentifier("review.size")
            }
            Spacer()
            Label(plan.scope.label, systemImage: plan.scope == .folder ? "folder" : "square.3.layers.3d")
                .padding(.horizontal, 16).frame(height: 34).raisedCapsule()
        }
        .padding(.horizontal, 26)
        .frame(height: 87)
        .background(ChromeBar())
        .overlay(alignment: .bottom) { Hairline() }
    }

    // Keep the panes in their browser positions. The arrow shows direction.
    private var endpoints: some View {
        let forward = plan.direction == .leftToRight
        return HStack(spacing: 26) {
            endpoint(source: forward)
            Image(systemName: forward ? "arrow.right" : "arrow.left")
                .font(.system(size: 19, weight: .semibold)).foregroundStyle(Ink.link)
                .accessibilityHidden(true)
            endpoint(source: !forward)
        }
        .padding(.horizontal, 26)
        .frame(height: 70)
        .overlay(alignment: .bottom) { Hairline().padding(.horizontal, 26) }
    }

    private func endpoint(source: Bool) -> some View {
        let endpoint = source ? plan.source : plan.destination
        let role = source ? "From" : "To"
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
            .accessibilityLabel("\(role): \(endpoint.label.displayPath)")
            .accessibilityIdentifier(source ? "review.from" : "review.to")
            .help(endpoint.label.displayPath)
        }
        .frame(maxWidth: .infinity, alignment: .leading)
    }

    private var kinds: some View {
        Picker("Show", selection: $action) {
            Text("All \(summary.different.formatted())").tag("")
            ForEach(actions, id: \.self) { Text("\(WhiskRow.label($0)) \(summary.counts[$0, default: 0].formatted())").tag($0) }
        }
        .labelsHidden().controlFocus().accessibilityIdentifier("review.kinds")
    }

    private var filtered: Bool { !action.isEmpty || !search.isEmpty }

    private var filters: some View {
        HStack(spacing: 14) {
            // One kind of change needs no choice.
            if actions.count > 1 {
                ViewThatFits(in: .horizontal) {
                    kinds.pickerStyle(.segmented).fixedSize(horizontal: true, vertical: false)
                    kinds.pickerStyle(.menu)
                }
            }
            Spacer(minLength: 0)
            HStack(spacing: 8) {
                Image(systemName: "magnifyingglass").accessibilityHidden(true)
                TextField("Filter paths", text: $search)
                    .textFieldStyle(.plain).focused($searching)
                    .accessibilityIdentifier("review.filter")
                if filtered {
                    Text(loading ? "Filtering…" : "\((page ?? review.firstPage).count.formatted()) shown")
                        .font(.system(size: 12).monospacedDigit())
                        .accessibilityIdentifier("review.matches")
                } else {
                    Text("⌘F").font(.caption).accessibilityHidden(true)
                }
            }
            .lineLimit(1)
            .padding(.horizontal, 12)
            .frame(width: 190, height: 32)
            .foregroundStyle(Ink.secondary)
            .background(Ink.surface, in: .capsule)
            .overlay { Capsule(style: .circular).strokeBorder(Ink.edge) }
            .overlay { FocusOutline(active: searching, radius: 16, inset: 0) }
        }
        .padding(.horizontal, 26)
        .frame(height: 58)
        .onChange(of: action) { offsets = [0] }
        .onChange(of: search) { offsets = [0] }
    }

    private var rows: some View {
        let visible = page ?? review.firstPage
        return List(visible.indices, id: \.self) { index in
            ReviewRow(row: visible[index], alternate: !index.isMultiple(of: 2))
                .listRowInsets(EdgeInsets())
                .listRowSeparator(.hidden)
                .listRowBackground(Color.clear)
        }
        .environment(\.defaultMinListRowHeight, 33)
        .listStyle(.plain)
        .scrollContentBackground(.hidden)
        .padding(.horizontal, 24)
        .controlFocus().accessibilityIdentifier("review.changes")
        .overlay {
            if loading && showSpinner { ProgressView() }
            else if !loading && visible.isEmpty { Text("No matching paths").foregroundStyle(Ink.secondary) }
        }
    }

    private var pager: some View {
        HStack {
            Text("Page \(offsets.count.formatted())")
            Spacer()
            Button("Previous") { offsets.removeLast() }.disabled(loading || offsets.count == 1)
            Button("Next") { if let next { offsets.append(next) } }.disabled(loading || next == nil)
        }
        .buttonStyle(ToolStyle()).foregroundStyle(Ink.secondary)
        .padding(.horizontal, 26)
        .overlay(alignment: .top) { Hairline().padding(.horizontal, 26) }
    }

    private var danger: Bool {
        summary.deletions > 0 || summary.conflicts > 0 || failure != nil
    }

    private var confirmations: some View {
        VStack(alignment: .leading, spacing: 10) {
            if !warning.isEmpty {
                HStack(alignment: .firstTextBaseline, spacing: 8) {
                    Image(systemName: danger ? "exclamationmark.triangle" : "info.circle").accessibilityHidden(true)
                    Text(warning)
                        .fixedSize(horizontal: false, vertical: true)
                        .accessibilityIdentifier("review.warning")
                }
                .fontWeight(danger ? .semibold : .regular)
                .foregroundStyle(danger ? Ink.danger : Ink.secondary)
            }
            if !plan.checksum && !summary.quickAvailable {
                Text("Dates were not exact enough, so Whisk compared the contents.").foregroundStyle(Ink.secondary)
            }
            if summary.skippedConflicts > 0 && summary.changes > 0 {
                Toggle(summary.skippedConflicts == 1 ? "Skip the conflicting item and its contents." :
                       "Skip \(summary.skippedConflicts.formatted()) items in conflict, with everything inside or linked to them.", isOn: Binding(
                    get: { consent.skippedConflicts == summary.skippedConflicts },
                    set: { consent.skippedConflicts = $0 ? summary.skippedConflicts : 0 }
                )).accessibilityIdentifier("review.confirmSkipped")
            }
            if summary.conflicts == 0 {
                if review.extras > 0 && review.intent != .copy { extras }
                if summary.requiresEmptyConfirmation {
                    Toggle("The source is empty. Delete these items from the receiving folder anyway.", isOn: $consent.confirmEmpty)
                        .accessibilityIdentifier("review.empty")
                }
            }
        }
        .toggleStyle(.checkbox).controlFocus()
        .disabled(updating)
        .font(.system(size: 13))
        .frame(maxWidth: .infinity, alignment: .leading)
        .padding(.horizontal, 26)
        .padding(.vertical, 14)
    }

    // Clearing the checkbox keeps the extras. Ticking it approves the exact
    // count already on screen, or compares again to find that count.
    private var extras: some View {
        let approved = summary.deletions > 0 && consent.deletions == summary.deletions
        let items = review.extras == 1 ? "1 extra item" : "\(review.extras.formatted()) extra items"
        return Toggle("Delete \(items) in \(plan.destination.folderName)", isOn: Binding(
            get: { deleting ?? approved },
            set: { choice in
                if choice && summary.deletions > 0 {
                    consent.deletions = summary.deletions
                } else {
                    deleting = choice
                    workspace.reviewExtras(review, deleting: choice)
                }
            }
        ))
        .fontWeight(.semibold)
        .foregroundStyle(deleting ?? (summary.deletions > 0) ? Ink.danger : Ink.text)
        .lineLimit(1).truncationMode(.middle)
        .help("Includes hidden items. Deleted items do not go to the Trash.")
        .accessibilityHint("Includes hidden items. Deleted items do not go to the Trash.")
        .accessibilityIdentifier("review.deletions")
    }

    private struct Query: Equatable { let review: UUID; let action, search: String; let offset: Int }
    private var query: Query { Query(review: review.id, action: action, search: search, offset: offsets.last ?? 0) }

    private func load(_ input: Query) async {
        loading = true
        defer { if !Task.isCancelled { loading = false } }
        do {
            if !input.search.isEmpty && input.offset == 0 && summary.different > WhiskReview.pageSize {
                try await Task.sleep(for: .milliseconds(45))
            }
            let result = try await review.filteredPage(action: input.action, search: input.search, offset: input.offset)
            try Task.checkCancellation()
            page = result.rows
            next = result.next
            failure = nil
        } catch {
            if !Task.isCancelled { failure = error.localizedDescription }
        }
    }
}

private struct ReviewRow: View {
    let row: WhiskRow
    let alternate: Bool

    var body: some View {
        HStack(spacing: 10) {
            Label(WhiskRow.label(row.action), systemImage: row.symbol)
                .fontWeight(.semibold).foregroundStyle(row.tint)
                .frame(width: 108, alignment: .leading)
            Text(row.path.displayPath)
                .lineLimit(1).truncationMode(.middle).textSelection(.enabled).help(row.path.displayPath)
            Spacer(minLength: 5)
            Text(row.explanation).foregroundStyle(Ink.secondary).lineLimit(1)
            Text(row.bytes > 0 ? row.bytes.formattedFileSize : "—")
                .monospacedDigit().foregroundStyle(row.bytes > 0 ? Ink.text : Ink.muted)
                .help(row.bytes.exactFileSize)
                .frame(width: 66, alignment: .trailing)
        }
        .font(.system(size: 13))
        .padding(.horizontal, 12)
        .frame(height: 32)
        .background(["Delete", "Conflict"].contains(row.action) ? Ink.riskFill : alternate ? Ink.surface : Ink.canvas,
                    in: .rect(cornerRadius: 7))
    }
}

extension WhiskReview {
    /// Offsets count rows of the selected action, before localized text search.
    func filteredPage(action: String, search: String, offset: Int) async throws -> (rows: [WhiskRow], next: Int?) {
        try Task.checkCancellation()
        let total = action.isEmpty ? summary.different : summary.counts[action, default: 0]
        let action = action.isEmpty ? Self.different : action
        // Only use ASCII negative evidence where the locale has ordinary
        // English casing. Swift still decides every displayed match.
        let indexed = total > Self.pageSize && search.utf8.count >= 3 &&
            search.utf8.allSatisfy { (32...126).contains($0) } &&
            Locale.current.language.languageCode?.identifier == "en"
        var index = offset
        var found = [WhiskRow]()
        while index < total {
            let batch: [WhiskRow]
            if index == 0 && action == Self.different {
                batch = firstPage
            } else if indexed {
                let result = try await job.candidates(action: action, term: search, offset: index)
                guard (index...total).contains(result.offset) else { throw UserError("Incomplete review. Preview again.") }
                index = result.offset
                batch = result.rows
            } else {
                batch = try await job.page(offset: index, limit: Self.pageSize, action: action)
            }
            try Task.checkCancellation()
            guard batch.count == min(Self.pageSize, total - index) else {
                throw UserError("Incomplete review. Preview again.")
            }
            if search.isEmpty {
                let next = index + batch.count
                return (batch, next < total ? next : nil)
            }
            for row in batch {
                if row.path.displayPath.localizedCaseInsensitiveContains(search) {
                    if found.count == Self.pageSize { return (found, index) }
                    found.append(row)
                }
                index += 1
            }
        }
        return (found, nil)
    }
}

// MARK: - Scope confirmation

struct SyncPromptView: View {
    @Environment(Workspace.self) private var workspace
    let prompt: SyncPrompt
    @State private var dontAskAgain = false

    private var plan: SyncPlan { prompt.plan }
    private var quick: Bool { prompt.intent == .syncNow }
    private var copy: Bool { prompt.intent == .copy }
    private var prefix: String { copy ? "copy" : "folder" }
    private var title: String {
        if prompt.misplaced != nil { return "What do you want to sync?" }
        if !copy { return quick ? "Sync the entire folder now?" : "Preview the entire folder?" }
        let count = prompt.items.count
        return count == 1 ? "Copy 1 new item?" : "Copy \(count.formatted()) new items?"
    }

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 17) {
                HStack(spacing: 16) {
                    SheetIcon(symbol: copy ? "doc.on.doc" : "folder", tone: quick ? .warning : .neutral)
                    VStack(alignment: .leading, spacing: 6) {
                        Text(title)
                            .font(.system(size: 20, weight: .semibold))
                            .accessibilityAddTraits(.isHeader)
                            .accessibilityIdentifier("\(prefix).title")
                        Text(copy ? "Copy only adds new items. Existing items stay unchanged." : "Sync  ·  \(plan.direction.label)")
                            .foregroundStyle(Ink.secondary)
                    }
                }
                Hairline()
                if !copy {
                    Text(explanation)
                        .fixedSize(horizontal: false, vertical: true)
                }
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 6) {
                    endpoint("From", plan.source)
                    endpoint("To", plan.destination)
                }
                .font(.system(size: 13))
                .textSelection(.enabled)
                if !copy && (quick || prompt.misplaced == nil) { warning }
            }
            .font(.system(size: 14))
            .padding(26)
            if copy {
                Hairline()
                selectedItems
            }
            SheetFooter {
                if copy {
                    Toggle("Don’t ask again for new items", isOn: $dontAskAgain)
                        .toggleStyle(.checkbox).controlFocus()
                        .accessibilityIdentifier("copy.dontAskAgain")
                        .help("Turn confirmation back on in Settings → General.")
                }
                Spacer()
                Button("Cancel") { workspace.dismissSheet(id: prompt.id) }
                    .keyboardShortcut(copy ? .cancelAction : .defaultAction)
                    .accessibilityIdentifier("\(prefix).cancel")
                    .buttonStyle(ActionStyle(.secondary))
                if copy {
                    Button("Copy") { workspace.confirm(prompt, dontAskAgain: dontAskAgain) }
                        .keyboardShortcut(.defaultAction)
                        .buttonStyle(ActionStyle())
                        .accessibilityIdentifier("copy.apply")
                } else {
                    let names = prompt.misplaced?.names ?? []
                    Button(wholeTitle) { workspace.confirm(prompt) }
                        .buttonStyle(ActionStyle(!names.isEmpty ? .secondary : quick ? .quick : .primary))
                        .accessibilityIdentifier("folder.preview")
                    if !names.isEmpty {
                        Button(onlyTitle) { workspace.moveChecks(prompt) }
                            .buttonStyle(ActionStyle())
                            .accessibilityIdentifier("folder.moveChecks")
                    }
                }
            }
        }
        .frame(width: copy ? 576 : 558)
        .foregroundStyle(Ink.text)
        .background(Ink.canvas)
        .onExitCommand { workspace.dismissSheet(id: prompt.id) }
    }

    private var explanation: String {
        guard let misplaced = prompt.misplaced else {
            return "Nothing is checked. This includes every file and subfolder in the source, including hidden items."
        }
        let checked = misplaced.checked == 1 ? "\(misplaced.names.first?.displayPath ?? "1 item") is" : "\(misplaced.checked.formatted()) items are"
        return "\(checked) checked in \(plan.destination.folderName), the receiving folder. Nothing is checked in \(plan.source.folderName)."
    }
    private var onlyTitle: String {
        guard let names = prompt.misplaced?.names, names.count == 1, names[0].count <= 20 else {
            return "Only \((prompt.misplaced?.names.count ?? 0).formatted()) Items"
        }
        return "Only \(names[0].displayPath)"
    }
    private var wholeTitle: String {
        if prompt.misplaced != nil { return plan.source.folderName.count <= 20 ? "All of \(plan.source.folderName)" : "Entire Folder" }
        return quick ? "Sync Entire Folder" : "Preview Entire Folder"
    }

    private var warning: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(plan.mode == .mirror
                 ? "Delete Extras is on. You confirm before anything is deleted."
                 : "Sync can overwrite matching files. Extra items stay unless you choose to delete them.")
            if quick {
                Text("New items copy right away. You still review changes to existing items.").fontWeight(.semibold)
            } else {
                Text("You’ll review the changes first.").foregroundStyle(Ink.secondary)
            }
        }
        .fixedSize(horizontal: false, vertical: true)
        .accessibilityElement(children: .combine)
        .accessibilityIdentifier("folder.warning")
    }

    private func endpoint(_ title: String, _ endpoint: SyncEndpoint) -> some View {
        GridRow {
            Text(title).foregroundStyle(Ink.secondary)
            Text(endpoint.label.displayPath)
                .fontWeight(.medium).lineLimit(3).truncationMode(.middle)
                .help(endpoint.label.displayPath)
                .accessibilityIdentifier("\(prefix).\(title.lowercased())")
        }
    }

    private var selectedItems: some View {
        ScrollView {
            LazyVStack(spacing: 0) {
                ForEach(prompt.items) { item in
                    HStack(spacing: 10) {
                        FileIcon(fileName: item.isDirectory ? nil : item.name, size: 20)
                        Text(item.name.displayPath).lineLimit(1).truncationMode(.middle).help(item.name.displayPath)
                        Spacer()
                        let size = item.isDirectory ? "Folder" : item.size.exactFileSize
                        Text(item.isDirectory ? "Folder" : item.size.formattedFileSize)
                            .monospacedDigit().help(size).accessibilityLabel(size)
                            .foregroundStyle(Ink.secondary)
                    }
                    .frame(height: 32)
                    .accessibilityElement(children: .combine)
                }
            }
            .padding(.horizontal, 24)
        }
        .frame(height: CGFloat(min(prompt.items.count, 7)) * 32)
        .padding(.vertical, 8)
        .controlFocus()
    }
}

// MARK: - Recovery and acknowledgment

struct InspectionSheet: View {
    @Environment(Workspace.self) private var workspace
    let prompt: InspectionPrompt
    @State private var input = ""
    @FocusState private var editing: Bool

    var body: some View {
        let id = input.trimmingCharacters(in: .whitespacesAndNewlines)
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 12) {
                Text("Inspect job by ID").font(.title2.bold()).accessibilityAddTraits(.isHeader)
                Text("Destination: \(prompt.target.label.displayPath)").textSelection(.enabled)
                Text("Enter the job ID from the receiver’s message or the sync log. Inspection leaves the lock in place.")
                TextField("32-digit hexadecimal job ID", text: $input)
                    .monospaced().focused($editing).controlFocus()
                    .accessibilityIdentifier("inspection.id")
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(26)
            SheetFooter {
                if workspace.lastJob != nil {
                    Button("Manage Last Job…") { workspace.manageLastJob(prompt) }
                        .buttonStyle(ActionStyle(.secondary))
                        .accessibilityIdentifier("inspection.last")
                }
                Spacer()
                Button("Cancel") { workspace.dismissSheet(id: prompt.id) }
                    .keyboardShortcut(.cancelAction).buttonStyle(ActionStyle(.secondary))
                Button("Inspect") { workspace.inspectJob(id: id, prompt: prompt) }
                    .keyboardShortcut(.defaultAction).buttonStyle(ActionStyle())
                    .disabled(!WhiskRecord.validID(id)).accessibilityIdentifier("inspection.submit")
            }
        }
        .frame(width: 500).foregroundStyle(Ink.text).background(Ink.canvas)
        .onAppear { editing = true }
    }
}

struct InterruptionSheet: View {
    @Environment(Workspace.self) private var workspace
    let review: InterruptionReview
    @State private var confirmed = false
    @State private var offset = 0
    @State private var rows: [WhiskRecoveryEntry] = []
    @State private var failure: String?
    private let limit = 100

    private var evidence: some View {
        let count = review.info.entries
        return VStack(alignment: .leading, spacing: 6) {
            HStack {
                Text("Paths \(offset + 1)–\(min(count, offset + limit)) of \(count)").fontWeight(.medium)
                Spacer()
                if count > limit {
                    Button("Previous") { offset -= limit }.disabled(offset == 0).controlFocus()
                    Button("Next") { offset += limit }.disabled(offset + limit >= count).controlFocus()
                }
            }
            ScrollView {
                LazyVStack(alignment: .leading, spacing: 8) {
                    if let failure { Text(failure).foregroundStyle(Ink.caution) }
                    ForEach(rows.indices, id: \.self) { i in
                        let row = rows[i]
                        VStack(alignment: .leading, spacing: 2) {
                            Text("\(row.state) · \(row.action) · \(row.path.displayPath)")
                                .foregroundStyle(row.state == "Uncertain" ? Ink.caution : Ink.text)
                            Text("Expected: \(row.expected.displayPath)")
                            Text("Destination: \(row.observed?.displayPath ?? "No confirmed entry")")
                            if let slot = row.slot, let details = row.private {
                                Text("Private: \(slot.displayPath) · \(details.displayPath)")
                            }
                            Text(row.installed ? "Installation recorded" : "No installation record").foregroundStyle(Ink.secondary)
                        }
                    }
                }
                .textSelection(.enabled)
                .frame(maxWidth: .infinity, alignment: .leading)
            }
            .frame(height: 86)
            .controlFocus()
            .id(offset)
        }
        .font(.system(size: 13))
        .task(id: offset) {
            rows = []
            failure = nil
            do {
                let page = try await review.job.recoveryPage(offset: offset, limit: limit)
                try Task.checkCancellation()
                rows = page
            } catch {
                if !Task.isCancelled { failure = error.localizedDescription }
            }
        }
    }

    private var confirmation: String {
        switch review.operation {
        case .dispose: "I want to permanently delete this completed job’s receipt."
        case .archive: "I reviewed the uncertain paths and want to release the lock."
        default: "I reviewed the destination and want to release this job’s lock."
        }
    }

    var body: some View {
        let receipt = review.receipt
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 10) {
                Text(receipt.complete ? "Review completed transfer" : "Review interrupted transfer")
                    .font(.title2.bold()).accessibilityAddTraits(.isHeader)
                ScrollView {
                    VStack(alignment: .leading, spacing: 8) {
                        Text("Job: \(review.record.id)").monospaced()
                        Text("Destination: \(review.target.label.displayPath)")
                        Text("Recovery: \(review.target.machine):\(review.info.path.displayPath)")
                        if let archive = review.info.archive {
                            Text("Archive to: \(archive.displayPath)")
                        }
                    }
                    .frame(maxWidth: .infinity, alignment: .leading)
                    .textSelection(.enabled)
                }
                .frame(height: 104)
                Hairline()
                Text(receipt.publicationSummary)
                HStack {
                    Text("\(receipt.staged) staged · \(receipt.uncertain) uncertain")
                    SkippedItemsButton(paths: receipt.skipped, total: receipt.skippedCount, job: review.job)
                }
                Text("Journal: \(review.info.journalBytes.exactFileSize) · \(review.info.retainedCount) private entries · \(review.info.retainedBytes.exactFileSize) logical")
                if review.info.entries > 0 { evidence }
                switch review.operation {
                case .dispose:
                    Text("Deleting this receipt removes its two logs. You won’t be able to inspect this job again. Destination files and other recovery data stay in place.")
                case .archive:
                    Text("Whisk cannot confirm every change. Check the destination and private files before releasing the lock. Archiving keeps all evidence. The job stays incomplete. Nothing resumes or rolls back.")
                        .foregroundStyle(Ink.caution)
                case .acknowledge:
                    Text("Acknowledging lets new transfers use this recovery folder. The job stays incomplete. All private files and visible changes stay in place. Nothing will resume or roll back.")
                case nil:
                    Text(receipt.uncertain > 0
                         ? "Some entries are uncertain. Preserve the recovery folder and check the destination."
                         : "This job has no pending lock to release. Keep the recovery files.")
                        .foregroundStyle(Ink.caution)
                        .accessibilityIdentifier("interruption.blocked")
                }
                if review.operation != nil {
                    Toggle(confirmation, isOn: $confirmed)
                        .toggleStyle(.checkbox).controlFocus()
                        .accessibilityIdentifier("interruption.confirm")
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .font(.system(size: 14))
            .padding(26)
            SheetFooter {
                Spacer()
                Button(review.operation != nil ? "Cancel" : "Close") { workspace.dismissSheet(id: review.id) }
                    .keyboardShortcut(.defaultAction).buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("interruption.cancel")
                if let operation = review.operation {
                    let title = switch operation {
                    case .acknowledge: "Acknowledge Interruption"
                    case .archive: "Archive and Release Lock"
                    case .dispose: "Delete Receipt"
                    }
                    Button(title) { workspace.manage(review, operation: operation, confirmed: confirmed) }
                        .buttonStyle(ActionStyle(.destructive))
                        .disabled(!confirmed || (review.info.entries > 0 && rows.isEmpty))
                        .accessibilityIdentifier("interruption.\(String(describing: operation))")
                }
            }
        }
        .frame(width: 600)
        .foregroundStyle(Ink.text).background(Ink.canvas)
        .onExitCommand { workspace.dismissSheet(id: review.id) }
    }
}
