import CryptoKit
import Foundation

/// A single list governs the transfer and its recovery copy. Parents let rsync
/// traverse to an affected leaf without copying an unchanged sibling.
struct RecoveryPaths: Codable, Equatable, Sendable {
    let all: [String]
    let added: Set<String>
    let removed: Set<String>
    let rootChanged: Bool

    init(_ changes: [FileChange]) {
        var paths = Set<String>()
        for change in changes where change.name != "." {
            var path = change.name
            while !path.isEmpty && paths.insert(path).inserted {
                guard let slash = path.utf8.lastIndex(of: 47) else { break }
                path = String(decoding: path.utf8[..<slash], as: UTF8.self)
            }
        }
        all = paths.sorted()
        added = Set(changes.filter { $0.kind == .add }.map(\.name))
        removed = Set(changes.filter { $0.kind == .delete }.map(\.name))
        rootChanged = changes.contains { $0.name == "." }
    }

    init(additions: Set<String>, alongside other: RecoveryPaths?) {
        all = additions.union(other?.all ?? []).sorted()
        added = additions.union(other?.added ?? [])
        removed = other?.removed ?? []
        rootChanged = other?.rootChanged ?? false
    }

    var roots: [String] { all.filter(\.isItemName) }
    var before: [String] { all.filter { !added.contains($0) } }
    var incoming: [String] { all.filter { !removed.contains($0) } }
    var after: [String] { (rootChanged ? ["."] : []) + incoming }

    func validate() throws {
        let names = Set(all)
        guard names.count == all.count, all.allSatisfy(\.isRelativeItemPath),
              added.isSubset(of: names), removed.isSubset(of: names), added.isDisjoint(with: removed),
              rootChanged || !all.isEmpty else { throw RecoveryStore.invalid }
    }
}

/// Contains no SSH options or credentials. A remote restore must use a live
/// connection to the original host and match the original directory identity.
struct RecoveryPoint: Codable, Equatable, Sendable {
    let id: UUID
    let created: Date
    let host: String?
    let destination: String
    let directoryID: String
    let paths: RecoveryPaths
    let savedVersions: Data
    var syncedVersions: Data?
    var copiedTrees: CopiedTrees?

    var folder: String { Self.folder(created: created, id: id) }

    static func folder(created: Date, id: UUID) -> String {
        created.ISO8601Format().replacingOccurrences(of: ":", with: "-") + " " + id.uuidString
    }

    func target(using connections: [RemoteHost]) throws -> SyncEndpoint {
        guard let host else { return SyncEndpoint(dir: destination) }
        guard let connection = connections.first(where: { $0.name == host }) else {
            throw UserError("Connect either pane to \(host) before undoing the last sync.")
        }
        return SyncEndpoint(host: connection, dir: destination)
    }
}

struct RecoveryStore: Sendable {
    let root: URL
    init(root: URL = URL.applicationSupportDirectory.appending(path: "PairSync/Recovery")) {
        self.root = root
    }

    static let invalid = UserError("The recovery record is incomplete or has changed. Use Show Recovery Files to inspect the saved copies.")
    private static let changed = UserError("The destination changed after the sync. To keep later edits safe, use Show Recovery Files to restore individual items.")
    private var latest: URL { root.appending(path: "Latest.json") }
    var hasLatest: Bool { FileManager.default.fileExists(atPath: latest.path) }
    func directory(_ point: RecoveryPoint) -> URL { root.appending(path: point.folder) }
    private func record(_ point: RecoveryPoint) -> URL { directory(point).appending(path: "Recovery.json") }
    func archive(_ point: RecoveryPoint) -> SyncEndpoint {
        SyncEndpoint(dir: directory(point).appending(path: "Before").path)
    }

