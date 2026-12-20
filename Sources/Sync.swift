import AppKit
import Observation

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
        entries.append(contentsOf: lines.map { LogEntry(time: time, message: $0, isError: isError) })
        if entries.count > Self.limit {
            let excess = max(entries.count - Self.limit, Self.limit / 10)
            entries.removeFirst(excess)
            omitted += excess
        }
    }

    func reportSkippedItems(_ paths: [SkippedItem]) {
        guard !paths.isEmpty else { return }
        append(paths.map { "Skipped " + $0.description }, isError: false)
    }

    func clear() {
        entries.removeAll()
        omitted = 0
    }
}

enum Activity: String {
    case idle = "Ready"
    case previewing = "Preparing preview…"
    case planning = "Planning sync…"
    case saving = "Saving recovery files…"
    case transferring = "Syncing…"
    case restoring = "Restoring files…"
    case finishing = "Finalizing…"
    case stopping = "Stopping…"
    case inspecting = "Checking item…"
    case deleting = "Removing item…"

    var canCancel: Bool { [.previewing, .planning, .saving, .transferring, .restoring, .finishing].contains(self) }
}

struct TransferProgress: Equatable {
    let total: Int64
    private(set) var completed: Int64?
    private(set) var item = ""
    private var stagingStart: ContinuousClock.Instant?
    private var stagingBytesPerSecond: Double?
    private var rsyncRate: Double?
    private var rsyncTime: String?
    var stagingRate: String? { stagingBytesPerSecond.map { Units.scale($0, unit: "B/s") } }

    mutating func stage(bytes: Int64, name: String, now: ContinuousClock.Instant = .now) {
        update(bytes: bytes, item: name)
        guard let stagingStart else { self.stagingStart = now; return }
        let duration = (now - stagingStart) / .seconds(1)
        guard duration >= 0.5, bytes > 0 else { return }
        stagingBytesPerSecond = Double(bytes) / duration
    }

    init(total: Int64) { self.total = total }

    var fraction: Double? {
        guard total > 0, let completed else { return nil }
        return Double(completed) / Double(total)
    }

    var label: String {
        if total == 0, let completed { return completed.formattedFileSize }
        let size = total.formattedFileSize
        guard let completed, let fraction else { return "\(size) total" }
        var result = "\(completed.formattedFileSize) of \(size)  ·  \(Int(fraction * 100))%"
        if let rsyncRate { result += "  ·  " + Units.scale(rsyncRate, unit: "B/s") }
        if let rsyncTime { result += "  ·  " + rsyncTime }
        return result
    }

    mutating func update(bytes: Int64?, item: String?, sample: RsyncProgress? = nil) {
        if let sample {
            rsyncRate = sample.rate
            rsyncTime = sample.time
        }
        if let bytes {
            let value = max(completed ?? 0, bytes)
            completed = total > 0 ? min(total, value) : value
        }
        if let item { self.item = item }
    }
}

/// Publish the first sample immediately, then only the newest sample per interval.
/// Each transfer phase owns its display so delayed updates cannot cross phases.
@MainActor @Observable
final class ProgressDisplay {
    static let interval = Duration.milliseconds(500)
    private(set) var visible: TransferProgress
    @ObservationIgnored private var latest: TransferProgress
    @ObservationIgnored private var nextRefresh = ContinuousClock.now
    @ObservationIgnored private var scheduled = false

    init(total: Int64, staged: Int64 = 0) {
        var initial = TransferProgress(total: total)
        if staged > 0 { initial.update(bytes: staged, item: nil) }
        visible = initial
        latest = initial
    }

    func update(_ change: (inout TransferProgress) -> Void) {
        change(&latest)
        guard !scheduled, latest != visible else { return }
        guard ContinuousClock.now < nextRefresh else { publish(); return }
        scheduled = true
        Task { [weak self, nextRefresh] in
            try? await Task.sleep(until: nextRefresh, clock: .continuous)
            self?.publish()
        }
    }

    private func publish() {
        scheduled = false
        nextRefresh = .now + Self.interval
        visible = latest
    }
}

enum SyncIntent {
    case preview, copy, syncNow

