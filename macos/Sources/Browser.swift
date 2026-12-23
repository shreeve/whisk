import Foundation
import Observation

struct FolderFailure: Identifiable {
    let id = UUID()
    let folder: SyncEndpoint
    let detail: String
    let accessDenied: Bool

    init(_ folder: SyncEndpoint, error: Error) {
        self.folder = folder
        detail = error.localizedDescription
        let code = (error as? POSIXError)?.code
        accessDenied = folder.host == nil && ((error as? CocoaError)?.code == .fileReadNoPermission
                                             || code == .EACCES || code == .EPERM)
    }

    var message: String {
        accessDenied ? "Access denied to “\(folder.folderName)”." : "Can’t open “\(folder.folderName)”."
    }
}

/// A listing and its selection always belong to one endpoint. Each navigation
/// invalidates outstanding actions before the first asynchronous operation.
@MainActor @Observable
final class FileBrowserViewModel {
    private(set) var endpoint: SyncEndpoint
    private(set) var items: [FileItem] = [] {
        didSet { nameIndex = nil }
    }
    private var rows: [FileItem] = []
    private(set) var selection: Set<String> = []
    private(set) var selectionNeedsReview = false
    private(set) var revision = UUID()
    private(set) var isLoading = false
    private(set) var showsLoadingIndicator = false
    private(set) var hasListing = false
    private(set) var loadError: FolderFailure?
    private(set) var navigationNotice: FolderFailure?
    private(set) var isConnecting = false
    private(set) var editingConnection = false
    private(set) var connectError: SSHConnectionIssue?
    var hostInput = "" {
        didSet { if oldValue != hostInput { connectError = nil } }
    }

    /// Display only. Navigation invalidates the working set immediately, but
    /// presents the last complete listing until its replacement can be drawn.
    private struct Listing {
        var endpoint: SyncEndpoint
        let items: [FileItem]
        let rows: [FileItem]
        let selection: Set<String>
        let selectionNeedsReview: Bool
        let hiddenCount: Int
    }
    private var previous: Listing? {
        didSet { nameIndex = nil }
    }
    @ObservationIgnored private var nameIndex: Set<String>?
    private var loadingFrom: UUID?
    private var showHidden: Bool
    private var remoteHome = "/"
    @ObservationIgnored private var preferThunderbolt = true
    private var localPath: String
    @ObservationIgnored private var loadTask: Task<Void, Never>?
    @ObservationIgnored private var indicatorTask: Task<Void, Never>?
    @ObservationIgnored private var connectTask: Task<Void, Never>?
    @ObservationIgnored private var anchor: Int?
    @ObservationIgnored private var selectionBeforeRange: Set<String>?

    init(path: String = NSHomeDirectory(), showHidden: Bool = false) {
        endpoint = SyncEndpoint(dir: path)
        localPath = path
        self.showHidden = showHidden
        refresh()
    }

    var remote: RemoteHost? { endpoint.host }
    var path: String { endpoint.dir }
    var home: String { remote == nil ? NSHomeDirectory() : remoteHome }
    var isReady: Bool { !isLoading && !editingConnection && loadError == nil }
    var displayedEndpoint: SyncEndpoint { previous?.endpoint ?? endpoint }
    var displayedItems: [FileItem] { previous?.items ?? items }
    var displayedSelection: Set<String> { previous?.selection ?? selection }
    var visibleItems: [FileItem] { previous?.rows ?? rows }
    var hiddenCount: Int { previous?.hiddenCount ?? (items.count - rows.count) }
    var hasPreviousListing: Bool { previous != nil }
    var folderName: String { displayedEndpoint.folderName }