    /// An outer private directory is needed because rsync preserves the
    /// original folder's permissions inside Before.
    func openFolder() throws -> URL {
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true,
                                                attributes: [.posixPermissions: 0o700])
        try checkPrivate(root)
        return root
    }

    private func checkPrivate(_ url: URL) throws {
        var info = stat()
        guard lstat(url.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              info.st_uid == getuid(), info.st_mode & 0o777 == 0o700 else {
            throw UserError("PairSync needs a private recovery folder owned by you at \(url.path.displayPath).")
        }
    }

    func preview(_ plan: SyncPlan, optionalDeletions: Bool = false, progress: ScanProgress.Report? = nil) async throws -> SyncPreview {
        try checkPlacement(plan)
        let index = await ComparisonIndex.prepare(plan, store: self)
        try Task.checkCancellation()
        let filters = index?.pruning ?? []
        let meter = progress.map { ScanMeter(filters.isEmpty ? "Comparing files" : "Comparing changed folders", report: $0) }
        let result = try await plan.preview(optionalDeletions: optionalDeletions, meter: meter, pruning: filters, index: index)
        // No destructive plan is ever authorized by the cache.
        if !filters.isEmpty && result.hasDestructiveChanges {
            return try await plan.preview(optionalDeletions: optionalDeletions, meter: meter)
        }
        return result
    }

    /// Do not create a backup inside either tree being synchronized. An exact
    /// selection in the home folder is fine if it doesn't include the archive.
    func checkPlacement(_ plan: SyncPlan) throws {
        var nearest = root
        var missing: String?
        while try FileID.read(nearest.path) == nil {
            missing = nearest.lastPathComponent
            nearest.deleteLastPathComponent()
        }
        let storage = try Directory(nearest.path)
        for endpoint in [plan.source, plan.destination] where endpoint.isLocal {
            if plan.isUndo && endpoint == plan.source { continue }
            let folder = try Directory(endpoint.dir)
            let overlap = UserError("This sync would include PairSync's recovery folder. Choose a narrower selection.")
            if nearest == root && folder.ancestors.contains(storage.id) { throw overlap }
            guard storage.ancestors.contains(folder.id) else { continue }
            let names: Set<String>
            switch plan.scope {
            case .folder: throw overlap
            case .selection(let selected): names = Set(selected)
            case .recovery(let paths): names = Set(paths.map(\.firstComponent))
            }
            for name in names {
                try Task.checkCancellation()
                if folder.id == storage.id, let missing, name.caseInsensitiveCompare(missing) == .orderedSame {
                    throw overlap
                }
                if let id = try FileID.read(endpoint.dir.withSlash + name), storage.ancestors.contains(id) {
                    throw overlap
                }
            }
        }
    }

    /// A failed or cancelled capture cannot touch the destination. Once this
    /// returns the dated folder survives interruption, even before publication.
    func prepare(_ preview: SyncPreview, undoing original: RecoveryPoint? = nil) async throws -> PreparedSync {
        guard !preview.changes.isEmpty, preview.plan.isUndo == (original != nil) else {
            throw UserError("There are no reviewed changes to save.")
        }
        let lock = try lockForTransfer(preview.plan)
        if let original {
            let expanded = try await verifyUndo(original, at: preview.plan.destination)
            guard preview.plan.source == archive(original),
                  preview.plan.scope == .recovery(expanded.all) else { throw Self.invalid }
        }
        let point = try await capture(preview.plan, folders: preview.folders, paths: preview.paths, preview: preview)
        return PreparedSync(store: self, lock: lock, preview: preview, saved: point, undo: original)
    }

    func lockForTransfer(_ plan: SyncPlan) throws -> FileHandle {
        try Task.checkCancellation()
        try checkPlacement(plan)
        let folder = try openFolder()
        try checkPlacement(plan)
        // Hold an advisory lock across capture, transfer and publication.
        // Closing the descriptor also releases the lock after a crash.
        let fd = open(folder.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw Self.invalid }
        let lock = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        guard flock(fd, LOCK_EX | LOCK_NB) == 0 else {
            throw UserError("Another PairSync transfer is using the recovery folder. Try again when it finishes.")
        }
        return lock
    }

    func capture(_ plan: SyncPlan, folders: FolderPair, paths: RecoveryPaths, preview: SyncPreview? = nil) async throws -> RecoveryPoint {
        let target = plan.destination
        try paths.validate()
        let expected = try folders.id(for: target, source: false)
        let id = UUID(), created = Date()
        let name = RecoveryPoint.folder(created: created, id: id)
        let folder = root.appending(path: name)
        try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        do {
            try checkPrivate(folder)
            let before = folder.appending(path: "Before")
            try FileManager.default.createDirectory(at: before, withIntermediateDirectories: false)
            let saved = SyncEndpoint(dir: before.path)
            let copy = try SyncPlan(from: target, to: saved, mode: .update, scope: .recovery(paths.before),
                                    checksum: true, sparseFiles: plan.sparseFiles)
            let folders = try await copy.validateFolders()
            guard try folders.id(for: target, source: true) == expected else { throw Self.changed }
            if let preview { try seedArchive(preview, in: saved, matching: folders) }
            _ = try await copy.command(dryRun: false, folders: folders).run().output()
            let verification = try await copy.preview()
            guard verification.folders == folders, verification.changes.isEmpty else {
                throw UserError("The saved copy didn't match the destination. No sync started.")
            }
            let stamp = try await fingerprint(["."] + paths.before, at: saved)
            let point = RecoveryPoint(id: id, created: created, host: target.host?.name, destination: target.dir,
                                      directoryID: expected, paths: paths, savedVersions: stamp)
            try JSONEncoder().encode(point).write(to: record(point), options: .atomic)
            return point
        } catch {
            try? FileManager.default.removeItem(at: folder)
            throw error
        }
    }

    /// Seed large local backups with independent copy-on-write files. The same
    /// checksum copy and separate verification still run, including on volumes
    /// without cloning. Never clone a directory or traverse a nested link.
    private func seedArchive(_ preview: SyncPreview, in saved: SyncEndpoint, matching folders: FolderPair) throws {
        guard preview.plan.destination.host == nil, preview.plan.sparseFiles,
              case .local(let versions, _) = preview.destinationVersions,
              let expected = folders.source, let backup = folders.destination,
              expected.device == backup.device else { return }
        let names = preview.paths.before
        // Folder reviews also have a leading version for ".".
        let entries = zip(names, versions.suffix(names.count))
        let candidates = entries.filter { $1.size >= 8 << 20 && $0.isItemName }
        guard !candidates.isEmpty else { return }
        let source = open(preview.plan.destination.dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC)
        guard source >= 0 else { return }
        defer { close(source) }
        var info = stat()
        guard fstat(source, &info) == 0, info.st_dev == expected.device, info.st_ino == expected.inode else { return }
        let archive = open(saved.dir, O_RDONLY | O_DIRECTORY | O_CLOEXEC | O_NOFOLLOW)
        guard archive >= 0 else { return }
        defer { close(archive) }
        guard fstat(archive, &info) == 0, info.st_dev == backup.device, info.st_ino == backup.inode else { return }
        for (name, version) in candidates {
            try Task.checkCancellation()
            guard fstatat(source, name, &info, AT_SYMLINK_NOFOLLOW) == 0, info.st_mode & S_IFMT == S_IFREG else { continue }
            let file = openat(source, name, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
            guard file >= 0 else { continue }
            defer { close(file) }
            guard fstat(file, &info) == 0, info.st_mode & S_IFMT == S_IFREG, info.st_flags == 0,
                  info.st_dev == version.id.device, info.st_ino == version.id.inode else { continue }
            _ = fclonefileat(file, archive, name, 0)
        }
    }

    /// Invalidate the old pointer immediately before rsync can write. Keep
    /// older archives intact, even for a partial or interrupted transfer.
    func begin(undoing original: RecoveryPoint?) throws {
        try Task.checkCancellation()
        if let original { try requireLatest(original) }
        if unlink(latest.path) != 0 && errno != ENOENT {
            throw UserError("Couldn’t update the recovery record. No sync started.")
        }
    }

    func journal(for endpoint: SyncEndpoint) -> URL {
        let peer = endpoint.host?.name ?? ""
        let hash = SHA256.hash(data: Data(peer.utf8)).map { String(format: "%02x", $0) }.joined()
        return root.appending(path: ".stage-" + hash)
    }

    struct PreparedSync: Sendable {
        fileprivate let store: RecoveryStore
        fileprivate let lock: FileHandle
        let preview: SyncPreview
        let saved: RecoveryPoint
        let undo: RecoveryPoint?

        // Only a process holding the recovery lock may retire a previous
        // staging directory. Keep separate journals for disconnected peers.
        var stageJournal: URL { store.journal(for: preview.plan.destination) }
        var snapshotJournal: URL { store.journal(for: preview.plan.source) }

        func beginTransfer() throws {
            try preview.folders.checkLocalFolders(of: preview.plan)
            try withExtendedLifetime(lock) { try store.begin(undoing: undo) }
        }

        func validateForStaging() async throws {
            guard undo == nil else { throw RecoveryStore.invalid }
            try await store.verifyArchive(saved)
            try await preview.validateApprovedPaths()
        }

        func verifiedCommand(excluding staged: Set<String> = []) async throws -> Command {
            if let undo { try await store.verifyUndo(undo, at: preview.plan.destination) }
            try await store.verifyArchive(saved)
            // A capture can take time. Check the affected entries last.
            return try await preview.verifiedCommand(excluding: staged) {
                if staged.isEmpty { try beginTransfer() }
            }
        }

        /// Only publish Undo when rsync succeeded and the comparison is clean.
        /// A failure here never discards the user's dated recovery files.
        func finish(deep: Bool = true, progress: ScanProgress.Report? = nil) async throws {
            defer { withExtendedLifetime(lock) {} }
            let target = preview.plan.destination
            let stamp = try await store.fingerprint(saved.paths.after, at: target)
            // Undo and explicit deep checks always verify content. A regular
            // completion checks metadata and stability without a content reread.
            // Unselected siblings can legitimately differ. A selection also
            // leaves the parent metadata out of its contract.
            let check = try SyncPlan(from: preview.plan.source, to: target, mode: .mirror,
                                     scope: .recovery(saved.paths.all), checksum: deep || undo != nil, sparseFiles: preview.plan.sparseFiles)
            let remaining = try await check.preview(meter: progress.map {
                ScanMeter(check.checksum ? "Comparing checksums" : "Checking metadata", total: saved.paths.after.count, report: $0)
            })
            guard remaining.folders == preview.folders,
                  remaining.changes.allSatisfy({ !saved.paths.rootChanged && $0.name == "." }),
                  try await store.fingerprint(saved.paths.after, at: target) == stamp else {
                throw UserError("The folders or files changed during the transfer. Review the destination again.")
            }
            if undo == nil {
                try await store.complete(saved, stamp: stamp)
            }
        }
    }

    func complete(_ point: RecoveryPoint, stamp: Data) async throws {
        try await verifyArchive(point)
        try Task.checkCancellation()
        var completed = point
        completed.syncedVersions = stamp
        let data = try JSONEncoder().encode(completed)
        try data.write(to: record(point), options: .atomic)
        try data.write(to: latest, options: .atomic)
    }

    func lastSync() throws -> RecoveryPoint {
        try checkPrivate(root)
        guard let data = try? Data(contentsOf: latest),
              let point = try? JSONDecoder().decode(RecoveryPoint.self, from: data),
              point.syncedVersions != nil, point.destination.isAbsoluteFolder,
              point.created.timeIntervalSince1970.isFinite else { throw Self.invalid }
        try point.paths.validate()
        try checkPrivate(directory(point))
        guard (try? Data(contentsOf: record(point))) == data else { throw Self.invalid }
        return point
    }

    private func requireLatest(_ point: RecoveryPoint) throws {
        guard try lastSync() == point else { throw Self.invalid }
    }

    func verifyArchive(_ point: RecoveryPoint) async throws {
        try checkPrivate(root)
        try checkPrivate(directory(point))
        let saved = archive(point)
        guard try FileID.read(saved.dir) == Directory(saved.dir).id,
              try await fingerprint(["."] + point.paths.before, at: saved) == point.savedVersions
        else { throw Self.invalid }
    }

    func undoPreview(using connections: [RemoteHost], sparseFiles: Bool = true) async throws -> (RecoveryPoint, SyncPreview) {
        let point = try lastSync()
        let target = try point.target(using: connections)
        let paths = try await verifyUndo(point, at: target)
        let plan = try SyncPlan(from: archive(point), to: target, mode: .mirror,
                                scope: .recovery(paths.all), checksum: true, sparseFiles: sparseFiles)
        try checkPlacement(plan)
        let preview = try await plan.preview()
        // A deleted path might have reappeared, even with identical contents.
        // Never replace a new occupant, or delete anything outside this sync.
        let additions = Set(preview.changes.filter { $0.kind == .add }.map(\.name))
        let deletions = Set(preview.changes.filter { $0.kind == .delete }.map(\.name))
        guard additions == paths.removed, deletions == paths.added,
              try preview.folders.id(for: target, source: false) == point.directoryID
        else { throw Self.changed }
        return (point, preview)
    }

    @discardableResult
    private func verifyUndo(_ point: RecoveryPoint, at target: SyncEndpoint) async throws -> RecoveryPaths {
        try requireLatest(point)
        try await verifyArchive(point)
        let names = point.paths.after
        guard target.dir == point.destination, target.host?.name == point.host,
              try await target.directoryID() == point.directoryID,
              try await fingerprint(names, at: target) == point.syncedVersions
        else { throw Self.changed }
        guard let trees = point.copiedTrees else { return point.paths }
        guard Set(trees.roots).isSubset(of: point.paths.added) else { throw Self.invalid }
        let descendants = try await trees.expand(at: target, expected: point.directoryID)
        return RecoveryPaths(additions: descendants, alongside: point.paths)
    }

    /// Hash stat records instead of retaining a second copy of a large manifest.
    /// Verification of the backup's contents is a separate rsync checksum pass.
    func fingerprint(_ names: [String], at endpoint: SyncEndpoint) async throws -> Data {
        let versions = try await FileVersions(names, at: endpoint, includeFolderAccess: true)
        let encoder = JSONEncoder()
        encoder.outputFormatting = .sortedKeys
        return Data(SHA256.hash(data: try encoder.encode(versions)))
    }
}

extension FolderPair {
    func id(for endpoint: SyncEndpoint, source isSource: Bool) throws -> String {
        if endpoint.host != nil, let remoteID { return remoteID }
        guard let local = isSource ? source : destination else { throw RecoveryStore.invalid }
        return "\(local.device):\(local.inode)"
    }
}

private extension SyncEndpoint {
    func directoryID() async throws -> String {
        if let host { return try await host.identity(in: dir, protectRoot: true) }
        let folder = try Directory(dir)
        guard !folder.isRoot else { throw RecoveryStore.invalid }
        return "\(folder.id.device):\(folder.id.inode)"
    }
}