    func actionTitle(count: Int, quick: Bool) -> String {
        if count == 0 { return quick ? "Sync Folder Now…" : "Sync Folder…" }
        let items = count == 1 ? "1 item" : "\(count.formatted()) items"
        return (self == .copy ? "Copy " : "Sync ") + items + (quick ? "" : "…")
    }
}

struct CopyPrompt: Identifiable {
    let id = UUID()
    let plan: SyncPlan
    let items: [FileItem]
    let leftRevision: UUID
    let rightRevision: UUID
}

/// Keep a compact receipt, never the full change list or the recovery lock.
struct TransferResult {
    let verified: Bool
    let undo: Bool
    let destination: SyncEndpoint
    let detail: String
    let bytes: Int64?
    let elapsed: TimeInterval
    let skippedItems: [SkippedItem]
    let leftRevision: UUID
    let rightRevision: UUID

    var title: String {
        if verified { return undo ? "Restore verified" : "Sync completed" }
        return undo ? "Check restored files" : "Check the destination"
    }
}

struct Review: Identifiable {
    let id = UUID()
    let preview: SyncPreview
    let keepingExtras: SyncPreview
    var extras: Int { preview.deletions - keepingExtras.deletions }

    func selected(deleteExtras: Bool) -> SyncPreview {
        deleteExtras ? preview : keepingExtras
    }

    let undo: RecoveryPoint?
    let leftRevision: UUID
    let rightRevision: UUID
    var intent: SyncIntent = .preview
}

struct FolderPrompt: Identifiable {
    let id = UUID()
    let plan: SyncPlan
    let leftRevision: UUID
    let rightRevision: UUID
    var intent: SyncIntent = .preview
}

enum Side: String { case left = "Left", right = "Right" }

/// Single-window command routing. Buttons and keyboard shortcuts call the same
/// methods. A running operation owns the workspace through the last pipe read.
@MainActor @Observable
final class Workspace {
    let left: FileBrowserViewModel
    let right: FileBrowserViewModel
    let log: TransferLog
    @ObservationIgnored private(set) lazy var updates = AppUpdates(workspace: self)
    let recovery: RecoveryStore
    private(set) var hasUndo: Bool
    private(set) var activity = Activity.idle
    private(set) var folderPrompt: FolderPrompt?
    private(set) var filePreview: FilePreview?
    private(set) var review: Review?
    private(set) var deletion: Deletion?
    private var engines = [TransferEngine]()
    private(set) var transferEngine: TransferEngine?
    private var progressDisplay: ProgressDisplay?
    private(set) var scanProgress: ScanProgress?
    private(set) var updatingExisting = false
    private func scanUpdate(_ sample: ScanProgress) {
        if !Task.isCancelled { scanProgress = sample }
    }
    var progress: TransferProgress? { progressDisplay?.visible }
    private(set) var transferTarget: SyncEndpoint?
    private var result: TransferResult?
    private(set) var statusNeedsAttention = false
    private(set) var started = Date()
    private(set) var status = "Ready"
    private(set) var direction = SyncDirection.leftToRight
    private(set) var copyPrompt: CopyPrompt?
    var error: String?
    var showingSettings = false

    var browserSize: BrowserSize {
        didSet { defaults.set(browserSize.rawValue, forKey: "browserSize") }
    }
    var showHidden: Bool {
        didSet {
            defaults.set(showHidden, forKey: "showHidden")
            left.setShowHidden(showHidden)
            right.setShowHidden(showHidden)
        }
    }
    var verifyContents: Bool {
        didSet { defaults.set(verifyContents, forKey: "verifyContents") }
    }
    var checksum: Bool {
        didSet { defaults.set(checksum, forKey: "checksum") }
    }
    var confirmNewCopies: Bool {
        didSet { defaults.set(confirmNewCopies, forKey: "confirmNewCopies") }
    }
    var keepSelection: Bool {
        didSet { defaults.set(keepSelection, forKey: "keepSelection") }
    }
    var useWhisk: Bool {
        didSet { defaults.set(useWhisk, forKey: "useWhisk") }
    }
    var parallelTransfers: Bool {
        didSet { defaults.set(parallelTransfers, forKey: "parallelTransfers") }
    }
    var sparseFiles: Bool {
        didSet { defaults.set(sparseFiles, forKey: "sparseFiles") }
    }

    @ObservationIgnored private let defaults: UserDefaults
    private let whiskExecutable: String
    @ObservationIgnored private var job: Task<Void, Never>?
    @ObservationIgnored private var transferStarted = false