    /// Build this once per destination listing, including hidden entries.
    /// Only the selected source names need folding when checks change.
    func existingCount(for selectedPaths: Set<String>) -> Int {
        let listing = displayedItems
        let locale = Locale(identifier: "en_US_POSIX")
        func fold(_ name: String) -> String { name.folding(options: .caseInsensitive, locale: locale) }
        let existing = nameIndex ?? Set(listing.lazy.map { fold($0.name) })
        nameIndex = existing
        return selectedPaths.count { path in
            guard let slash = path.utf8.lastIndex(of: 47) else { return true }
            let name = String(decoding: path.utf8[path.utf8.index(after: slash)...], as: UTF8.self)
            return existing.contains(fold(name))
        }
    }

    /// Only the listing that actually preceded this load can still be visible.
    func isDisplaying(_ revision: UUID) -> Bool {
        self.revision == revision || loadingFrom == revision
    }

    /// The list moves its cursor to this item.
    private(set) var shown: String?

    enum Column: String { case name = "Name", size = "Size", modified = "Modified" }
    private(set) var sortColumn: Column = .name
    private(set) var ascending = true

    func sort(by column: Column) {
        guard isReady else { return }
        ascending = column == sortColumn ? !ascending : column == .name
        sortColumn = column
        updateVisibleItems(recheckSelection: false)
    }

    var breadcrumbs: [(name: String, path: String)] {
        var crumbs: [(name: String, path: String)] = []
        var dir = displayedEndpoint.dir
        while dir != "/" && !dir.isEmpty {
            if dir == home { crumbs.append(("~", dir)); break }
            crumbs.append(((dir as NSString).lastPathComponent, dir))
            dir = (dir as NSString).deletingLastPathComponent
        }
        return [("/", "/")] + crumbs.reversed()
    }

    func setShowHidden(_ value: Bool) {
        showHidden = value
        updateVisibleItems()
        revision = UUID()
    }

    private func updateVisibleItems(recheckSelection: Bool = true) {
        resetRange()
        rows = showHidden ? items : items.filter { !$0.isHidden }
        // Both listings arrive in Finder order, folders first. Swift's stable
        // sort preserves this order on ties without repeating localized compares.
        if sortColumn == .name {
            if !ascending {
                let split = rows.firstIndex { !$0.isDirectory } ?? rows.endIndex
                rows[..<split].reverse()
                rows[split...].reverse()
            }
        } else {
            let column = sortColumn, ascending = ascending
            rows.sort { a, b in
                if a.isDirectory != b.isDirectory { return a.isDirectory }
                if column == .size, !a.isDirectory, a.size != b.size {
                    return ascending ? a.size < b.size : a.size > b.size
                }
                if column == .modified, a.modified != b.modified {
                    let left = a.modified ?? .distantPast, right = b.modified ?? .distantPast
                    return ascending ? left < right : left > right
                }
                return false
            }
        }
        if recheckSelection, !selection.isEmpty {
            selection.formIntersection(rows.lazy.map(\.id))
            // Losing the last selection on refresh or hiding dotfiles must not
            // silently turn a targeted transfer into a whole-folder mirror.
            selectionNeedsReview = selection.isEmpty
        }
    }

    func toggle(_ item: FileItem, at position: Int? = nil) {
        guard isReady, let index = position ?? visibleItems.firstIndex(of: item),
              visibleItems.indices.contains(index), visibleItems[index] == item else { return }
        selection.formSymmetricDifference([item.id])
        resetRange(at: index)
        selectionNeedsReview = false
        revision = UUID()
    }

    func resetRange(at index: Int? = nil) {
        anchor = index
        selectionBeforeRange = nil
    }

    /// Grow and shrink from a fixed anchor. Rebuilding from the original set
    /// keeps earlier, separate selections intact when extending additively.
    func selectRange(to index: Int, from cursor: Int, adding: Bool) {
        let start = anchor ?? cursor
        guard isReady, visibleItems.indices.contains(start), visibleItems.indices.contains(index) else { return }
        anchor = start
        if selectionBeforeRange == nil { selectionBeforeRange = selection }
        let bounds = min(start, index)...max(start, index)
        let range = visibleItems[bounds].lazy.map(\.id)
        selection = adding ? (selectionBeforeRange ?? []).union(range) : Set(range)
        selectionNeedsReview = false
        revision = UUID()
    }

