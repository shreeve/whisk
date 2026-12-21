import SwiftUI

struct SyncOptions: View {
    @Environment(Workspace.self) private var workspace

    var body: some View {
        @Bindable var workspace = workspace
        HStack(spacing: 15) {
            Toggle("Quick Mode", isOn: $workspace.quickMode)
                .help("Trust matching sizes and precise modification times where supported. Turn off to compare contents.")
                .accessibilityIdentifier("review.quickMode")
            Toggle("Delete Extras", isOn: $workspace.deleteExtras)
                .foregroundStyle(workspace.deleteExtras ? Ink.danger : Ink.text)
                .help("Review removals within the sync scope. Copy only adds missing items.")
                .accessibilityIdentifier("review.deleteExtras")
        }
        .toggleStyle(.checkbox)
        .controlFocus()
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
    @State private var failure: String?
    @FocusState private var searching: Bool

    private var plan: SyncPlan { review.plan }
    private var summary: WhiskSummary { review.summary }
    private var actions: [String] {
        ["Conflict", "Delete", "Replace", "Metadata", "Add", "Protect", "Keep", "Skip"].filter { summary.counts[$0] != nil }
    }
    private var counts: String { actions.map { "\($0) \(summary.counts[$0, default: 0].formatted())" }.joined(separator: "  ·  ") }
    private var warning: String {
        if let failure { return failure }
        if summary.conflicts > 0 { return "Resolve all conflicts and preview again. No changes can be applied." }
        if summary.requiresQuiet { return "Replacements and deletions bypass the Trash. Keep a separate backup." }
        if summary.changes == 0 { return "No changes needed." }
        return "Only additions will be applied."
    }

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text("Sync preview · \(plan.direction.label)")
                        .font(.title2.bold()).accessibilityIdentifier("review.title")
                    Spacer()
                    Text(plan.scope.label)
                }
                Text("\(summary.bytes.formattedFileSize)  ·  \(summary.changes.formatted()) changes  ·  \(summary.skipped.formatted()) skipped")
                    .help(summary.bytes.exactFileSize)
                    .accessibilityIdentifier("review.size")
                endpoint("From", plan.source, id: "review.from")
                endpoint("To", plan.destination, id: "review.to")
                if !plan.checksum && !summary.quickAvailable {
                    Text("Precise timestamps unavailable. Whisk compared file contents.")
                } else if summary.quickMatches > 0 {
                    Text("\(summary.quickMatches.formatted()) matched by size and timestamp. Quick Mode can miss edits with restored timestamps.")
                }
                HStack {
                    SyncOptions()
                    Text("Changing either option closes this preview.").foregroundStyle(Ink.secondary)
                }
                Hairline()
                if summary.rows > 0 {
                    filters
                    Text(counts).foregroundStyle(Ink.secondary)
                    rows
                    pager
                }
                confirmations
            }
            .padding(24)
            SheetFooter {
                Text("\(summary.changes.formatted()) changes will apply across all pages and filters.")
                    .foregroundStyle(Ink.secondary).accessibilityIdentifier("review.scopeNotice")
                Spacer()
                Button("Cancel") { workspace.dismissReview() }
                    .keyboardShortcut(.cancelAction).buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("review.cancel")
                Button(summary.deletions > 0 ? "Sync & Delete \(summary.deletions.formatted())" : "Sync") {
                    workspace.apply(review, consent: consent)
                }
                .buttonStyle(ActionStyle(summary.requiresQuiet ? .destructive : .primary))
                .disabled(loading || failure != nil || !review.permits(consent))
                .accessibilityIdentifier("review.apply")
            }
        }
        .foregroundStyle(Ink.text).background(Ink.canvas)
        .frame(minWidth: 740, idealWidth: 840, minHeight: summary.rows == 0 ? 340 : 610, idealHeight: 680)
        .onAppear {
            searching = true
            if summary.rows > WhiskReview.pageSize { next = WhiskReview.pageSize }
        }
        .onKeyPress(keys: ["f"]) { press in
            guard press.modifiers == .command else { return .ignored }
            searching = true
            return .handled
        }
        .task(id: query) { await load(query) }
        .onExitCommand { workspace.dismissReview() }
    }

    private func endpoint(_ role: String, _ endpoint: SyncEndpoint, id: String) -> some View {
        Text("\(role): \(endpoint.label.displayPath)").lineLimit(1).truncationMode(.middle)
            .textSelection(.enabled).help(endpoint.label.displayPath).accessibilityIdentifier(id)
    }

    private var filters: some View {
        HStack {
            Picker("Show", selection: $action) {
                Text("All \(summary.rows)").tag("")
                ForEach(actions, id: \.self) { Text("\($0) \(summary.counts[$0, default: 0])").tag($0) }
            }
            .pickerStyle(.segmented).labelsHidden().controlFocus().accessibilityIdentifier("review.kinds")
            TextField("Filter paths", text: $search)
                .focused($searching).controlFocus().frame(width: 185).accessibilityIdentifier("review.filter")
        }
        .onChange(of: action) { offsets = [0] }
        .onChange(of: search) { offsets = [0] }
    }

    private var rows: some View {
        let visible = page ?? review.firstPage
        return List(visible.indices, id: \.self) { index in
            let row = visible[index]
            HStack {
                Text(row.action).fontWeight(.semibold).frame(width: 76, alignment: .leading)
                    .foregroundStyle(["Conflict", "Delete", "Replace"].contains(row.action) ? Ink.danger : Ink.text)
                Text(row.path.displayPath).lineLimit(1).truncationMode(.middle).textSelection(.enabled).help(row.path.displayPath)
                Spacer()
                Text(row.reason).foregroundStyle(Ink.secondary)
                if row.bytes > 0 { Text(row.bytes.formattedFileSize).monospacedDigit() }
            }
        }
        .listStyle(.plain).controlFocus().accessibilityIdentifier("review.changes")
        .overlay { if loading { ProgressView() } else if visible.isEmpty { Text("No matching paths") } }
    }

    private var pager: some View {
        HStack {
            Text("\((page ?? review.firstPage).count.formatted()) shown · Page \(offsets.count.formatted())")
                .accessibilityIdentifier("review.matches")
            Spacer()
            Button("Previous") { offsets.removeLast() }.disabled(loading || offsets.count == 1)
            Button("Next") { if let next { offsets.append(next) } }.disabled(loading || next == nil)
        }
        .buttonStyle(ToolStyle()).foregroundStyle(Ink.secondary)
    }

    private var confirmations: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(warning).foregroundStyle(summary.requiresQuiet || summary.conflicts > 0 || failure != nil ? Ink.danger : Ink.secondary)
                .accessibilityIdentifier("review.warning")
            if summary.requiresQuiet && summary.conflicts == 0 {
                Toggle("I confirm no one else will write to either folder during this sync.", isOn: $consent.quiescent)
                    .accessibilityIdentifier("review.quiescent")
                if summary.deletions > 0 {
                    Toggle("Delete \(summary.deletions.formatted()) reviewed items, including hidden items.", isOn: Binding(
                        get: { consent.deletions == summary.deletions },
                        set: { consent.deletions = $0 ? summary.deletions : 0 }
                    )).accessibilityIdentifier("review.deletions")
                }
                if summary.requiresEmptyConfirmation {
                    Toggle("The source is empty. Remove the reviewed destination contents.", isOn: $consent.confirmEmpty)
                        .accessibilityIdentifier("review.empty")
                }
            }
        }
        .toggleStyle(.checkbox).controlFocus()
    }

    private struct Query: Equatable { let action, search: String; let offset: Int }
    private var query: Query { Query(action: action, search: search, offset: offsets.last ?? 0) }

    private func load(_ input: Query) async {
        loading = true
        defer { if !Task.isCancelled { loading = false } }
        do {
            let result = try await review.filteredPage(action: input.action, search: input.search, offset: input.offset)
            try Task.checkCancellation()
            page = result.rows
            next = result.next
        } catch {
            if !Task.isCancelled { failure = error.localizedDescription }
        }
    }
}

extension WhiskReview {
    /// Offsets count rows of the selected action, before localized text search.
    func filteredPage(action: String, search: String, offset: Int) async throws -> (rows: [WhiskRow], next: Int?) {
        try Task.checkCancellation()
        let total = action.isEmpty ? summary.rows : summary.counts[action, default: 0]
        var index = offset
        var found = [WhiskRow]()
        while index < total {
            let batch = index == 0 && action.isEmpty ? firstPage :
                try await job.page(offset: index, limit: Self.pageSize, action: action)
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
