import AppKit
import Observation

enum Activity: String {
    case idle = "Ready"
    case previewing = "Preparing preview…"
    case preparingCopy = "Preparing copy…"
    case planning = "Planning sync…"
    case inspectingJob = "Inspecting Whisk job…"
    case acknowledging = "Updating recovery files…"
    case transferring = "Syncing…"
    case stopping = "Stopping…"
    case inspecting = "Checking item…"
    case deleting = "Removing item…"

    var isPreparing: Bool { self == .previewing || self == .preparingCopy || self == .planning }
    var canCancel: Bool { isPreparing || self == .transferring || self == .inspectingJob }
}

enum SyncIntent {
    case preview, copy, syncNow

    var actionName: String { self == .copy ? "Copy" : "Sync" }

    static let quickHint = "Option-click copies new items right away. You still review changes to existing items."

    func actionTitle(count: Int, quick: Bool) -> String {
        if count == 0 { return quick ? "Sync Folder Now…" : "Sync Folder…" }
        let items = count == 1 ? "1 item" : "\(count.formatted()) items"
        return "\(actionName) " + items + (quick ? "" : "…")
    }
}

struct SyncPrompt: Identifiable {
    let id = UUID()
    let plan: SyncPlan
    let intent: SyncIntent
    let items: [FileItem]
    let leftRevision: UUID
    let rightRevision: UUID
    let preparationTime: Duration
    /// Items checked only in the receiving folder, by the names also in the source.
    var misplaced: Misplaced? = nil

    struct Misplaced { let checked: Int; let names: [String] }
}

struct InspectionPrompt: Identifiable {
    let id = UUID()
    let target: SyncEndpoint
    let revision: UUID
}

enum WorkspaceSheet: Identifiable {
    case prompt(SyncPrompt), review(WhiskReview), inspection(InspectionPrompt)
    case interruption(InterruptionReview), preview(FilePreview), deletion(Deletion)

    var id: UUID {
        switch self {
        case .prompt(let value): value.id
        case .review(let value): value.id
        case .inspection(let value): value.id
        case .interruption(let value): value.id
        case .preview(let value): value.id
        case .deletion(let value): value.id
        }
    }
}

enum Side: String { case left = "Left", right = "Right" }

/// Buttons and keyboard shortcuts share one workspace until Whisk returns a receipt.
@MainActor @Observable
final class Workspace {
    let left: FileBrowserViewModel
    let right: FileBrowserViewModel
    let log: TransferLog
    @ObservationIgnored private(set) lazy var updates = AppUpdates(workspace: self)
    let recovery: RecoveryStore
    private(set) var sheet: WorkspaceSheet?
    var review: WhiskReview? {
        guard case .review(let review) = sheet else { return nil }
        return review
    }

    func dismissSheet(id: UUID) {
        guard let sheet, sheet.id == id else { return }
        switch sheet {
        case .review(let review):
            review.job.cancel()
            if activity.isPreparing { cancel() }
            else { status = "Ready" }
        case .interruption(let review): review.job.cancel()
        default: break
        }
        self.sheet = nil
    }

