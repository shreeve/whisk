import SwiftUI

struct FolderWorkspace: View {
    @ObservedObject var model: TransferModel
    @State private var details = false

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                FolderPane(root: $model.pair.left, left: true, source: !model.pair.reversed,
                           refreshID: model.refreshID, refresh: model.refreshFolders)
                Divider()
                FolderPane(root: $model.pair.right, left: false, source: model.pair.reversed,
                           refreshID: model.refreshID, refresh: model.refreshFolders)
            }
            .environment(\.layoutDirection, .leftToRight)
            .disabled(model.running || model.review != nil)
            Divider()
            HStack(spacing: 14) {
                Toggle("Use checksums", isOn: $model.pair.checksum)
                    .help("Compare file contents when planning a sync or mirror. Verify always uses checksums.")
                Spacer()
                Button { model.preview(.compare) } label: { Label("Compare", systemImage: "rectangle.split.2x1") }
                    .keyboardShortcut("r").help("Show differences without making changes")
                Button { model.preview(.verify) } label: { Label("Verify", systemImage: "checkmark.shield") }
                    .keyboardShortcut("v", modifiers: [.command, .shift])
                    .help("Read file contents and compare checksums without making changes")
                Divider().frame(height: 18)
                Button { model.preview(.mirror) } label: {
                    Label("Preview Mirror…", systemImage: "trash").foregroundStyle(.red)
                }.help("Review updates and permanent deletion of destination-only items")
            }
            .disabled(model.running || model.review != nil || model.pair.job(.compare) == nil)
            .padding(.horizontal, 18).frame(height: 50)
            Divider()
            HStack(spacing: 12) {
                if model.running {
                    ProgressView().controlSize(.small)
                } else if !model.status.isEmpty {
                    Image(systemName: model.success ? "checkmark.circle.fill" : "exclamationmark.triangle.fill")
                        .foregroundStyle(model.success ? Color.green : Color.orange)
                } else {
                    Image(systemName: "info.circle").foregroundStyle(.secondary)
                }
                VStack(alignment: .leading, spacing: 3) {
                    Text(model.status.isEmpty ? guidance : model.status)
                        .lineLimit(2).truncationMode(.middle).help(model.status)
                    if !model.progress.isEmpty {
                        Text(model.progress).font(.callout).monospacedDigit().foregroundStyle(.secondary)
                            .lineLimit(1).truncationMode(.middle).help(model.progress)
                    }
                }
                Spacer()
                if model.running {
                    Button("Stop", action: model.stop).keyboardShortcut(.cancelAction).disabled(model.stopping)
                } else if !model.status.isEmpty {
                    Button("Details") { details.toggle() }
                        .popover(isPresented: $details) {
                            ScrollView {
                                Text([model.status, model.progress, model.log].filter { !$0.isEmpty }.joined(separator: "\n"))
                                    .textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                            }.padding().frame(width: 520, height: 240).modifier(KeyboardFocus())
                        }
                }
            }
            .padding(.horizontal, 18).frame(height: 56).background(.bar)
        }
        .sheet(item: Binding(get: { model.review }, set: { if $0 == nil { model.dismissReview() } })) { plan in
            FolderReviewSheet(plan: plan, cancel: model.dismissReview) { confirmed in
                model.apply(plan.id, confirmed: confirmed)
            }.modifier(KeyboardFocus())
        }
    }

    private var guidance: String {
        guard let left = model.pair.left, let right = model.pair.right else {
            return "Choose two local folders. Use Copy & SSH for a new copy or a remote transfer."
        }
        if left.path == right.path { return "Choose a different destination folder." }
        return "Sync covers the entire folder, including hidden items. Destination-only items stay in place."
    }
}

private struct FolderReviewSheet: View {
    let plan: FolderReview
    let cancel: () -> Void
    let apply: (Bool) -> Void
    @State private var confirmed = false
    @State private var deletionsOnly = false
    @State private var selection: Int?

    private var mirror: Bool { plan.job.action == .mirror }
    private var title: String {
        if plan.blocked { return "\(plan.job.action.title) blocked" }
        if plan.rows.isEmpty { return plan.job.checksum ? "No differences found by checksum" : "No differences found" }
        if plan.job.action.writable { return "Review \(plan.job.action.title)" }
        return plan.job.checksum ? "Checksum comparison" : "Folder comparison"
    }