    init(leftPath: String = NSHomeDirectory(), rightPath: String = NSHomeDirectory(),
         defaults: UserDefaults = .standard, recovery: RecoveryStore = RecoveryStore(),
         whiskExecutable: String = WhiskTransfer.installed) {
        self.whiskExecutable = whiskExecutable
        self.recovery = recovery
        hasUndo = recovery.hasLatest
        self.defaults = defaults
        log = TransferLog(defaults: defaults)
        browserSize = defaults.string(forKey: "browserSize").flatMap(BrowserSize.init(rawValue:)) ?? .large
        let showHidden = defaults.bool(forKey: "showHidden")
        self.showHidden = showHidden
        verifyContents = defaults.bool(forKey: "verifyContents")
        checksum = defaults.bool(forKey: "checksum")
        confirmNewCopies = defaults.object(forKey: "confirmNewCopies") as? Bool ?? true
        keepSelection = defaults.bool(forKey: "keepSelection")
        useWhisk = defaults.bool(forKey: "useWhisk")
        parallelTransfers = defaults.object(forKey: "parallelTransfers") as? Bool ?? true
        sparseFiles = defaults.object(forKey: "sparseFiles") as? Bool ?? true
        left = FileBrowserViewModel(path: leftPath, showHidden: showHidden)
        right = FileBrowserViewModel(path: rightPath, showHidden: showHidden)
    }

    var isWorking: Bool { activity != .idle }
    var locked: Bool {
        isWorking || updates.installing || left.editingConnection || right.editingConnection ||
            copyPrompt != nil || folderPrompt != nil || filePreview != nil || review != nil ||
            deletion != nil || showingSettings || error != nil
    }
    var canPreview: Bool { !locked && left.isReady && right.isReady }
    var source: FileBrowserViewModel { direction == .leftToRight ? left : right }
    var destination: FileBrowserViewModel { direction == .leftToRight ? right : left }

    var transferResult: TransferResult? {
        guard let result, left.isDisplaying(result.leftRevision), right.isDisplaying(result.rightRevision) else { return nil }
        return result
    }

    func dismissTransferResult() { result = nil }

    func browser(_ side: Side) -> FileBrowserViewModel { side == .left ? left : right }

    func chooseDirection(_ value: SyncDirection) {
        guard !locked else { return }
        result = nil
        direction = value
    }

    func preview(direction requested: SyncDirection? = nil) {
        start(direction: requested, intent: .preview)
    }

    // The label and Copy confirmation use only the listings already on screen.
    // The transfer still checks the actual destination before writing anything.
    var selectionSummary: (intent: SyncIntent, count: Int, existing: Int) {
        let selection = source.displayedSelection
        guard !selection.isEmpty else { return (.preview, 0, 0) }
        let existing = destination.existingCount(for: selection)
        return (existing == 0 ? .copy : .preview, selection.count, existing)
    }

    func copySelection(skippingConfirmation: Bool = false) {
        guard !source.selection.isEmpty else { return }
        start(direction: nil, intent: .copy, skippingConfirmation: skippingConfirmation)
    }

    func dismissCopyPrompt() { copyPrompt = nil }

    func confirmCopy(_ prompt: CopyPrompt, dontAskAgain: Bool) {
        guard copyPrompt?.id == prompt.id else { return }
        copyPrompt = nil
        guard canPreview, prompt.leftRevision == left.revision, prompt.rightRevision == right.revision,
              prompt.plan.checksum == checksum, prompt.plan.sparseFiles == sparseFiles,
              (try? source.scope()) == prompt.plan.scope else {
            error = "The folders or settings changed. Review the copy again."
            return
        }
        if dontAskAgain { confirmNewCopies = false }
        prepareReview(prompt.plan, intent: .copy)
    }

    func syncNow() {
        start(direction: nil, intent: .syncNow)
    }