    func selectAll() {
        guard isReady, !visibleItems.isEmpty else { return }
        resetRange()
        selection = Set(visibleItems.map(\.id))
        selectionNeedsReview = false
        revision = UUID()
    }

    func deselectAll() {
        resetRange()
        selection = []
        selectionNeedsReview = false
        revision = UUID()
    }

    func clearAfterSync() {
        guard !selection.isEmpty else { return }
        deselectAll()
        // An automatic reset must not widen the next preview to the entire folder.
        selectionNeedsReview = true
    }

    /// Open a folder and check exactly these items. If any is missing, check
    /// nothing and require a fresh choice rather than transfer part of the drop.
    func reveal(_ names: Set<String>, in dir: String, missing: @escaping @MainActor () -> Void) {
        guard !editingConnection, remote == nil else { return }
        load(SyncEndpoint(dir: dir)) { [weak self] in
            guard let self else { return }
            let found = visibleItems.filter { names.contains($0.name) }
            resetRange()
            revision = UUID()
            selection = found.count == names.count ? Set(found.map(\.id)) : []
            selectionNeedsReview = selection.isEmpty
            if selection.isEmpty { missing() }
        }
    }

    func scope() throws -> SyncScope {
        let items = try checkedItems()
        return items.isEmpty ? .folder : .selection(items.map(\.name))
    }

    func checkedItems() throws -> [FileItem] {
        guard isReady else { throw UserError("Wait for the source folder to load.") }
        guard !selectionNeedsReview else {
            throw UserError("The previous selection was cleared. Select items or confirm the entire folder.")
        }
        guard !selection.isEmpty else { return [] }
        let checked = visibleItems.filter { selection.contains($0.id) }
        guard checked.count == selection.count else {
            throw UserError("The selection changed. Refresh and select the items again.")
        }
        return checked
    }

    // MARK: - Navigation

    func open(_ dir: String) {
        guard !editingConnection else { return }
        load(SyncEndpoint(host: remote, dir: dir))
    }

    func refresh() { open(path) }
    /// Fires only after this specific listing is usable. A superseding load,
    /// cancellation, or failed refresh cannot supply a completion time.
    func refresh(whenReady: @escaping @MainActor () -> Void) {
        guard !editingConnection else { return }
        load(endpoint, whenReady: whenReady)
    }
    /// Keep a renamed item checked.
    func follow(_ old: String, to new: String) {
        if selection.remove(old) != nil { selection.insert(new) }
    }

    /// Read the folder again and bring this item into view.
    func refresh(showing path: String) {
        shown = nil
        refresh { [weak self] in self?.shown = path }
    }

    func goUp() { open((path as NSString).deletingLastPathComponent) }
    func goHome() { open(home) }

    /// A failed or cancelled open can return to the former folder. Re-read
    /// that folder before allowing any operation on the displayed items.
    func returnToListing() {
        guard let previous else { return }
        let failure = loadError
        load(previous.endpoint, restoringSelection: true)
        navigationNotice = failure
    }

    func dismissNotice(_ id: UUID) {
        if navigationNotice?.id == id { navigationNotice = nil }
    }

