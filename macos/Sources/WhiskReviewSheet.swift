import SwiftUI

extension WhiskRow {
    // The engine's reason describes the content comparison. A content
    // match can still require a change to timestamps or permissions.
    var explanation: String {
        if action == "Metadata" {
            return reason == "Directory" ? "Update folder details" : "Update details only"
        }
        switch reason {
        case "SourceOnly": return "New item"
        case "DestinationOnly": return "Only at destination"
        case "Occupied": return "Name already in use"
        case "TypeMismatch": return "Different item types"
        case "Excluded": return "Excluded"
        case "Special": return "Special file"
        case "ProtectedChild": return "Contains protected items"
        case "HardLink": return "Hard links differ"
        case "PrivilegedMode": return "Privileged permissions"
        case "Directory": return "Matching folder"
        case "LinkEqual": return "Same link target"
        case "LinkMismatch": return "Different link target"
        case "Size": return "Different sizes"
        case "Empty": return "Both empty"
        case "QuickMatch": return "Size and date match"
        case "HeadMismatch", "TailMismatch", "ContentMismatch": return "Contents differ"
        case "ContentEqual": return "Same contents"
        case "SkippedConflict": return "Skipped conflict"
        case "ConflictAlias": return "Linked to a conflict"
        default: return reason
        }
    }
}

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
    @State private var showSpinner = false
    @State private var failure: String?
    @FocusState private var searching: Bool

    private var plan: SyncPlan { review.plan }
    private var summary: WhiskSummary { review.summary }
    private var changeCount: String {
        summary.changes == 1 ? "1 change" : "\(summary.changes.formatted()) changes"
    }
    private var actions: [String] {
        ["Conflict", "Delete", "Replace", "Metadata", "Add", "Protect", "Keep", "Skip"].filter { summary.counts[$0] != nil }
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
    private var applyConsent: WhiskConsent {
        detailsOnly ? WhiskConsent(quiescent: true) : consent
    }
    private var applyTitle: String {
        if detailsOnly { return "Update Details" }
        if summary.deletions > 0 { return "Sync & Delete \(summary.deletions.formatted())" }
        return review.intent == .copy ? "Copy" : "Sync"
    }
    private let detailsConfirmation = "Choosing Update Details confirms that no one else will write to either folder during the update."
    private var warning: String {
        if let failure { return failure }
        if summary.conflicts > 0 {
            return summary.changes == 0 ? "Resolve the conflicts and preview again." :
                "Skip conflicts to review the remaining changes. Conflicting folders and affected hard links stay untouched."
        }
        if detailsOnly {
            return "Only details such as dates or permissions will change. File contents stay intact.\n\(detailsConfirmation)"
        }
        if summary.requiresQuiet {
            if summary.deletions == 0 && summary.counts["Replace", default: 0] == 0 {
                return "Whisk will update file or folder details in place. Existing file contents stay intact."
            }
            return "Replacements and deletions bypass the Trash. Keep a separate backup."
        }
        if summary.skippedConflicts > 0 && summary.changes == 0 { return "No changes remain after skipping conflicts." }
        if summary.changes == 0 { return "No changes needed." }
        return "Only additions will be applied."
    }

    var body: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 12) {
                HStack {
                    Text("\(title) · \(plan.direction.label)")
                        .font(.title2.bold()).accessibilityIdentifier("review.title")
                    Spacer()
                    Text(plan.scope.label)
                }
                Text("\(summary.bytes.formattedFileSize)  ·  \(changeCount)  ·  \(summary.skipped.formatted()) skipped")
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
                    rows
                    pager
                }
                confirmations
            }
            .padding(24)
            SheetFooter {
                Text(summary.conflicts > 0 ? "No changes can be applied yet." : summary.changes == 0 ? "" :
                        "\(changeCount) will apply across all pages and filters.")
                    .foregroundStyle(Ink.secondary).accessibilityIdentifier("review.scopeNotice")
                Spacer()
                Button(summary.changes == 0 ? "Close" : "Cancel") { workspace.dismissSheet(id: review.id) }
                    .keyboardShortcut(.cancelAction).buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("review.cancel")
                if summary.changes > 0 && summary.conflicts > 0 {
                    Button("Skip Conflicts & Review…") { workspace.skipConflicts(review) }
                        .buttonStyle(ActionStyle())
                        .disabled(loading || failure != nil)
                        .accessibilityIdentifier("review.skipConflicts")
                } else if summary.changes > 0 {
                    Button(applyTitle) {
                        workspace.apply(review, consent: applyConsent)
                    }
                    .buttonStyle(ActionStyle(summary.requiresQuiet && !detailsOnly ? .destructive : .primary))
                    .disabled(loading || failure != nil || !review.permits(applyConsent))
                    .accessibilityHint(detailsOnly ? detailsConfirmation : "")
                    .accessibilityIdentifier("review.apply")
                }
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
        .task(id: loading) {
            showSpinner = false
            guard loading else { return }
            try? await Task.sleep(for: .milliseconds(125))
            if !Task.isCancelled { showSpinner = true }
        }
        .onExitCommand { workspace.dismissSheet(id: review.id) }
    }

    private func endpoint(_ role: String, _ endpoint: SyncEndpoint, id: String) -> some View {
        Text("\(role): \(endpoint.label.displayPath)").lineLimit(1).truncationMode(.middle)
            .textSelection(.enabled).help(endpoint.label.displayPath).accessibilityIdentifier(id)
    }

    private var kinds: some View {
        Picker("Show", selection: $action) {
            Text("All \(summary.rows.formatted())").tag("")
            ForEach(actions, id: \.self) { Text("\($0) \(summary.counts[$0, default: 0].formatted())").tag($0) }
        }
        .labelsHidden().controlFocus().accessibilityIdentifier("review.kinds")
    }

    private var filters: some View {
        HStack {
            ViewThatFits(in: .horizontal) {
                kinds.pickerStyle(.segmented).fixedSize(horizontal: true, vertical: false)
                kinds.pickerStyle(.menu)
            }
            Spacer(minLength: 0)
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
                Text(row.explanation).foregroundStyle(Ink.secondary).lineLimit(1)
                if row.bytes > 0 { Text(row.bytes.formattedFileSize).monospacedDigit() }
            }
        }
        .listStyle(.plain).controlFocus().accessibilityIdentifier("review.changes")
        .overlay {
            if loading && showSpinner { ProgressView() }
            else if !loading && visible.isEmpty { Text("No matching paths") }
        }
    }

    private var pager: some View {
        HStack {
            Text(loading ? "Filtering…" : "\((page ?? review.firstPage).count.formatted()) shown · Page \(offsets.count.formatted())")
                .accessibilityIdentifier("review.matches")
            Spacer()
            Button("Previous") { offsets.removeLast() }.disabled(loading || offsets.count == 1)
            Button("Next") { if let next { offsets.append(next) } }.disabled(loading || next == nil)
        }
        .buttonStyle(ToolStyle()).foregroundStyle(Ink.secondary)
    }

    private var confirmations: some View {
        VStack(alignment: .leading, spacing: 8) {
            Text(warning).foregroundStyle((summary.requiresQuiet && !detailsOnly) || summary.conflicts > 0 || failure != nil ? Ink.danger : Ink.secondary)
                .fixedSize(horizontal: false, vertical: true)
                .accessibilityIdentifier("review.warning")
            if summary.skippedConflicts > 0 && summary.changes > 0 {
                Toggle(summary.skippedConflicts == 1 ? "Skip the conflicting item and its contents." :
                       "Skip \(summary.skippedConflicts.formatted()) conflicting items and affected hard links, including folder contents.", isOn: Binding(
                    get: { consent.skippedConflicts == summary.skippedConflicts },
                    set: { consent.skippedConflicts = $0 ? summary.skippedConflicts : 0 }
                )).accessibilityIdentifier("review.confirmSkipped")
            }
            if summary.requiresQuiet && summary.conflicts == 0 && !detailsOnly {
                Toggle("I confirm no one else will write to either folder during this sync.", isOn: $consent.quiescent)
                    .accessibilityIdentifier("review.quiescent")
                if summary.deletions > 0 {
                    Toggle(summary.deletions == 1 ? "Delete the reviewed item, even if hidden." :
                           "Delete \(summary.deletions.formatted()) reviewed items, including hidden items.", isOn: Binding(
                        get: { consent.deletions == summary.deletions },
                        set: { consent.deletions = $0 ? summary.deletions : 0 }
                    )).accessibilityIdentifier("review.deletions")
                }
                if summary.requiresEmptyConfirmation {
                    Toggle("No source items remain in scope. Remove the reviewed destination items.", isOn: $consent.confirmEmpty)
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
            if !input.search.isEmpty && input.offset == 0 && summary.rows > WhiskReview.pageSize {
                try await Task.sleep(for: .milliseconds(45))
            }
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
        // Only use ASCII negative evidence where the locale has ordinary
        // English casing. Swift still decides every displayed match.
        let indexed = total > Self.pageSize && search.utf8.count >= 3 &&
            search.utf8.allSatisfy { (32...126).contains($0) } &&
            Locale.current.language.languageCode?.identifier == "en"
        var index = offset
        var found = [WhiskRow]()
        while index < total {
            let batch: [WhiskRow]
            if index == 0 && action.isEmpty {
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
                    Text("Nothing is checked. This includes every file and subfolder in the source, including hidden items.")
                        .fixedSize(horizontal: false, vertical: true)
                }
                Grid(alignment: .leading, horizontalSpacing: 14, verticalSpacing: 6) {
                    endpoint("From", plan.source)
                    endpoint("To", plan.destination)
                }
                .font(.system(size: 13))
                .textSelection(.enabled)
                if !copy { warning }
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
                    Button(quick ? "Sync Entire Folder" : "Preview Entire Folder") { workspace.confirm(prompt) }
                        .buttonStyle(ActionStyle(quick ? .quick : .primary))
                        .accessibilityIdentifier("folder.preview")
                }
            }
        }
        .frame(width: copy ? 576 : 558)
        .foregroundStyle(Ink.text)
        .background(Ink.canvas)
        .onExitCommand { workspace.dismissSheet(id: prompt.id) }
    }

    private var warning: some View {
        VStack(alignment: .leading, spacing: 6) {
            Text(plan.mode == .mirror
                 ? "Delete Extras is on. Review destination-only items before deleting them."
                 : "Sync can overwrite matching files. Extra items stay unless you choose to delete them.")
            if quick {
                Text("Additions can start immediately. Changes to existing items require review.").fontWeight(.semibold)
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