    private func start(direction requested: SyncDirection?, intent: SyncIntent, skippingConfirmation: Bool = false) {
        guard canPreview else { return }
        result = nil
        if let requested { direction = requested }
        do {
            let items = source.selection.isEmpty ? [] : try source.checkedItems()
            let scope: SyncScope = items.isEmpty ? .folder : .selection(items.map(\.name))
            // Discover extras only for a review. A quick sync never opts into deletion.
            let mode: SyncMode = intent == .preview && !(scope == .folder && destination.path == "/") ? .mirror : .update
            let plan = try SyncPlan(from: source.endpoint, to: destination.endpoint, mode: mode,
                                    scope: scope, direction: direction, checksum: checksum, sparseFiles: sparseFiles)
            if scope == .folder {
                folderPrompt = FolderPrompt(plan: plan, leftRevision: left.revision, rightRevision: right.revision, intent: intent)
            } else if intent == .copy && confirmNewCopies && !skippingConfirmation {
                copyPrompt = CopyPrompt(plan: plan, items: items, leftRevision: left.revision, rightRevision: right.revision)
            } else {
                prepareReview(plan, intent: intent)
            }
        } catch {
            self.error = error.localizedDescription
        }
    }

    func dismissFolderPrompt() { folderPrompt = nil }

    func confirmFolder(_ prompt: FolderPrompt) {
        guard folderPrompt?.id == prompt.id else { return }
        folderPrompt = nil
        guard canPreview, prompt.leftRevision == left.revision, prompt.rightRevision == right.revision,
              source.selection.isEmpty, prompt.plan.checksum == checksum, prompt.plan.sparseFiles == sparseFiles else {
            error = "The folders or settings changed. Review the transfer again."
            return
        }
        prepareReview(prompt.plan, intent: prompt.intent)
    }

    private func prepareReview(_ plan: SyncPlan, intent: SyncIntent) {
        let leftID = left.revision, rightID = right.revision
        launch(intent == .preview ? .previewing : .planning) {
            self.log.append((intent == .preview ? "Preview" : intent == .copy ? "Copy" : "Quick sync") + " • " + plan.title)
            self.log.append("\(plan.source.label.displayPath) → \(plan.destination.label.displayPath)")
            if intent != .preview, self.parallelTransfers, self.useWhisk,
               try await self.copyMissing(plan, copyOnly: intent == .copy, leftID: leftID, rightID: rightID) {
                return
            }
            let preview = try await self.recovery.preview(plan, optionalDeletions: intent == .preview) { sample in
                await self.scanUpdate(sample)
            }
            self.scanProgress = nil
            let keeping = try await preview.keepingExtras()
            try Task.checkCancellation()
            try self.requireCurrent(leftID, rightID)
            let request = Review(preview: preview, keepingExtras: keeping, undo: nil, leftRevision: leftID, rightRevision: rightID,
                                 intent: intent)
            // The Copy button never authorizes an update, even on a stale listing.
            var additionsOnly = false
            if intent == .copy, case .selection(let names) = plan.scope,
               preview.changes.allSatisfy({ $0.kind == .add }) {
                additionsOnly = try await plan.destination.existingPaths(names).isEmpty
            }
            if (intent == .syncNow || additionsOnly) && !preview.hasDestructiveChanges {
                guard !preview.changes.isEmpty else {
                    let count = preview.skippedItems.count
                    self.status = count == 0 ? "No changes needed" : "No changes needed  ·  \(count.formatted()) skipped  ·  See log"
                    self.log.append(self.status)
                    self.log.reportSkippedItems(preview.skippedItems)
                    return
                }
                self.activity = .saving
                try await self.transfer(request)
                return
            }
            self.review = request
            self.status = intent == .syncNow ? "Review required • No changes made" : "Preview complete • No changes made"
            let summary = FileChange.Kind.allCases.compactMap { kind in
                keeping.counts[kind].map { "\(kind.rawValue) \($0.formatted())" }
            }
            let optional = request.extras > 0 ? ["\(request.extras.formatted()) optional deletions"] : []
            self.log.append(([self.status] + summary + optional + [preview.transferSummary]).joined(separator: " • "))
        }
    }