    var body: some View {
        VStack(alignment: .leading, spacing: 14) {
            HStack {
                Image(systemName: mirror ? "trash.circle.fill" : "folder.badge.questionmark")
                    .font(.largeTitle).foregroundStyle(mirror ? Color.red : Color.accentColor)
                VStack(alignment: .leading, spacing: 3) {
                    Text(title).font(.title2.bold()).accessibilityAddTraits(.isHeader)
                    Text("Entire folders, including hidden items  ·  \(plan.job.checksum ? FolderJob.checksumAlgorithm : "Size and modification time")")
                        .foregroundStyle(.secondary)
                }
                Spacer()
            }
            ScrollView {
                Grid(alignment: .leading, horizontalSpacing: 12, verticalSpacing: 6) {
                    GridRow {
                        Text("From").foregroundStyle(.secondary)
                        Text(verbatim: plan.job.source.displayPath)
                    }
                    GridRow {
                        Text("To").foregroundStyle(.secondary)
                        Text(verbatim: plan.job.destination.displayPath).fontWeight(.semibold)
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading).textSelection(.enabled)
            }.frame(height: 58)
            if !plan.rows.isEmpty {
                HStack {
                    Text(summary)
                        .fontWeight(.medium).monospacedDigit()
                    Spacer()
                    if !plan.deletions.isEmpty {
                        Toggle("Deletions only (\(plan.deletions.count))", isOn: $deletionsOnly)
                            .onChange(of: deletionsOnly) { _ in selection = nil }
                    }
                }
                changeList
                ScrollView {
                    if let selection, plan.rows.indices.contains(selection) {
                        Text(verbatim: plan.rows[selection].path.displayPath)
                            .font(.system(.callout, design: .monospaced)).textSelection(.enabled)
                            .frame(maxWidth: .infinity, alignment: .leading)
                    } else {
                        Text("Select a row to inspect its full path.")
                            .font(.callout).foregroundStyle(.secondary).frame(maxWidth: .infinity, alignment: .leading)
                    }
                }.frame(height: 32)
            }
            if plan.skipped > 0 {
                Label("\(plan.skipped) skipped. These items were not verified.", systemImage: "exclamationmark.triangle")
                    .foregroundStyle(.orange)
            }
            if plan.blocked {
                Text("No changes can be applied. Resolve conflicts or skipped items before trying again.")
                    .foregroundStyle(.red)
            } else if plan.canApply {
                Text("Stop other writers first. Newer items can be overwritten. There is no Undo.")
                    .fontWeight(.semibold).fixedSize(horizontal: false, vertical: true)
                if mirror {
                    Toggle("I approve all changes, including \(plan.deletions.count) permanent deletions at the destination.",
                           isOn: $confirmed).foregroundStyle(.red)
                } else {
                    Text("Destination-only items will stay in place.").foregroundStyle(.secondary)
                }
            } else if !plan.rows.isEmpty {
                Text("No changes will be made.").foregroundStyle(.secondary)
            }
            Divider()
            HStack {
                Spacer()
                Button(plan.canApply ? "Cancel" : "Done", action: cancel).keyboardShortcut(.cancelAction)
                if plan.canApply {
                    Button(mirror ? "Apply Mirror" : "Apply Sync", role: mirror ? .destructive : nil) {
                        apply(confirmed)
                    }
                    .buttonStyle(.borderedProminent).tint(mirror ? Color.red : Color.accentColor)
                    .disabled(mirror && !confirmed)
                }
            }
        }
        .padding(24).frame(width: 720)
    }

    private var changeList: some View {
        Table(deletionsOnly ? plan.deletions : plan.rows, selection: $selection) {
            TableColumn("Action") { row in
                Text(row.action == .extra ? "Keep extra" : row.action.rawValue.capitalized)
                    .fontWeight(.medium).foregroundStyle(color(row.action))
            }.width(96)
            TableColumn("Relative path") { row in
                Text(verbatim: row.path.displayPath).lineLimit(1).truncationMode(.middle).help(row.path.displayPath)
            }
            TableColumn("To transfer") { row in Text(row.bytes.fileSize).foregroundStyle(.secondary) }.width(96)
        }
        .frame(height: 200)
        .accessibilityLabel("Changes in the entire folder")
    }

    private var summary: String {
        let counts = FolderChange.Action.allCases.compactMap { action in
            plan.counts[action].map { "\(action.rawValue.capitalized) \($0.formatted())" }
        }
        return (counts + [plan.bytes.fileSize]).joined(separator: "  ·  ")
    }

    private func color(_ action: FolderChange.Action) -> Color {
        switch action {
        case .delete, .conflict: return .red
        case .skip: return .orange
        case .add: return .green
        case .extra: return .secondary
        case .update, .metadata: return .accentColor
        }
    }
}
