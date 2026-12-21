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
            append("Some source items changed or disappeared. Review the source before syncing again.", isError: true)
        }
        append(receipt.skipped.map { "Skipped " + $0.description }, isError: false)
    }

    func clear() {
        entries.removeAll()
        omitted = 0
        skippedReport = nil
    }
}

enum Activity: String {
    case idle = "Ready"
    case previewing = "Preparing preview…"
    case planning = "Planning sync…"
    case inspectingJob = "Inspecting Whisk job…"
    case acknowledging = "Acknowledging interruption…"
    case transferring = "Syncing…"
    case stopping = "Stopping…"
    case inspecting = "Checking item…"
    case deleting = "Removing item…"

    var canCancel: Bool { [.previewing, .planning, .transferring].contains(self) }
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
    let destination: SyncEndpoint
    let detail: String
    let bytes: Int64?
    let elapsed: TimeInterval
    let skippedItems: [SkippedItem]
    let skippedCount: Int
    let skippedJob: WhiskJob?
    let leftRevision: UUID
    let rightRevision: UUID

    var title: String { verified ? "Sync completed" : "Check the destination" }
}

enum TransferEngine: String { case whisk = "Whisk" }

struct InspectionPrompt: Identifiable {
    let id = UUID()
    let target: SyncEndpoint
    let revision: UUID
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
    private(set) var review: WhiskReview?
    private(set) var interruption: InterruptionReview?
    private(set) var inspectionPrompt: InspectionPrompt?
    private(set) var outstandingJobs: [WhiskRecord] {
        didSet { defaults.set(outstandingJobs.map(\.saved), forKey: "outstandingWhiskJobs") }
    }
    private(set) var activity = Activity.idle
    private(set) var folderPrompt: FolderPrompt?
    private(set) var filePreview: FilePreview?
    private(set) var deletion: Deletion?
    private(set) var transferEngine: TransferEngine?
    private(set) var transferBytes: Int64?
    private(set) var transferProgress: WhiskProgress?
    private(set) var updatingExisting = false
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
        didSet {
            defaults.set(verifyContents, forKey: "verifyContents")
            if oldValue != verifyContents { invalidateReview() }
        }
    }
    var checksum: Bool {
        didSet {
            defaults.set(checksum, forKey: "checksum")
            if oldValue != checksum { invalidateReview() }
        }
    }
    var quickMode: Bool {
        get { !checksum }
        set { checksum = !newValue }
    }
    var deleteExtras = false {
        didSet { if oldValue != deleteExtras { invalidateReview() } }
    }
    private func invalidateReview() {
        if review != nil {
            dismissReview()
            status = "Settings changed • Preview again"
        }
        if activity == .previewing || activity == .planning { cancel() }
    }
    var confirmNewCopies: Bool {
        didSet { defaults.set(confirmNewCopies, forKey: "confirmNewCopies") }
    }
    var keepSelection: Bool {
        didSet { defaults.set(keepSelection, forKey: "keepSelection") }
    }
    var useWhisk: Bool {
        didSet {
            defaults.set(useWhisk, forKey: "useWhisk")
            if oldValue != useWhisk { invalidateReview() }
        }
    }
    @ObservationIgnored private let defaults: UserDefaults
    private let whiskExecutable: String
    @ObservationIgnored private var job: Task<Void, Never>?
    @ObservationIgnored private var transferStarted = false

    init(leftPath: String = NSHomeDirectory(), rightPath: String = NSHomeDirectory(),
         defaults: UserDefaults = .standard, recovery: RecoveryStore = RecoveryStore(),
         whiskExecutable: String = WhiskJob.installed) {
        self.whiskExecutable = whiskExecutable
        self.recovery = recovery
        self.defaults = defaults
        outstandingJobs = (defaults.array(forKey: "outstandingWhiskJobs") as? [[String: String]] ?? [])
            .compactMap(WhiskRecord.init(saved:))
        log = TransferLog(defaults: defaults)
        browserSize = defaults.string(forKey: "browserSize").flatMap(BrowserSize.init(rawValue:)) ?? .large
        let showHidden = defaults.bool(forKey: "showHidden")
        self.showHidden = showHidden
        verifyContents = defaults.bool(forKey: "verifyContents")
        checksum = defaults.bool(forKey: "checksum")
        confirmNewCopies = defaults.object(forKey: "confirmNewCopies") as? Bool ?? true
        keepSelection = defaults.bool(forKey: "keepSelection")
        useWhisk = defaults.object(forKey: "useWhisk") as? Bool ?? true
        left = FileBrowserViewModel(path: leftPath, showHidden: showHidden)
        right = FileBrowserViewModel(path: rightPath, showHidden: showHidden)
    }

    var isWorking: Bool { activity != .idle }
    var locked: Bool {
        isWorking || updates.installing || left.editingConnection || right.editingConnection ||
            copyPrompt != nil || folderPrompt != nil || filePreview != nil || review != nil ||
            inspectionPrompt != nil || interruption != nil || deletion != nil || showingSettings || error != nil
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
              prompt.plan.checksum == checksum,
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
            let mirror = intent != .copy && deleteExtras
            let mode: SyncMode = mirror ? .mirror : .update
            let plan = try SyncPlan(from: source.endpoint, to: destination.endpoint, mode: mode,
                                    scope: scope, direction: direction, checksum: checksum)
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
              source.selection.isEmpty, prompt.plan.checksum == checksum,
              (prompt.plan.mode == .mirror) == deleteExtras else {
            error = "The folders or settings changed. Review the transfer again."
            return
        }
        prepareReview(prompt.plan, intent: prompt.intent)
    }

    private func prepareReview(_ plan: SyncPlan, intent: SyncIntent) {
        let leftID = left.revision, rightID = right.revision
        let verify = verifyContents
        launch(intent == .preview ? .previewing : .planning) {
            try Task.checkCancellation()
            self.log.append((intent == .preview ? "Preview" : intent == .copy ? "Copy" : "Quick sync") + " • " + plan.title)
            self.log.append("\(plan.source.label.displayPath) → \(plan.destination.label.displayPath)")
            try await self.compare(plan, intent: intent, verify: verify, leftID: leftID, rightID: rightID)
        }
    }

    func showRecoveryFiles() {
        do {
            guard NSWorkspace.shared.open(try recovery.openFolder()) else {
                throw UserError("Couldn't open the recovery folder in Finder.")
            }
        } catch { self.error = error.localizedDescription }
    }

    func inspectLastJob() {
        guard !locked else { return }
        guard let saved = defaults.dictionary(forKey: "lastWhiskJob") as? [String: String],
              let record = WhiskRecord(saved: saved) else {
            error = "There is no saved Whisk job to inspect."
            return
        }
        inspectJob(record)
    }

    func requestInspection() {
        guard !locked, destination.isReady else { return }
        inspectionPrompt = InspectionPrompt(target: destination.endpoint, revision: destination.revision)
    }

    func dismissInspection() { inspectionPrompt = nil }

    func inspectJob(id: String, prompt: InspectionPrompt) {
        guard let current = inspectionPrompt, current.id == prompt.id else { return }
        inspectionPrompt = nil
        guard destination.isReady, destination.revision == current.revision, destination.endpoint == current.target,
              WhiskRecord.validID(id) else {
            error = "Check the destination and enter the 32-digit hexadecimal job ID again."
            return
        }
        inspect(id: id.lowercased(), target: current.target, saved: nil)
    }

    private func receiver(_ record: WhiskRecord) throws -> SyncEndpoint {
        let host = [destination.remote, source.remote].compactMap { $0 }.first { $0.name == record.host }
        if let name = record.host, host?.master == nil {
            throw UserError("Connect to \(name) to inspect this job.")
        }
        if host == nil {
            let storage = try whiskRoot(recovery.forDestination(record.destination).root.path)
            guard record.recovery.utf8.elementsEqual(storage.utf8) else {
                throw UserError("The recovery location changed. Check the receiving account and folder.")
            }
        }
        try host?.master?.check()
        return SyncEndpoint(host: host, dir: record.destination)
    }

    func inspectJob(_ record: WhiskRecord) {
        guard !locked else { return }
        do {
            inspect(id: record.id, target: try receiver(record), saved: record)
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func inspect(id: String, target: SyncEndpoint, saved: WhiskRecord?) {
        launch(.inspectingJob) {
            let job = try WhiskJob()
            let storage: String
            if target.host != nil {
                storage = try await job.lookupStorage(target, helper: self.whiskExecutable)
            } else {
                storage = try whiskRoot(self.recovery.forDestination(target.dir).root.path)
            }
            if let saved, !saved.recovery.utf8.elementsEqual(storage.utf8) {
                throw UserError("The recovery location changed. Check the receiving account and folder.")
            }
            let record = WhiskRecord(id: id, target: target, recovery: storage)
            self.log.isVisible = true
            self.log.append("Whisk job \(id) • \(target.label.displayPath) • \(storage.displayPath)")
            let receipt = try await job.inspect(target, recovery: storage, id: id, helper: self.whiskExecutable)
            try Task.checkCancellation()
            self.status = receipt.complete ? "Whisk job completed" : "Incomplete Whisk job • Check the destination"
            self.statusNeedsAttention = !receipt.complete
            self.log.append("\(self.status) • \(receipt.published) of \(receipt.planned) published • \(receipt.publishedBytes.formattedFileSize) • \(receipt.staged) staged • \(receipt.uncertain) uncertain • \(receipt.skippedCount) skipped",
                            isError: !receipt.complete)
            self.log.reportSkippedItems(receipt, job: job)
            if receipt.complete {
                self.outstandingJobs.removeAll { $0 == record }
                return
            }
            if receipt.pending && !self.outstandingJobs.contains(record) { self.outstandingJobs.append(record) }
            self.interruption = InterruptionReview(job: job, record: record, target: target,
                                                   receipt: receipt)
        }
    }

    func dismissInterruption() {
        interruption?.job.cancel()
        interruption = nil
    }

    func acknowledge(_ review: InterruptionReview, confirmed: Bool) {
        guard !isWorking, let current = interruption, current.id == review.id,
              confirmed, current.canAcknowledge else { return }
        interruption = nil
        launch(.acknowledging) {
            let record = current.record
            guard self.outstandingJobs.contains(record), try self.receiver(record) == current.target else {
                throw UserError("The receiver changed. Inspect the job again.")
            }
            do {
                try await current.job.acknowledge(id: record.id, confirmed: confirmed)
            } catch {
                throw UserError("Couldn’t confirm acknowledgment. Inspect the job again. \(error.localizedDescription)")
            }
            self.outstandingJobs.removeAll { $0 == record }
            self.status = "Interruption acknowledged • Preview again before syncing"
            self.statusNeedsAttention = true
            self.log.append("Whisk job \(record.id) remains incomplete. The receiver preserved all private files. \(self.status)")
        }
    }

    func dismissReview() {
        review?.job.cancel()
        review = nil
    }

    private func compare(_ plan: SyncPlan, intent: SyncIntent, verify: Bool,
                         leftID: UUID, rightID: UUID) async throws {
        let engine = try WhiskJob()
        let request = try WhiskRequest(plan, intent: intent, verify: verify, left: leftID, right: rightID,
                                       helper: whiskExecutable, thunderbolt: useWhisk)
        let summary = try await engine.compare(request)
        let rows = try await engine.page(offset: 0, limit: WhiskReview.pageSize)
        let review = WhiskReview(job: engine, plan: plan, intent: intent, verify: verify,
                                 leftRevision: leftID, rightRevision: rightID, summary: summary, firstPage: rows)
        _ = try currentRequest(review)
        log.append("Whisk • \(summary.changes.formatted()) changes • \(summary.bytes.formattedFileSize) • \(summary.conflicts) conflicts")
        if intent != .preview && summary.conflicts == 0 && !summary.requiresQuiet {
            if summary.changes == 0 && summary.skipped == 0 {
                status = "No changes needed"
                log.append(status)
                return
            }
            if summary.changes > 0 {
                try await execute(review, consent: WhiskConsent())
                return
            }
        }
        self.review = review
        status = intent == .preview ? "Preview complete • No changes made" : "Review required • No changes made"
    }

    private func currentRequest(_ review: WhiskReview) throws -> WhiskRequest {
        try Task.checkCancellation()
        try requireCurrent(review.leftRevision, review.rightRevision)
        let plan = review.plan
        let liveScope = source.selection.isEmpty ? SyncScope.folder : try source.scope()
        guard source.endpoint == plan.source, destination.endpoint == plan.destination,
              direction == plan.direction, liveScope == plan.scope, checksum == plan.checksum,
              verifyContents == review.verify, (review.intent != .copy && deleteExtras) == (plan.mode == .mirror) else {
            throw UserError("The folders or settings changed. Review the transfer again.")
        }
        let current = try SyncPlan(from: source.endpoint, to: destination.endpoint, mode: plan.mode,
                                   scope: liveScope, direction: direction, checksum: checksum)
        return try WhiskRequest(current, intent: review.intent, verify: verifyContents, left: left.revision,
                                right: right.revision, helper: whiskExecutable, thunderbolt: useWhisk)
    }

    func apply(_ approved: WhiskReview, consent: WhiskConsent = WhiskConsent()) {
        guard !isWorking, let current = review, current.id == approved.id, current.permits(consent) else { return }
        review = nil
        launch(.planning) { try await self.execute(current, consent: consent) }
    }

    private func execute(_ review: WhiskReview, consent: WhiskConsent) async throws {
        guard review.permits(consent) else { throw UserError("Review the changes and confirmations first.") }
        let plan = review.plan, engine = review.job
        let id = try await engine.approve(currentRequest(review), consent: consent)
        try Task.checkCancellation()
        let storage: String
        if plan.destination.host != nil {
            storage = try await engine.prepareUploadStorage()
        } else {
            let store = try recovery.forDestination(plan.destination.dir)
            try store.checkPlacement(plan)
            storage = whiskRoot(try store.openFolder().path)
            try store.checkPlacement(plan)
        }
        let request = try currentRequest(review)
        log.append("Whisk job \(id) • \(plan.destination.machine):\(storage.displayPath)")
        let record = WhiskRecord(id: id, target: plan.destination, recovery: storage)
        outstandingJobs.append(record)
        defaults.set(record.saved, forKey: "lastWhiskJob")
        activity = .transferring
        transferEngine = .whisk
        transferTarget = plan.destination
        updatingExisting = review.summary.requiresQuiet
        transferBytes = review.summary.bytes
        transferStarted = true
        let updates = Task { @MainActor in
            while !Task.isCancelled {
                try await Task.sleep(for: .milliseconds(125))
                guard activity == .transferring else { return }
                if let snapshot = engine.progress(), snapshot.phase != .preparing, snapshot != transferProgress {
                    transferProgress = snapshot
                    transferBytes = snapshot.bytes
                }
            }
        }
        var receipt: WhiskReceipt?
        var receiptJob = engine
        defer {
            updates.cancel()
            transferProgress = nil
            transferEngine = nil
            destination.refresh()
            let complete = receipt?.complete == true
            let skipped = receipt?.skipped ?? []
            let detail = receipt.map {
                "Whisk  ·  \(plan.destination.folderName)  ·  \($0.publishedBytes.formattedFileSize)  ·  \($0.published.formatted()) published  ·  \($0.uncertain) uncertain"
            } ?? "Whisk stopped. Check the destination and job \(id) in the log."
            result = TransferResult(verified: complete, destination: plan.destination, detail: detail,
                                    bytes: receipt?.publishedBytes, elapsed: Date().timeIntervalSince(started),
                                    skippedItems: skipped, skippedCount: receipt?.skippedCount ?? 0,
                                    skippedJob: (receipt?.skippedCount ?? 0) > skipped.count ? receiptJob : nil,
                                    leftRevision: left.revision, rightRevision: right.revision)
            if let receipt { log.reportSkippedItems(receipt, job: receiptJob) }
        }
        do {
            receipt = try await engine.execute(request, recovery: storage)
        } catch {
            // Publication can precede a lost response. Only inspect; never replay.
            if !Task.isCancelled {
                do {
                    receiptJob = try WhiskJob()
                    receipt = try await receiptJob.inspect(plan.destination, recovery: storage, id: id, helper: whiskExecutable)
                } catch {
                    log.append("Could not inspect Whisk job \(id): \(error.localizedDescription)", isError: true)
                }
            }
            if receipt?.complete != true {
                if !(error is CancellationError), case .selection(let names) = plan.scope, names.count == 1 {
                    throw UserError("“\(names[0].displayPath)” • \(error.localizedDescription)")
                }
                throw error
            }
        }
        guard let receipt, receipt.complete else { throw UserError("Whisk could not verify job \(id). Check the destination.") }
        // The same SSH alias and home path can refer to different receivers.
        outstandingJobs.removeAll { $0 == record }
        if !keepSelection, !Task.isCancelled, case .selection = plan.scope,
           source.revision == (plan.direction == .leftToRight ? review.leftRevision : review.rightRevision),
           !receipt.sourceChanged {
            source.clearAfterSync()
        }
        status = "Sync completed"
        log.append("Whisk • \(receipt.published.formatted()) published • \(receipt.publishedBytes.formattedFileSize) • \(receipt.skippedCount) skipped")
        log.append("✓ " + status)
    }

    private func requireCurrent(_ leftID: UUID, _ rightID: UUID) throws {
        guard left.isReady, right.isReady, left.revision == leftID, right.revision == rightID else {
            throw UserError("A folder or selection changed. Review a new preview before syncing.")
        }
    }

    func previewFile(_ item: FileItem, on side: Side) {
        let pane = browser(side)
        guard !locked, pane.isReady, !item.isDirectory, pane.visibleItems.contains(item) else { return }
        filePreview = FilePreview(item: item, side: side, endpoint: pane.endpoint)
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
                self.transferBytes = nil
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
                    log.append("Check the destination and the recovery path in the job log.", isError: true)
                }
            } catch {
                statusNeedsAttention = true
                status = "Operation failed"
                self.error = error.localizedDescription
                log.append("✗ \(error.localizedDescription)", isError: true)
                if transferStarted { log.append("Check the destination and the recovery path in the job log.", isError: true) }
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
        dismissReview()
        dismissInterruption()
        left.stop()
        right.stop()
    }
}