    private func load(_ next: SyncEndpoint, restoringSelection: Bool = false,
                      whenReady: (@MainActor () -> Void)? = nil) {
        loadTask?.cancel()
        indicatorTask?.cancel()
        showsLoadingIndicator = false
        resetRange()
        if !isLoading { loadingFrom = revision }
        revision = UUID()
        if endpoint != next {
            if endpoint.host != next.host {
                // A disconnect must never leave private remote data onscreen.
                previous = nil
                hasListing = false
            } else if previous == nil, hasListing {
                previous = Listing(endpoint: endpoint, items: items, rows: rows, selection: selection,
                                   selectionNeedsReview: selectionNeedsReview, hiddenCount: hiddenCount)
            }
            selection = []
            selectionNeedsReview = false
            items = []
            rows = []
        }
        endpoint = next
        isLoading = true
        loadError = nil
        navigationNotice = nil
        indicatorTask = Task { [weak self] in
            try? await Task.sleep(for: .milliseconds(150))
            guard !Task.isCancelled else { return }
            self?.showsLoadingIndicator = true
        }
        loadTask = Task { [weak self] in
            do {
                let listed = if let host = next.host { try await self?.list(next, on: host) ?? [] }
                             else { try await listLocal(next.dir) }
                try Task.checkCancellation()
                guard let self else { return }
                let next = endpoint
                items = listed
                if restoringSelection, let previous, previous.endpoint == next {
                    selection = previous.selection
                    selectionNeedsReview = previous.selectionNeedsReview
                }
                updateVisibleItems()
                previous = nil
                hasListing = true
            } catch {
                guard let self, !Task.isCancelled else { return }
                items = []
                rows = []
                // A failed return has no other listing to fall back to.
                if let previous, previous.endpoint == endpoint {
                    selectionNeedsReview = previous.selectionNeedsReview || !previous.selection.isEmpty
                    self.previous = nil
                }
                if !selection.isEmpty { selectionNeedsReview = true }
                selection = []
                hasListing = previous != nil
                navigationNotice = nil
                loadError = FolderFailure(endpoint, error: error)
            }
            self?.indicatorTask?.cancel()
            self?.showsLoadingIndicator = false
            self?.loadingFrom = nil
            self?.isLoading = false
            if self?.isReady == true { whenReady?() }
        }
    }

    // MARK: - Connection

    /// Log in again when the connection has dropped, then read the same folder.
    /// Only a listing does this. A transfer keeps the connection it started on.
    private func list(_ next: SyncEndpoint, on host: RemoteHost) async throws -> [FileItem] {
        if !host.connectionLost {
            do { return try await host.list(next.dir) }
            catch {
                try Task.checkCancellation()
                guard host.connectionLost else { throw error }
            }
        }
        var fresh = host
        let home = try await fresh.connect(preferThunderbolt: preferThunderbolt)
        try Task.checkCancellation()
        remoteHome = home
        endpoint = SyncEndpoint(host: fresh, dir: next.dir)
        if let previous { self.previous?.endpoint = SyncEndpoint(host: fresh, dir: previous.endpoint.dir) }
        return try await fresh.list(next.dir)
    }

    func beginConnection() {
        guard remote == nil else { return }
        editingConnection = true
        revision = UUID()
    }

    func connect(ssh: SSH = SSH(), preferThunderbolt: Bool = true) {
        guard remote == nil, !isConnecting else { return }
        beginConnection()
        guard var host = RemoteHost(hostInput.trimmingCharacters(in: .whitespaces), ssh: ssh) else {
            connectError = SSHConnectionIssue(reason: .address)
            return
        }
        isConnecting = true
        self.preferThunderbolt = preferThunderbolt
        connectError = nil
        connectTask = Task { [weak self] in
            do {
                let home = try await host.connect(preferThunderbolt: preferThunderbolt)
                try Task.checkCancellation()
                guard let self else { return }
                isConnecting = false
                editingConnection = false
                localPath = path
                remoteHome = home
                load(SyncEndpoint(host: host, dir: home))
            } catch {
                guard let self, !Task.isCancelled else { return }
                isConnecting = false
                connectError = error as? SSHConnectionIssue
                    ?? SSHConnectionIssue(reason: .other, host: host.name, detail: error.localizedDescription)
            }
        }
    }

    func cancelConnect() {
        connectTask?.cancel()
        isConnecting = false
        editingConnection = false
        connectError = nil
    }

    func disconnect() {
        cancelConnect()
        load(SyncEndpoint(dir: localPath))
    }

    func stop() {
        loadTask?.cancel()
        indicatorTask?.cancel()
        cancelConnect()
    }
}

extension SyncEndpoint {
    var folderName: String { (dir as NSString).lastPathComponent.displayPath }
}