    private func copyMissing(_ plan: SyncPlan, copyOnly: Bool, leftID: UUID, rightID: UUID) async throws -> Bool {
        var refreshed = false
        defer {
            transferEngine = nil
            progressDisplay = nil
            hasUndo = recovery.hasLatest
            if transferStarted && !refreshed { destination.refresh() }
        }
        let receipt = try await QuickCopy.run(plan, store: recovery, whisk: whiskExecutable,
                                              copyOnly: copyOnly, deep: verifyContents, willPublish: {
            try await MainActor.run {
                try self.requireCurrent(leftID, rightID)
                try Task.checkCancellation()
                self.transferStarted = true
            }
        }, report: { event in
            await MainActor.run {
                if Task.isCancelled { return }
                switch event {
                case .copying(let sample):
                    if self.transferEngine == nil {
                        self.log.append("Whisk • Copying new items over Thunderbolt")
                        self.activity = .transferring
                        self.transferTarget = plan.destination
                        self.transferEngine = .whisk
                        self.progressDisplay = ProgressDisplay(total: 0)
                    }
                    self.progressDisplay?.update { $0.stage(bytes: sample.bytes, name: sample.detail ?? "New items") }
                case .applying(let staged, let total):
                    self.scanProgress = nil
                    self.updatingExisting = true
                    self.log.append("rsync • Applying changes to existing or unsupported items.")
                    self.activity = .transferring
                    self.transferEngine = .rsync
                    self.progressDisplay = ProgressDisplay(total: total, staged: staged)
                case .rsync(let sample, let bytes, let item):
                    self.progressDisplay?.update { $0.update(bytes: bytes, item: item, sample: sample) }
                case .progress(let sample):
                    self.scanUpdate(sample)
                case .checking:
                    if self.activity == .transferring {
                        self.log.append(self.transferEngine == .whisk ? "Whisk finished • Checking staged items" : "rsync finished • Finalizing changes")
                    }
                    self.scanProgress = nil
                    self.progressDisplay = nil
                    self.activity = .finishing
                case .fallback(let reason):
                    self.scanProgress = nil
                    self.log.append("Using the standard comparison. " + reason)
                    self.activity = .planning
                }
            }
        })
        guard let receipt else { return false }
        if !keepSelection, !Task.isCancelled, source.revision == (plan.direction == .leftToRight ? leftID : rightID) {
            source.clearAfterSync()
        }
        status = "Sync completed"
        log.append("Transferred with " + receipt.engines)
        log.append("✓ " + status)
        let files = receipt.files == 1 ? "1 file" : "\(receipt.files.formatted()) files"
        let detail = "\(receipt.engines)  ·  \(plan.destination.folderName)  ·  \(receipt.bytes.formattedFileSize) in \(files)"
        log.reportSkippedItems(receipt.skippedItems)
        // Refresh before capturing the revisions displayed by the receipt.
        destination.refresh()
        refreshed = true
        result = TransferResult(verified: true, undo: false, destination: plan.destination,
                                detail: detail, bytes: receipt.bytes, elapsed: Date().timeIntervalSince(started),
                                skippedItems: receipt.skippedItems, leftRevision: left.revision, rightRevision: right.revision)
        return true
    }

    func undoLastSync() {
        guard !locked, hasUndo else { return }
        let leftID = left.revision, rightID = right.revision
        let connections = [left.remote, right.remote].compactMap { $0 }
        launch(.previewing) {
            defer { self.hasUndo = self.recovery.hasLatest }
            let (point, preview) = try await self.recovery.undoPreview(using: connections, sparseFiles: self.sparseFiles)
            try Task.checkCancellation()
            try self.requireCurrent(leftID, rightID, undo: true)
            self.review = Review(preview: preview, keepingExtras: preview, undo: point, leftRevision: leftID, rightRevision: rightID)
            self.status = "Undo preview • No changes made"
            self.log.append("Undo preview • \(preview.plan.destination.label.displayPath)")
        }
    }

    func showRecoveryFiles() {
        do {
            guard NSWorkspace.shared.open(try recovery.openFolder()) else {
                throw UserError("Couldn't open the recovery folder in Finder.")
            }
        } catch { self.error = error.localizedDescription }
    }

    func dismissReview() { review = nil }

    func apply(_ approved: Review, deleteExtras: Bool = false) {
        guard !isWorking, let current = review, current.id == approved.id,
              !current.selected(deleteExtras: deleteExtras).changes.isEmpty else { return }
        review = nil
        launch(.saving) { try await self.transfer(current, deleteExtras: deleteExtras) }
    }

