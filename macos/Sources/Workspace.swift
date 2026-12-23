import AppKit
import Observation

enum Activity: String {
    case idle = "Ready"
    case previewing = "Preparing preview…"
    case planning = "Planning sync…"
    case transferring = "Syncing…"
    case stopping = "Stopping…"
    case inspecting = "Checking item…"
    case deleting = "Removing item…"
    case naming = "Updating folder…"

    var isPreparing: Bool { self == .previewing || self == .planning }
    var canCancel: Bool { isPreparing || self == .transferring }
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

enum WorkspaceSheet: Identifiable {
    case prompt(SyncPrompt), review(WhiskReview), preview(FilePreview), deletion(Deletion), naming(Naming)

    var id: UUID {
        switch self {
        case .prompt(let value): value.id
        case .review(let value): value.id
        case .preview(let value): value.id
        case .deletion(let value): value.id
        case .naming(let value): value.id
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
    private(set) var sheet: WorkspaceSheet?
    var review: WhiskReview? {
        guard case .review(let review) = sheet else { return nil }
        return review
    }

    func dismissSheet(id: UUID) {
        guard let sheet, sheet.id == id else { return }
        if case .review(let review) = sheet {
            review.job.cancel()
            if activity.isPreparing { cancel() }
            else { status = "Ready" }
        }
        self.sheet = nil
    }

    private(set) var olderJobs: [OlderJob] {
        didSet { defaults.set(olderJobs.map(\.saved), forKey: "outstandingWhiskJobs") }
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
         defaults: UserDefaults = .standard, whiskExecutable: String = WhiskJob.installed) {
        self.whiskExecutable = whiskExecutable
        self.defaults = defaults
        olderJobs = (defaults.array(forKey: "outstandingWhiskJobs") as? [[String: String]] ?? [])
            .compactMap(OlderJob.init(saved:))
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
        if intent == .copy { return copy(plan, since: start) }
        let leftID = left.revision, rightID = right.revision
        let verify = verifyContents
        launch(intent == .preview ? .previewing : .planning, since: start) {
            try Task.checkCancellation()
            self.log.append((intent == .preview ? "Preview" : "Quick sync") + " \(plan.direction.arrow) \(plan.scope.label)")
            self.log.append("\(plan.source.label.displayPath) → \(plan.destination.label.displayPath)")
            try await self.compare(plan, intent: intent, verify: verify, leftID: leftID, rightID: rightID)
        }
    }

    // MARK: - Unfinished jobs from before 0.4

    func showFiles(of job: OlderJob) {
        guard job.host == nil else { return }
        let folder = URL(fileURLWithPath: job.recovery, isDirectory: true)
        if !NSWorkspace.shared.open(folder) {
            error = "The files of this job are no longer at \(job.recovery.displayPath). You can remove it from the list."
        }
    }

    func forget(_ job: OlderJob) {
        olderJobs.removeAll { $0 == job }
        log.append("Removed the job \(job.id) from the list. Its files, if any, are still at \(job.recovery.displayPath)")
    }

    // MARK: - Review and transfer

    private func sampleProgress(_ engine: WhiskJob) -> Task<Void, Never> {
        Task { @MainActor in
            var rate = TransferRate()
            while !Task.isCancelled {
                guard !Task.isCancelled, activity != .stopping else { return }
                if let snapshot = engine.progress() {
                    if snapshot != transferProgress { transferProgress = snapshot }
                    let speed = rate.sample(snapshot, at: .now)
                    if speed != transferRate { transferRate = speed }
                }
                do { try await Task.sleep(for: .milliseconds(125)) } catch { return }
            }
        }
    }

    private func stopProgress(_ updates: Task<Void, Never>) {
        updates.cancel()
        transferProgress = nil
        transferRate = nil
    }

    private func explainRoute(_ request: WhiskRequest, ssh: Bool) {
        guard request.remote?.route == "thunderbolt", ssh else { return }
        log.append("Couldn’t open the direct Thunderbolt connection. Using SSH, which is slower. To allow the direct connection, turn on Whisk in System Settings → Privacy & Security → Local Network, then reopen Whisk.")
    }

    private func compare(_ plan: SyncPlan, intent: SyncIntent, verify: Bool,
                         leftID: UUID, rightID: UUID, replacing previous: WhiskReview? = nil,
                         requestedDeletions: Int? = nil) async throws {
        let engine = try WhiskJob()
        let request = try WhiskRequest(plan, intent: intent, verify: verify,
                                       helper: whiskExecutable, thunderbolt: useThunderboltData)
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
            (intent == .preview ? summary.changes > 0 || summary.extras > 0 : summary.changesExisting)
        let rows = display ? try await engine.page(offset: 0, limit: WhiskReview.pageSize, action: WhiskReview.different) : []
        var review = WhiskReview(job: engine, plan: plan, intent: intent, verify: verify,
                                 leftRevision: leftID, rightRevision: rightID, summary: summary, firstPage: rows)
        review.setting = previous?.setting ?? plan.mode
        review.requestedDeletions = requestedDeletions
        if let previous { review.presentation = previous.presentation }
        let conflicts = summary.conflicts == 0 ? "" : " • \(summary.conflicts.formatted()) in conflict"
        if summary.changes > 0 || summary.conflicts > 0 {
            log.append("To do: \(summary.outcome.isEmpty ? "nothing" : summary.outcome) • \(summary.bytes.formattedFileSize)\(conflicts)")
        }
        if !display && summary.changes > 0 {
            try await transfer(review, consent: WhiskConsent())
            return
        }
        _ = try currentRequest(review)
        guard display else {
            reportMatch(review)
            return
        }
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
        return try WhiskRequest(review.plan, intent: review.intent, verify: verifyContents,
                                helper: whiskExecutable, thunderbolt: useThunderboltData)
    }

    func skipConflicts(_ presented: WhiskReview) {
        guard !isWorking, case .review(let current) = sheet, current.id == presented.id,
              current.summary.conflicts > 0, current.summary.changes > 0 else { return }
        sheet = nil
        launch(.previewing, since: .now - current.comparisonTime) {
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
              current.extras > 0, deleting != (current.plan.mode == .mirror) else { return }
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
        launch(.planning, since: .now - current.comparisonTime) { try await self.transfer(current, consent: consent) }
    }

    private func clearSelection(after review: WhiskReview) {
        guard !keepSelection, !Task.isCancelled, case .selection = review.plan.scope,
              source.revision == (review.plan.direction == .leftToRight ? review.leftRevision : review.rightRevision) else { return }
        source.clearAfterSync()
    }

    private func reportMatch(_ review: WhiskReview) {
        clearSelection(after: review)
        let receipt = WhiskReceipt(items: 0, bytes: 0, skippedCount: 0, skippedConflicts: 0, needsAttention: false,
                                   ssh: false, skipped: [])
        let done = TransferResult(intent: review.intent, destination: review.plan.destination, receipt: receipt,
                                  elapsed: (ContinuousClock.now - operationStart) / .seconds(1), skippedJob: nil,
                                  leftRevision: left.revision, rightRevision: right.revision, reviewed: review.summary)
        result = done
        status = done.title
        log.append("✓ \(status) • \(done.detail)")
    }

    /// Copy new items at once. The engine leaves any name that already exists alone.
    private func copy(_ plan: SyncPlan, since start: ContinuousClock.Instant) {
        do {
            let review = WhiskReview(job: try WhiskJob(), plan: plan, intent: .copy, verify: verifyContents,
                                     leftRevision: left.revision, rightRevision: right.revision, summary: .empty, firstPage: [])
            transfer = review
            launch(.transferring, since: start) {
                self.log.append("Copy \(plan.direction.arrow) \(plan.scope.label)")
                self.log.append("\(plan.source.label.displayPath) → \(plan.destination.label.displayPath)")
                try await self.transfer(review, consent: WhiskConsent())
            }
        } catch {
            self.error = error.localizedDescription
        }
    }

    /// The command line that does what this window is set to do now.
    var command: String? {
        guard left.isReady, right.isReady else { return nil }
        let summary = selectionSummary
        guard let scope = summary.count == 0 ? .folder : try? source.scope(),
              let plan = try? SyncPlan(from: source.endpoint, to: destination.endpoint, mode: mode(for: summary.intent),
                                       scope: scope, direction: direction, checksum: checksum) else { return nil }
        return command(plan, intent: summary.intent)
    }

    private func command(_ plan: SyncPlan, intent: SyncIntent, skippingConflicts: Bool = false) -> String {
        plan.command(copying: intent == .copy, verify: verifyContents, thunderbolt: useThunderboltData,
                     skippingConflicts: skippingConflicts)
    }

    func command(for review: WhiskReview) -> String {
        command(review.plan, intent: review.intent, skippingConflicts: review.summary.skippedConflicts > 0)
    }

    private func transfer(_ review: WhiskReview, consent: WhiskConsent) async throws {
        guard review.intent == .copy || review.permits(consent) else {
            throw UserError("Review the changes and confirmations first.")
        }
        let engine = review.job, plan = review.plan
        activity = .transferring
        transfer = review
        log.append("In Terminal: \(command(for: review).displayPath)")
        let updates = sampleProgress(engine)
        let receipt: WhiskReceipt
        do {
            defer { stopProgress(updates) }
            let request = try currentRequest(review)
            receipt = review.intent == .copy ? try await engine.copy(request) : try await engine.apply(request, consent: consent)
            explainRoute(request, ssh: receipt.ssh)
        } catch {
            destination.refresh()
            throw error
        }
        let elapsed = (ContinuousClock.now - operationStart) / .seconds(1)
        if !receipt.needsAttention { clearSelection(after: review) }
        destination.refresh()
        let done = TransferResult(intent: review.intent, destination: plan.destination, receipt: receipt, elapsed: elapsed,
                                  skippedJob: receipt.skippedCount > receipt.skipped.count ? engine : nil,
                                  leftRevision: left.revision, rightRevision: right.revision, reviewed: review.summary)
        result = done
        log.reportSkippedItems(receipt, job: engine)
        status = receipt.completionTitle(for: review.intent)
        statusNeedsAttention = receipt.needsAttention
        log.append((receipt.needsAttention ? "⚠ " : "✓ ") + "\(status) • \(done.detail)", isError: receipt.needsAttention)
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

    func requestNewFolder(on side: Side) { requestName(for: nil, on: side) }

    func requestRename(_ item: FileItem, on side: Side) {
        if browser(side).visibleItems.contains(item) { requestName(for: item, on: side) }
    }

    private func requestName(for item: FileItem?, on side: Side) {
        let pane = browser(side)
        guard !locked, pane.isReady else { return }
        let revision = pane.revision, endpoint = pane.endpoint, taken = Set(pane.items.map(\.name))
        launch(.inspecting) {
            let request = try await Naming(item, on: side, endpoint: endpoint, revision: revision, taken: taken)
            guard pane.revision == revision else { throw UserError("The folder changed. Try again.") }
            self.sheet = .naming(request)
        }
    }

    func apply(_ presented: Naming, name: String) {
        guard !isWorking, case .naming(let request) = sheet, request.id == presented.id else { return }
        sheet = nil
        let pane = browser(request.side)
        launch(.naming) {
            guard pane.isReady, pane.revision == request.revision, pane.endpoint == request.endpoint else {
                throw UserError("The folder changed. Try again.")
            }
            do {
                let path = try await request.perform(name)
                if let item = request.item { pane.follow(item.path, to: path) }
                pane.refresh(showing: path)
            } catch {
                pane.refresh()
                throw error
            }
            self.status = request.item == nil ? "Created “\(name.displayPath)”" : "Renamed to “\(name.displayPath)”"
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
                status = transfer?.stopped ?? (activity == .previewing ? "Preview cancelled" : "Cancelled • Nothing was changed")
                log.append(status, isError: true)
            } catch {
                statusNeedsAttention = true
                status = transfer?.stopped ??
                    (activity.isPreparing ? "Couldn’t start • Nothing was changed" : "Couldn’t finish • See the log")
                self.error = error.localizedDescription
                log.append("✗ \(error.localizedDescription)", isError: true)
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