    private(set) var outstandingJobs: [WhiskRecord] {
        didSet { defaults.set(outstandingJobs.map(\.saved), forKey: "outstandingWhiskJobs") }
    }
    private(set) var activity = Activity.idle
    private(set) var transfer: WhiskReview?
    var activityTitle: String {
        activity == .transferring && transfer?.intent == .copy ? "Copying…" : activity.rawValue
    }
    private(set) var transferProgress: WhiskProgress?
    private(set) var transferRate: String?
    private var result: TransferResult?
    private(set) var statusNeedsAttention = false
    private(set) var started = Date()
    @ObservationIgnored private var operationStart = ContinuousClock.now
    private(set) var status = "Ready"
    private(set) var direction = SyncDirection.leftToRight
    var error: String?
    /// A saved job that could not be found, which the person can drop from the menu.
    private(set) var forgettable: WhiskRecord?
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
        switch sheet {
        case .prompt(let prompt): dismissSheet(id: prompt.id)
        case .review(let review):
            dismissSheet(id: review.id)
            status = "Settings changed • Preview again"
        default: break
        }
        if activity.isPreparing { cancel() }
    }
    var confirmNewCopies: Bool {
        didSet { defaults.set(confirmNewCopies, forKey: "confirmNewCopies") }
    }
    var keepSelection: Bool {
        didSet { defaults.set(keepSelection, forKey: "keepSelection") }
    }
    var useThunderboltData: Bool {
        didSet {
            defaults.set(useThunderboltData, forKey: "useWhisk")
            if oldValue != useThunderboltData { invalidateReview() }
        }
    }
    @ObservationIgnored private let defaults: UserDefaults
    private let whiskExecutable: String
    @ObservationIgnored private var job: Task<Void, Never>?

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
        confirmNewCopies = defaults.bool(forKey: "confirmNewCopies")
        keepSelection = defaults.bool(forKey: "keepSelection")
        useThunderboltData = defaults.object(forKey: "useWhisk") as? Bool ?? true
        left = FileBrowserViewModel(path: leftPath, showHidden: showHidden)
        right = FileBrowserViewModel(path: rightPath, showHidden: showHidden)
    }

    var isWorking: Bool { activity != .idle }
    var locked: Bool {
        isWorking || updates.installing || left.editingConnection || right.editingConnection ||
            sheet != nil || showingSettings || error != nil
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

    /// Both panes can share one login, so close it only with the last of them.
    func disconnect(_ side: Side) {
        let pane = browser(side), other = side == .left ? right : left
        if let master = pane.remote?.master, other.remote?.master?.control != master.control { master.close() }
        pane.disconnect()
    }

    func chooseDirection(_ value: SyncDirection) {
        guard !locked else { return }
        result = nil
        direction = value
    }

    /// Finder items dropped on a pane choose what to show or select. A drop
    /// never starts a transfer. The destination opens the dropped folder; the
    /// source selects the items themselves, so dropping a folder copies it whole.
    func drop(_ urls: [URL], on side: Side) -> Bool {
        let pane = browser(side)
        guard !locked, pane.remote == nil, !urls.isEmpty, urls.allSatisfy(\.isFileURL) else { return false }
        let keys: Set<URLResourceKey> = [.isDirectoryKey, .isVolumeKey]
        let info = urls.map { try? $0.resourceValues(forKeys: keys) }
        if urls.count == 1, info[0]?.isDirectory == true, pane === destination || info[0]?.isVolume == true {
            pane.open(urls[0].path)
            return true
        }
        let parents = Set(urls.map { $0.deletingLastPathComponent().path })
        guard pane === source, let parent = parents.first, parents.count == 1,
              info.allSatisfy({ $0 != nil && $0?.isVolume != true }) else { return false }
        pane.reveal(Set(urls.map(\.lastPathComponent)), in: parent) { [weak self] in
            self?.error = "Some dropped items are hidden or no longer in that folder. Show hidden files or select them again."
        }
        return true
    }

    // MARK: - Selection and consent

    func preview(direction requested: SyncDirection? = nil) {
        start(direction: requested, intent: .preview)
    }

    // The label and Copy confirmation use only the listings already on screen.
    // The transfer still checks the actual destination before writing anything.
    var sourceSummary: String {
        let selection = source.displayedSelection
        guard !selection.isEmpty else { return "all of \(source.displayedEndpoint.folderName)" }
        if selection.count > 1 { return "\(selection.count.formatted()) items" }
        return source.visibleItems.first { selection.contains($0.id) }?.name.displayPath ?? "1 item"
    }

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

    func syncNow() {
        start(direction: nil, intent: .syncNow)
    }

    private func start(direction requested: SyncDirection?, intent: SyncIntent, skippingConfirmation: Bool = false) {
        let begin = ContinuousClock.now
        guard canPreview else { return }
        // A login can drop while the window sits idle. Read the folder again
        // on a new one, then carry on with the same request.
        if let pane = [left, right].first(where: { $0.remote?.connectionLost == true }) {
            pane.refresh { [weak self] in
                self?.start(direction: requested, intent: intent, skippingConfirmation: skippingConfirmation)
            }
            return
        }
        result = nil
        if let requested { direction = requested }
        do {
            let items = source.selection.isEmpty ? [] : try source.checkedItems()
            let scope: SyncScope = items.isEmpty ? .folder : .selection(items.map(\.name))
            let plan = try SyncPlan(from: source.endpoint, to: destination.endpoint,
                                    mode: mode(for: intent), scope: scope, direction: direction, checksum: checksum)
            // A preview changes nothing, so it can open at once, unless checked items disappeared.
            // Checks in the receiving folder do nothing, so they are probably a mistake.
            let checked = scope == .folder ? destination.visibleItems.filter { destination.selection.contains($0.id) }.map(\.name) : []
            let expands = scope == .folder && (intent == .syncNow || source.selectionNeedsReview || !checked.isEmpty)
            if expands || (intent == .copy && confirmNewCopies && !skippingConfirmation) {
                sheet = .prompt(SyncPrompt(plan: plan, intent: intent, items: items,
                                           leftRevision: left.revision, rightRevision: right.revision,
                                           preparationTime: .now - begin,
                                           misplaced: checked.isEmpty ? nil : .init(checked: checked.count, names: checked.filter { name in
                                               source.visibleItems.contains { $0.name == name }
                                           })))
            } else {
                prepareReview(plan, intent: intent, since: begin)
            }
        } catch {
            self.error = error.localizedDescription
        }
    }

    private func mode(for intent: SyncIntent) -> SyncMode {
        intent != .copy && deleteExtras ? .mirror : .update
    }

    // Validate against the captured plan without rebuilding its selection index.
    private func matches(_ plan: SyncPlan, intent: SyncIntent, setting: SyncMode? = nil, leftID: UUID, rightID: UUID) -> Bool {
        guard left.isReady, right.isReady, left.revision == leftID, right.revision == rightID,
              source.endpoint == plan.source, destination.endpoint == plan.destination,
              direction == plan.direction, checksum == plan.checksum, mode(for: intent) == setting ?? plan.mode else { return false }
        if source.selection.isEmpty { return plan.scope == .folder }
        return (try? source.scope()) == plan.scope
    }

    func confirm(_ presented: SyncPrompt, dontAskAgain: Bool = false) {
        guard case .prompt(let prompt) = sheet, prompt.id == presented.id else { return }
        let start = ContinuousClock.now - prompt.preparationTime
        sheet = nil
        guard !locked, matches(prompt.plan, intent: prompt.intent, leftID: prompt.leftRevision, rightID: prompt.rightRevision) else {
            error = "The folders or settings changed. Review the transfer again."
            return
        }
        if prompt.intent == .copy && dontAskAgain { confirmNewCopies = false }
        prepareReview(prompt.plan, intent: prompt.intent, since: start)
    }

    /// Check the same names in the source instead, and preview those.
    func moveChecks(_ presented: SyncPrompt) {
        guard case .prompt(let prompt) = sheet, prompt.id == presented.id, let names = prompt.misplaced?.names, !names.isEmpty else { return }
        sheet = nil
        guard canPreview else { return }
        source.deselectAll()
        for item in source.visibleItems where names.contains(item.name) { source.toggle(item) }
        destination.deselectAll()
        preview()
    }

    private func prepareReview(_ plan: SyncPlan, intent: SyncIntent, since start: ContinuousClock.Instant) {
        let leftID = left.revision, rightID = right.revision
        let verify = verifyContents
        if intent == .copy, !verify {
            return copy(plan, since: start, leftID: leftID, rightID: rightID)
        }
        let preparation: Activity = switch intent {
        case .copy: .preparingCopy
        case .preview: .previewing
        case .syncNow: .planning
        }
        launch(preparation, since: start) {
            try Task.checkCancellation()
            self.log.append((intent == .preview ? "Preview" : intent == .copy ? "Copy" : "Quick sync") + " \(plan.direction.arrow) \(plan.scope.label)")
            self.log.append("\(plan.source.label.displayPath) → \(plan.destination.label.displayPath)")
            try await self.compare(plan, intent: intent, verify: verify, leftID: leftID, rightID: rightID)
        }
    }

    // MARK: - Recovery

    func showRecoveryFiles() {
        do {
            guard NSWorkspace.shared.open(try recovery.openFolder()) else {
                throw UserError("Couldn't open the recovery folder in Finder.")
            }
        } catch { self.error = error.localizedDescription }
    }

    var lastJob: WhiskRecord? {
        (defaults.dictionary(forKey: "lastWhiskJob") as? [String: String]).flatMap(WhiskRecord.init(saved:))
    }

    /// Only verified transfers, and jobs from earlier versions, keep records.
    var keepsRecords: Bool { verifyContents || !outstandingJobs.isEmpty || lastJob != nil }

    func dismissError() {
        error = nil
        forgettable = nil
    }

    func forget(_ record: WhiskRecord) {
        outstandingJobs.removeAll { $0 == record }
        log.append("Removed job \(record.id) from the list. Its files, if any, were left in place: \(record.recovery.displayPath)")
    }

    func inspectLastJob() {
        guard !locked else { return }
        guard let record = lastJob else {
            error = "There is no saved Whisk job to inspect."
            return
        }
        inspectJob(record)
    }

    func manageLastJob(_ prompt: InspectionPrompt) {
        guard case .inspection(let current) = sheet, current.id == prompt.id, let record = lastJob else { return }
        sheet = nil
        inspectJob(record, manageCompleted: true)
    }

    func requestInspection() {
        guard !locked, destination.isReady else { return }
        sheet = .inspection(InspectionPrompt(target: destination.endpoint, revision: destination.revision))
    }

    func inspectJob(id: String, prompt: InspectionPrompt) {
        guard case .inspection(let current) = sheet, current.id == prompt.id else { return }
        sheet = nil
        guard destination.isReady, destination.revision == current.revision, destination.endpoint == current.target,
              WhiskRecord.validID(id) else {
            error = "Check the destination and enter the 32-digit hexadecimal job ID again."
            return
        }
        inspect(id: id.lowercased(), target: current.target, saved: nil, manageCompleted: true)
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

    func inspectJob(_ record: WhiskRecord, manageCompleted: Bool = false) {
        guard !locked else { return }
        do {
            inspect(id: record.id, target: try receiver(record), saved: record, manageCompleted: manageCompleted)
        } catch {
            if record.host == nil { offerToForget(record) }
            self.error = error.localizedDescription
        }
    }

    private func offerToForget(_ record: WhiskRecord?) {
        forgettable = record.flatMap { outstandingJobs.contains($0) ? $0 : nil }
    }

    private func inspect(id: String, target: SyncEndpoint, saved: WhiskRecord?, manageCompleted: Bool) {
        // A saved locator alone cannot distinguish Copy from Sync.
        let intent = result?.id == id && result?.destination == target ? result?.intent : nil
        launch(.inspectingJob) {
            var found = false
            defer { if !found, !Task.isCancelled { self.offerToForget(saved) } }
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
            let info = try await job.recoveryInfo()
            found = true
            try Task.checkCancellation()
            if receipt.complete {
                self.status = receipt.skippedCount == 0 ? "Whisk job completed" : receipt.completionTitle(for: intent)
            } else if info.archived {
                self.status = "Archived interruption • Job incomplete"
            } else if receipt.pending {
                self.status = receipt.uncertain == 0 ? "Interrupted job • All entries accounted for" : "Interrupted job • Uncertain changes"
            } else {
                self.status = "Incomplete Whisk job • Check the destination"
            }
            self.statusNeedsAttention = !receipt.complete || receipt.needsReview
            self.log.append("\(self.status) • \(receipt.publicationSummary) • \(receipt.staged) staged • \(receipt.uncertain) uncertain • \(receipt.skippedCount) skipped",
                            isError: !receipt.complete)
            self.log.reportSkippedItems(receipt, job: job)
            self.log.append("\(info.path.displayPath) • Journal: \(info.journalBytes.exactFileSize) • \(info.retainedCount) retained: \(info.retainedBytes.exactFileSize) logical")
            if receipt.complete || info.archived {
                self.outstandingJobs.removeAll { $0 == record }
                if receipt.complete && !manageCompleted {
                    // Only a visible management review may keep recovery authority.
                    job.cancel()
                    return
                }
            }
            if receipt.pending && !self.outstandingJobs.contains(record) { self.outstandingJobs.append(record) }
            self.sheet = .interruption(InterruptionReview(job: job, record: record, target: target, receipt: receipt, info: info))
        }
    }

    func acknowledge(_ review: InterruptionReview, confirmed: Bool) {
        manage(review, operation: .acknowledge, confirmed: confirmed)
    }

    func manage(_ review: InterruptionReview, operation: RecoveryOperation, confirmed: Bool) {
        guard !isWorking, case .interruption(let current) = sheet, current.id == review.id,
              confirmed, current.operation == operation else { return }
        sheet = nil
        launch(.acknowledging) {
            defer { current.job.cancel() }
            let record = current.record
            guard (operation == .dispose || self.outstandingJobs.contains(record)),
                  try self.receiver(record) == current.target else {
                throw UserError("The receiver changed. Inspect the job again.")
            }
            do {
                switch operation {
                case .acknowledge:
                    try await current.job.acknowledge(id: record.id, confirmed: confirmed)
                case .archive:
                    try await current.job.archiveUncertain(id: record.id, confirmed: confirmed)
                case .dispose:
                    try await current.job.disposeCompleted(id: record.id, confirmed: confirmed)
                }
            } catch {
                if operation == .dispose {
                    throw UserError("Couldn’t confirm receipt deletion. Check the recovery folder. \(error.localizedDescription)")
                }
                throw UserError("Couldn’t confirm the recovery action. Inspect the job again. \(error.localizedDescription)")
            }
            self.outstandingJobs.removeAll { $0 == record }
            if operation == .dispose {
                if self.lastJob == record { self.defaults.removeObject(forKey: "lastWhiskJob") }
                self.status = "Completed job receipt deleted"
                self.log.append("\(self.status) • \(current.info.path.displayPath)")
                return
            }
            self.status = operation == .archive
                ? "Uncertain job archived • Preview again before syncing"
                : "Interruption acknowledged • Preview again before syncing"
            self.statusNeedsAttention = true
            self.log.append("Whisk job \(record.id) remains incomplete. The receiver preserved all private files. \(self.status)")
            if let archive = current.info.archive { self.log.append("Archive: \(archive.displayPath)") }
        }
    }

    // MARK: - Whisk review and execution

    private func sampleProgress(_ engine: WhiskJob) -> Task<Void, Never> {
        Task { @MainActor in
            // A short folder copy can finish streaming between regular samples.
            // Look for its first bytes during the first 125 ms of execution.
            var startup = transfer?.summary.streaming == true ? 5 : 0
            var rate = TransferRate()
            while !Task.isCancelled {
                guard !Task.isCancelled, activity != .stopping else { return }
                if let snapshot = engine.progress() {
                    if snapshot != transferProgress { transferProgress = snapshot }
                    let speed = rate.sample(snapshot, at: .now)
                    if speed != transferRate { transferRate = speed }
                }
                if startup > 0, (transferProgress?.processed ?? 0) > 0 { startup = 0 }
                let interval = startup > 0 ? 25 : 125
                if startup > 0 { startup -= 1 }
                do { try await Task.sleep(for: .milliseconds(interval)) } catch { return }
            }
        }
    }

    private func stopProgress(_ updates: Task<Void, Never>) {
        updates.cancel()
        transferProgress = nil
        transferRate = nil
    }

    private func explainRoute(_ request: WhiskRequest, ssh: Bool?) {
        guard request.remote?.route == "thunderbolt", ssh == true else { return }
        log.append("Couldn’t open the direct Thunderbolt connection. Using SSH, which is slower. To allow the direct connection, turn on Whisk in System Settings → Privacy & Security → Local Network, then reopen Whisk.")
    }

    private func compare(_ plan: SyncPlan, intent: SyncIntent, verify: Bool,
                         leftID: UUID, rightID: UUID, replacing previous: WhiskReview? = nil,
                         requestedDeletions: Int? = nil) async throws {
        let engine = try WhiskJob()
        let request = try WhiskRequest(plan, intent: intent, verify: verify, left: leftID, right: rightID,
                                       helper: whiskExecutable, thunderbolt: useThunderboltData, streamCopy: true)
        let summary: WhiskSummary
        do {
            let updates = sampleProgress(engine)
            defer { stopProgress(updates) }
            summary = try await engine.compare(request)
        }
        explainRoute(request, ssh: summary.ssh)
        // An open review always stays a review, even when only additions remain.
        // With nothing to do or decide, say so without opening a window.
        let display = previous != nil || summary.conflicts > 0 ||
            (intent == .preview ? summary.changes > 0 || summary.extras > 0 : summary.requiresQuiet)
        let rows = display ? try await engine.page(offset: 0, limit: WhiskReview.pageSize, action: WhiskReview.different) : []
        var review = WhiskReview(job: engine, plan: plan, intent: intent, verify: verify,
                                 leftRevision: leftID, rightRevision: rightID, summary: summary, firstPage: rows)
        review.setting = previous?.setting ?? plan.mode
        review.requestedDeletions = requestedDeletions
        if let previous { review.presentation = previous.presentation }
        if summary.streaming {
            log.append("Whisk • Copying a new folder while scanning its contents")
        } else {
            let conflicts = summary.conflicts == 0 ? "" : " • \(summary.conflicts.formatted()) in conflict"
            if summary.changes > 0 || summary.conflicts > 0 {
                log.append("To do: \(summary.outcome.isEmpty ? "nothing" : summary.outcome) • \(summary.bytes.formattedFileSize)\(conflicts)")
            }
        }
        if !display && summary.changes > 0 {
            try await execute(review, consent: WhiskConsent())
            return
        }
        _ = try currentRequest(review)
        guard display else {
            reportMatch(review)
            return
        }
        // Only a displayed review crosses two launch() calls. Automatic Copy
        // already includes comparison in its uninterrupted operation clock.
        review.comparisonTime = .now - operationStart
        sheet = .review(review)
        status = intent == .preview ? "Preview complete • No changes made" : "Review required • No changes made"
    }

    private func currentRequest(_ review: WhiskReview) throws -> WhiskRequest {
        try Task.checkCancellation()
        guard verifyContents == review.verify,
              matches(review.plan, intent: review.intent, setting: review.setting, leftID: review.leftRevision, rightID: review.rightRevision) else {
            throw UserError("The folders or settings changed. Review the transfer again.")
        }
        return try WhiskRequest(review.plan, intent: review.intent, verify: verifyContents, left: left.revision,
                                right: right.revision, helper: whiskExecutable, thunderbolt: useThunderboltData, streamCopy: true)
    }

    func skipConflicts(_ presented: WhiskReview) {
        guard !isWorking, case .review(let current) = sheet, current.id == presented.id,
              current.summary.conflicts > 0, current.summary.changes > 0 else { return }
        sheet = nil
        launch(current.intent == .copy ? .preparingCopy : .previewing, since: .now - current.comparisonTime) {
            let updates = self.sampleProgress(current.job)
            defer { self.stopProgress(updates) }
            let summary = try await current.job.skipConflicts(self.currentRequest(current), count: current.summary.conflicts)
            let rows = try await current.job.page(offset: 0, limit: WhiskReview.pageSize, action: WhiskReview.different)
            _ = try self.currentRequest(current)
            guard summary.conflicts == 0, summary.skippedConflicts >= current.summary.conflicts else {
                throw UserError("Incomplete conflict review. Preview again.")
            }
            var reduced = WhiskReview(job: current.job, plan: current.plan, intent: current.intent, verify: current.verify,
                                      leftRevision: current.leftRevision, rightRevision: current.rightRevision,
                                      summary: summary, firstPage: rows,
                                      comparisonTime: .now - self.operationStart)
            reduced.setting = current.setting
            self.sheet = .review(reduced)
            self.status = "Review remaining changes • No changes made"
            self.log.append("Whisk • Remaining changes: \(summary.changes.formatted()) • Skipped because of conflicts: \(summary.skippedConflicts.formatted())")
        }
    }

    /// Compare again with extras deleted or kept, and update the open sheet.
    /// This choice belongs to the review. The main window's setting stays put.
    func reviewExtras(_ presented: WhiskReview, deleting: Bool) {
        guard !isWorking, case .review(let current) = sheet, current.id == presented.id,
              current.intent != .copy, current.extras > 0, deleting != (current.plan.mode == .mirror) else { return }
        launch(.previewing, since: .now - current.comparisonTime) {
            do {
                let plan = try current.plan.with(mode: deleting ? .mirror : .update)
                _ = try self.currentRequest(current)
                self.log.append("Preview • \(deleting ? "Deleting" : "Keeping") extras")
                try await self.compare(plan, intent: current.intent, verify: current.verify,
                                       leftID: current.leftRevision, rightID: current.rightRevision,
                                       replacing: current, requestedDeletions: deleting ? current.extras : nil)
                current.job.cancel()
            } catch {
                self.dismissSheet(id: current.id)
                throw error
            }
        }
    }

    func apply(_ approved: WhiskReview, consent: WhiskConsent = WhiskConsent()) {
        guard !isWorking, case .review(let current) = sheet, current.id == approved.id, current.permits(consent) else { return }
        sheet = nil
        launch(.planning, since: .now - current.comparisonTime) { try await self.execute(current, consent: consent) }
    }

    private func execute(_ review: WhiskReview, consent: WhiskConsent) async throws {
        guard review.permits(consent) else { throw UserError("Review the changes and confirmations first.") }
        let plan = review.plan, engine = review.job
        let id = try await engine.approve(currentRequest(review), consent: consent)
        try Task.checkCancellation()
        if review.onePass { return try await sync(review, id: id) }
        let storage = if plan.destination.host == nil {
            try await recovery.prepare(plan)
        } else {
            try await engine.prepareUploadStorage()
        }
        let request = try currentRequest(review)
        log.append("Whisk job \(id) • \(plan.destination.machine):\(storage.displayPath)")
        let record = WhiskRecord(id: id, target: plan.destination, recovery: storage)
        let previous = defaults.dictionary(forKey: "lastWhiskJob")
        outstandingJobs.append(record)
        defaults.set(record.saved, forKey: "lastWhiskJob")
        activity = .transferring
        transfer = review
        let updates = sampleProgress(engine)
        var receipt: WhiskReceipt?
        var receiptJob = engine
        var unpublished = false
        defer {
            stopProgress(updates)
            let start = operationStart
            let receiptTime = ContinuousClock.now
            destination.refresh { [weak self] in
                guard let self, self.result?.id == id else { return }
                // Keep the final diagnostic or skipped path at the end of
                // the log. The result bar owns elapsed-time updates.
                self.result?.listingElapsed = (ContinuousClock.now - start) / .seconds(1)
            }
            result = TransferResult(intent: review.intent, destination: plan.destination, id: id, receipt: receipt,
                                    receiptElapsed: (receiptTime - start) / .seconds(1),
                                    skippedJob: receipt.flatMap { $0.skippedCount > $0.skipped.count ? receiptJob : nil },
                                    leftRevision: left.revision, rightRevision: right.revision, unpublished: unpublished,
                                    reviewed: review.summary)
            if let receipt { log.reportSkippedItems(receipt, job: receiptJob) }
        }
        do {
            receipt = try await engine.execute(request, recovery: storage)
        } catch {
            let failure = error as? WhiskJob.Failure
            unpublished = failure?.unpublished == true
            if unpublished {
                outstandingJobs.removeAll { $0 == record }
                if defaults.dictionary(forKey: "lastWhiskJob") as? [String: String] == record.saved {
                    defaults.set(previous, forKey: "lastWhiskJob")
                }
            }
            // Publication can precede a lost response. Only inspect; never replay.
            if !unpublished && !Task.isCancelled {
                do {
                    receiptJob = try WhiskJob()
                    receipt = try await receiptJob.checkReceipt(plan.destination, recovery: storage, id: id, helper: whiskExecutable)
                } catch {
                    log.append("Could not inspect Whisk job \(id): \(error.localizedDescription)", isError: true)
                }
            }
            if receipt?.complete != true {
                if failure?.cancelled == true || Task.isCancelled {
                    log.append(error.localizedDescription, isError: true)
                    throw CancellationError()
                }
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
           !receipt.needsReview {
            source.clearAfterSync()
        }
        status = receipt.completionTitle(for: review.intent)
        statusNeedsAttention = receipt.needsReview
        log.append("Whisk • \(receipt.published.formatted()) items changed • \(receipt.publishedBytes.formattedFileSize) • \(receipt.skippedCount) skipped")
        log.append((receipt.needsReview ? "⚠ " : "✓ ") + status, isError: receipt.needsReview)
    }

    private func reportMatch(_ review: WhiskReview) {
        let summary = review.summary
        let receipt = WhiskReceipt(planned: 0, published: 0, staged: 0, uncertain: 0, bytes: 0, publishedBytes: 0,
                                   skippedCount: 0, skippedConflicts: 0, sourceChanged: false, skipped: [],
                                   complete: true, pending: false)
        let done = TransferResult(intent: review.intent, destination: review.plan.destination, id: "", receipt: receipt,
                                  receiptElapsed: (ContinuousClock.now - operationStart) / .seconds(1), skippedJob: nil,
                                  leftRevision: left.revision, rightRevision: right.revision, reviewed: summary)
        result = done
        status = done.title
        log.append("✓ \(status) • \(done.detail)")
    }

    /// Copy new items at once. The engine leaves any name that already exists alone.
    private func copy(_ plan: SyncPlan, since start: ContinuousClock.Instant, leftID: UUID, rightID: UUID) {
        do {
            let review = WhiskReview(job: try WhiskJob(), plan: plan, intent: .copy, verify: false,
                                     leftRevision: leftID, rightRevision: rightID, summary: .empty, firstPage: [])
            transfer = review
            launch(.transferring, since: start) {
                self.log.append("Copy \(plan.direction.arrow) \(plan.scope.label)")
                self.log.append("\(plan.source.label.displayPath) → \(plan.destination.label.displayPath)")
                try await self.sync(review, id: "")
            }
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// One pass. Nothing to recover or inspect afterwards.
    private func sync(_ review: WhiskReview, id: String) async throws {
        let engine = review.job, plan = review.plan
        activity = .transferring
        transfer = review
        let updates = sampleProgress(engine)
        let receipt: WhiskReceipt
        do {
            defer { stopProgress(updates) }
            let request = try currentRequest(review)
            receipt = if review.intent == .copy {
                try await engine.copy(request)
            } else {
                try await engine.execute(request, recovery: recovery.root.path)
            }
            explainRoute(request, ssh: receipt.ssh)
        } catch {
            destination.refresh()
            if (error as? WhiskJob.Failure)?.cancelled == true { throw CancellationError() }
            throw error
        }
        let elapsed = (ContinuousClock.now - operationStart) / .seconds(1)
        if !keepSelection, !Task.isCancelled, case .selection = plan.scope,
           source.revision == (plan.direction == .leftToRight ? review.leftRevision : review.rightRevision),
           !receipt.needsReview {
            source.clearAfterSync()
        }
        destination.refresh()
        let done = TransferResult(intent: review.intent, destination: plan.destination, id: id, receipt: receipt,
                                  receiptElapsed: elapsed,
                                  skippedJob: receipt.skippedCount > receipt.skipped.count ? engine : nil,
                                  leftRevision: left.revision, rightRevision: right.revision,
                                  reviewed: review.summary)
        result = done
        log.reportSkippedItems(receipt, job: engine)
        status = receipt.completionTitle(for: review.intent)
        statusNeedsAttention = receipt.needsReview
        log.append((receipt.needsReview ? "⚠ " : "✓ ") + "\(status) • \(done.detail)", isError: receipt.needsReview)
    }

    // MARK: - Individual file actions

    func previewFile(_ item: FileItem, on side: Side) {
        let pane = browser(side)
        guard !locked, pane.isReady, item.canPreview, pane.visibleItems.contains(item) else { return }
        sheet = .preview(FilePreview(item: item, side: side, endpoint: pane.endpoint))
    }

    func requestDeletion(_ item: FileItem, on side: Side) {
        let pane = browser(side)
        guard !locked, pane.isReady, pane.visibleItems.contains(item) else { return }
        let revision = pane.revision, endpoint = pane.endpoint
        launch(.inspecting) {
            let request = try await Deletion(item: item, on: side, endpoint: endpoint, revision: revision)
            guard pane.revision == revision else { throw UserError("The folder changed. Select the item again.") }
            self.sheet = .deletion(request)
        }
    }

    func remove(_ presented: Deletion) {
        guard !isWorking, case .deletion(let request) = sheet, request.id == presented.id else { return }
        sheet = nil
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

    // MARK: - Operation lifecycle

    private func launch(_ activity: Activity, since start: ContinuousClock.Instant = .now,
                        operation: @escaping @MainActor () async throws -> Void) {
        self.activity = activity
        result = nil
        statusNeedsAttention = false
        // Resume from elapsed machine time across prompts and reviews.
        // Only the native status timer needs a wall-clock date.
        operationStart = start
        started = Date().addingTimeInterval((start - .now) / .seconds(1))
        // An idle Mac would otherwise sleep and drop the connection.
        let awake = ProcessInfo.processInfo.beginActivity(options: .userInitiated, reason: "Whisk is working")
        job = Task {
            defer {
                ProcessInfo.processInfo.endActivity(awake)
                self.transfer = nil
                self.activity = .idle
                job = nil
            }
            do {
                try await operation()
            } catch is CancellationError {
                statusNeedsAttention = true
                if activity == .previewing { status = "Preview cancelled" }
                else if activity == .inspectingJob { status = "Inspection cancelled" }
                else if let transfer, transfer.onePass { status = transfer.stopped }
                else if let transfer {
                    let outcome = result?.unpublished == true ? "Destination unchanged" : "Check for partial changes"
                    status = "\(transfer.intent.actionName) cancelled • \(outcome)"
                } else { status = "Cancelled before transfer • Destination unchanged" }
                log.append(status, isError: true)
            } catch {
                statusNeedsAttention = true
                if let transfer, transfer.onePass { status = transfer.stopped }
                else if result?.unpublished == true { status = "Couldn’t finish • Destination unchanged" }
                else if activity == .inspectingJob || activity == .acknowledging {
                    status = "Job outcome unknown • Inspect again"
                } else if transfer != nil, result?.receipt == nil {
                    status = "Transfer outcome unknown • Inspect the job"
                } else if let receipt = result?.receipt, receipt.pending {
                    status = receipt.uncertain == 0 ? "Interrupted job • All entries accounted for" : "Interrupted job • Uncertain changes"
                } else { status = activity.isPreparing && transfer == nil ? "Couldn’t start • Nothing was changed" : "Couldn’t finish • See the log" }
                self.error = error.localizedDescription
                log.append("✗ \(error.localizedDescription)", isError: true)
            }
            if statusNeedsAttention && transfer != nil && transfer?.onePass != true && result?.unpublished != true && result?.verified != true {
                log.append("Check the destination and the recovery path in the job log.", isError: true)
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
        if let sheet { dismissSheet(id: sheet.id) }
        left.stop()
        right.stop()
        for master in [left, right].compactMap({ $0.remote?.master }) { master.close() }
    }
}