    private func transfer(_ approved: Review, deleteExtras: Bool = false) async throws {
        let preview = approved.selected(deleteExtras: deleteExtras)
        let target = preview.plan.destination
        let undo = approved.undo
        transferTarget = target
        defer { self.hasUndo = self.recovery.hasLatest }
        try self.requireCurrent(approved.leftRevision, approved.rightRevision, undo: undo != nil)
        self.log.append("Saving affected destination items on this Mac…")
        let transfer = try await self.recovery.prepare(preview, undoing: undo)
        self.log.append("Recovery files • \(self.recovery.directory(transfer.saved).path.displayPath)")
        try Task.checkCancellation()
        try self.requireCurrent(approved.leftRevision, approved.rightRevision, undo: undo != nil)
        self.activity = undo == nil ? .transferring : .restoring
        self.progressDisplay = ProgressDisplay(total: preview.transferBytes)
        self.engines = []
        defer { self.transferEngine = nil }
        self.log.append(preview.plan.title)
        self.log.append("Transfer restricted to planned paths.")

        // Even a cancelled or partial transfer may have changed the destination.
        var verified = false
        defer {
            if transferStarted {
                for pane in [self.left, self.right] where pane.endpoint == target { pane.refresh() }
                let removed = preview.deletions == 0 ? "" : "  ·  \(preview.deletions.formatted()) removed"
                let engineNames = engines.map(\.rawValue).joined(separator: " + ")
                let detail = verified ? "\(engineNames)  ·  \(target.folderName)  ·  \(preview.transferSummary)\(removed)"
                    : "Some changes may remain. Check the log and recovery files before trying again."
                statusNeedsAttention = !verified
                self.log.reportSkippedItems(preview.skippedItems)
                self.result = TransferResult(verified: verified, undo: undo != nil, destination: target,
                                             detail: detail, bytes: verified ? preview.transferBytes : nil,
                                             elapsed: Date().timeIntervalSince(started),
                                             skippedItems: preview.skippedItems,
                                             leftRevision: left.revision, rightRevision: right.revision)
            }
        }
        let replacements = Set(preview.changes.filter { $0.kind == .replace }.map(\.path))
        let result = try await transfer.runTransfer(accelerated: parallelTransfers, whisk: useWhisk ? whiskExecutable : nil, willApply: { command, staged in
            try await MainActor.run {
                try self.requireCurrent(approved.leftRevision, approved.rightRevision, undo: undo != nil)
                try Task.checkCancellation()
                self.transferStarted = true
                // A failed staging attempt contributes no files to the receipt.
                if staged == 0 { self.engines.removeAll() }
                self.progressDisplay = ProgressDisplay(total: preview.transferBytes, staged: staged)
                self.log.append("$ " + command.display)
            }
        }, engineChanged: { engine in
            await MainActor.run {
                self.updatingExisting = engine == .rsync && (preview.counts[.update] ?? 0) > 0
                self.transferEngine = engine
                if !self.engines.contains(engine) { self.engines.append(engine) }
            }
        }, notice: { message in
            await self.log.append(message)
        }, progress: { bytes, name in
            await MainActor.run { self.progressDisplay?.update { $0.stage(bytes: bytes, name: name) } }
        }) { lines, isError, staged in
            var progress: RsyncProgress?
            let messages = isError ? lines : lines.compactMap { line -> String? in
                if !line.hasPrefix("PS|"), let sample = RsyncProgress(line) {
                    if sample.bytes >= (progress?.bytes ?? 0) { progress = sample }
                    return nil
                }
                guard let change = try? FileChange(line[...]) else { return line }
                let kind = change.kind == .add && replacements.contains(change.path) ? .replace : change.kind
                return "\(kind.rawValue)  \(change.displayPath)"
            }
            let bytes = progress.map { staged + min($0.bytes, preview.transferBytes - staged) }
            await self.receive(messages, isError: isError, bytes: bytes, sample: progress)
        }
        self.progressDisplay = nil
        switch result.status {
        case 0:
            self.activity = .finishing
            do {
                try await transfer.finish(deep: self.verifyContents) { sample in
                    await self.scanUpdate(sample)
                }
                verified = true
                if undo == nil, !self.keepSelection, !Task.isCancelled,
                   case .selection = preview.plan.scope,
                   self.source.revision == (preview.plan.direction == .leftToRight ? approved.leftRevision : approved.rightRevision) {
                    self.source.clearAfterSync()
                }
                self.status = undo == nil ? "Sync completed" : "Last sync undone"
                self.log.append("Transferred with " + engines.map(\.rawValue).joined(separator: " + "))
                self.log.append("✓ \(self.status)")
            } catch {
                self.status = undo == nil ? "Sync completed • Manual recovery only" : "Check restored files"
                self.log.append("⚠ \(self.status) • \(error.localizedDescription)", isError: true)
                self.log.append("Choose Sync → Show Recovery Files to inspect the saved items.")
            }
        case 23, 24:
            self.status = undo == nil ? "Partial sync • Some items weren't transferred" : "Partial undo • Check restored files"
            self.log.append("Choose Sync → Show Recovery Files to inspect the saved items.")
            self.log.append("⚠ \(self.status) (exit \(result.status))", isError: true)
        default:
            throw UserError("rsync stopped with exit status \(result.status). See the log for details.")
        }
    }

    private func requireCurrent(_ leftID: UUID, _ rightID: UUID, undo: Bool = false) throws {
        guard undo || (left.isReady && right.isReady), left.revision == leftID, right.revision == rightID else {
            throw UserError("A folder or selection changed. Review a new preview before syncing.")
        }
    }

    private func receive(_ lines: [String], isError: Bool, bytes: Int64?, sample: RsyncProgress?) {
        if !lines.isEmpty { log.append(lines, isError: isError) }
        if !isError { progressDisplay?.update { $0.update(bytes: bytes, item: lines.last, sample: sample) } }
    }

    func previewFile(_ item: FileItem, on side: Side) {
        let pane = browser(side)
        guard !locked, pane.isReady, !item.isDirectory, pane.visibleItems.contains(item) else { return }
        filePreview = FilePreview(item: item, side: side, endpoint: pane.endpoint, sparseFiles: sparseFiles)
    }

    func dismissFilePreview() { filePreview = nil }

    func requestDeletion(_ item: FileItem, on side: Side) {
        let pane = browser(side)
        guard !locked, pane.isReady, pane.visibleItems.contains(item) else { return }
        let revision = pane.revision, endpoint = pane.endpoint
        launch(.inspecting) {
            let request = try await Deletion(item: item, on: side, endpoint: endpoint, revision: revision)
            guard pane.revision == revision else { throw UserError("The folder changed. Select the item again.") }
            self.deletion = request
        }
    }

    func dismissDeletion() { deletion = nil }

    func remove(_ request: Deletion) {
        guard !isWorking, deletion?.id == request.id else { return }
        deletion = nil
        let pane = browser(request.side)
        launch(.deleting) {
            guard pane.isReady, pane.revision == request.revision, pane.endpoint == request.endpoint else {
                throw UserError("The folder changed. Select the item again.")
            }
            defer { pane.refresh() }
            try await request.perform()
            self.status = request.endpoint.host == nil ? "Moved to Trash" : "Deleted from remote host"
        }
    }

    private func launch(_ activity: Activity, operation: @escaping @MainActor () async throws -> Void) {
        self.activity = activity
        result = nil
        statusNeedsAttention = false
        started = Date()
        transferStarted = false
        job = Task {
            defer {
                self.progressDisplay = nil
                self.scanProgress = nil
                self.updatingExisting = false
                self.transferTarget = nil
                self.activity = .idle
                job = nil
            }
            do {
                try await operation()
            } catch is CancellationError {
                statusNeedsAttention = true
                if activity == .previewing { status = "Preview cancelled" }
                else if transferStarted { status = "Sync cancelled • Check for partial changes" }
                else { status = "Cancelled before transfer • Destination unchanged" }
                log.append(status, isError: true)
                if transferStarted {
                    log.append("Check the destination and choose Sync → Show Recovery Files if needed.", isError: true)
                }
            } catch {
                statusNeedsAttention = true
                status = self.activity == .saving && !transferStarted ? "Sync stopped before transfer" : "Operation failed"
                self.error = error.localizedDescription
                log.append("✗ \(error.localizedDescription)", isError: true)
                if transferStarted { log.append("Check the destination and inspect Sync → Show Recovery Files.") }
            }
        }
    }

    func cancel() {
        guard activity.canCancel else { return }
        activity = .stopping
        job?.cancel()
    }

    func stop() {
        job?.cancel()
        left.stop()
        right.stop()
    }
}
