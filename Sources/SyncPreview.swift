import Foundation

struct FileChange: Equatable, Sendable {
    enum Kind: String, CaseIterable, Sendable {
        case delete = "Delete"
        case replace = "Replace"
        case update = "Update"
        case add = "Add"
        case metadata = "Metadata"
    }

    var kind: Kind
    let path: String
    let displayPath: String
    let flags: String
    let size: Int64
    let modified: String

    var isDirectory: Bool { path.hasSuffix("/") }
    var isSpecial: Bool {
        let type = flags.dropFirst().first
        return flags == "*device" || type == "S" || type == "D"
    }
    var isLink: Bool { flags.dropFirst().first == "L" }
    var unchanged: Bool { flags.hasSuffix("         ") }
    var transfersFile: Bool { flags.dropFirst().first == "f" && kind != .metadata }
    var name: String { isDirectory ? String(path.dropLast()) : path }

    /// Match --out-format=PS|%i|%l|%M|%n. Older remote receivers report deletions
    /// without honoring the format. Never silently drop an unrecognized change.
    init(_ line: Substring) throws {
        let invalid = UserError("Can't interpret this rsync preview line. \(line.prefix(160))")
        let rawName: String
        // An unprivileged rsync receiver reports devices outside --out-format.
        // Require a literal, validated path and an independent lstat before skipping.
        let skipped = "skipping non-regular file \""
        if line.hasPrefix(skipped), line.hasSuffix("\"") {
            kind = .add
            flags = "*device"
            size = 0
            modified = ""
            rawName = String(line.dropFirst(skipped.count).dropLast())
        } else if line.hasPrefix("*deleting ") {
            kind = .delete
            flags = "*deleting"
            size = 0
            modified = ""
            rawName = String(line.dropFirst("*deleting ".count))
        } else {
            guard line.hasPrefix("PS|") else { throw invalid }
            let fields = line.utf8.dropFirst(3).split(separator: 124, maxSplits: 3, omittingEmptySubsequences: false)
                .map { String(decoding: $0, as: UTF8.self) }
            guard fields.count == 4, fields[0].count == 11, let length = Int64(fields[1]), length >= 0 else { throw invalid }
            flags = fields[0]
            size = length
            modified = fields[2]
            rawName = fields[3]
            if flags == "*deleting  " {
                kind = .delete
            } else if flags.hasSuffix("+++++++++") {
                kind = .add
            } else if flags.hasPrefix(".") {
                kind = .metadata
            } else if let first = flags.first, "<>ch".contains(first) {
                kind = .update
            } else {
                throw invalid
            }
        }
        path = try rsyncName(rawName[...], legacyDeletion: flags == "*deleting")
        displayPath = path.displayPath
        guard (path == "./" && kind == .metadata) || name.isRelativeItemPath
        else { throw invalid }
    }
}

struct SyncPreview: Equatable, Sendable {
    let plan: SyncPlan
    let folders: FolderPair
    let changes: [FileChange]
    let counts: [FileChange.Kind: Int]
    /// Logical sizes of regular files rsync will write, before compression
    /// or delta matching. Filters never change this approved total.
    let transferBytes: Int64
    let transferFiles: Int
    let skippedItems: [SkippedItem]
    let paths: RecoveryPaths
    let sourceVersions: FileVersions
    let destinationVersions: FileVersions
    private(set) var checkBeforeDeleting = false

    var deletions: Int { counts[.delete, default: 0] }
    var replacements: Int { counts[.replace, default: 0] }
    var hasDestructiveChanges: Bool { deletions + replacements > 0 }
    var transferSummary: String {
        let count = transferFiles == 1 ? "1 file" : "\(transferFiles.formatted()) files"
        return "\(transferBytes.formattedFileSize) in \(count)"
    }

    /// Check identities and metadata for the approved entries without asking
    /// rsync to enumerate and compare the trees a second time.
    func verifiedCommand(excluding: Set<String> = [], beforeTransfer: (@Sendable () throws -> Void)? = nil) async throws -> Command {
        guard !changes.isEmpty else { throw UserError("There are no changes to apply.") }
        if checkBeforeDeleting {
            try await plan.source.requireReadable(changes.filter(\.transfersFile).map(\.name))
        }
        let reportProgress = transferBytes > 0 ? await RsyncProgress.supported.value : false
        // No parent stamp protects a top-level addition in a selection or Undo.
        if plan.scope != .folder, !paths.rootChanged {
            try await plan.destination.requireVacant(paths.added.filter(\.isItemName))
        }
        let current = try await plan.versions(of: paths)
        let root = plan.scope == .folder || paths.rootChanged ? ["."] : []
        try sourceVersions.requireMatch(current.source, paths: root + paths.incoming, side: "Source", at: plan.source)
        try destinationVersions.requireMatch(current.destination, paths: root + paths.before, side: "Destination", at: plan.destination)
        guard try await plan.validateFolders(reviewed: paths) == folders else {
            throw UserError("A folder changed. Review a new preview before syncing.")
        }
        return plan.command(dryRun: false, deletionLimit: deletions, folders: folders,
                            reportProgress: reportProgress, reviewed: paths, excluding: excluding, beforeTransfer: beforeTransfer)
    }
}

struct SkippedItem: Equatable, Sendable {
    enum Kind: String, Sendable {
        case pipe = "named pipe"
        case socket = "Unix socket"
        case character = "character device"
        case block = "block device"
    }

    let path: String
    let kind: Kind
    var description: String { "\(kind.rawValue)  ·  \(path.displayPath)" }
}

extension SyncEndpoint {
    // Confirm only rsync's S and D entries. Never follow links, open a device,
    // or forgive a missing regular file during checksum verification.
    func specialItems(_ paths: [String]) async throws -> [SkippedItem] {
        guard !paths.isEmpty else { return [] }
        let changed = UserError("A special file changed during comparison. Refresh the folder.")
        let kinds: [SkippedItem.Kind]
        if let host {
            let check = #"""
            for p do
              if [ -L "$p" ]; then exit 1
              elif [ -p "$p" ]; then printf p
              elif [ -S "$p" ]; then printf s
              elif [ -c "$p" ]; then printf c
              elif [ -b "$p" ]; then printf b
              else exit 1; fi
            done
            """#
            let script = try host.checkedDirectory(dir) + "\nxargs -0 sh -c \(shellQuote(check)) sh"
            let output = try await host.shell(script, input: paths.nulDelimited)
            guard output.utf8.count == paths.count else { throw changed }
            kinds = try output.map {
                switch $0 {
                case "p": return .pipe
                case "s": return .socket
                case "c": return .character
                case "b": return .block
                default: throw changed
                }
            }
        } else {
            kinds = try paths.map { path in
                try Task.checkCancellation()
                var info = stat()
                guard lstat(dir.withSlash + path, &info) == 0 else { throw changed }
                switch info.st_mode & S_IFMT {
                case S_IFIFO: return .pipe
                case S_IFSOCK: return .socket
                case S_IFCHR: return .character
                case S_IFBLK: return .block
                default: throw changed
                }
            }
        }
        return zip(paths, kinds).map { SkippedItem(path: $0, kind: $1) }.sorted { $0.path < $1.path }
    }

    func requireVacant(_ names: [String]) async throws {
        if let name = try await existingPaths(names).min() {
            throw UserError("Destination item appeared: \(name.displayPath) (\(machine.displayPath)). Review a new preview before syncing.")
        }
    }

    func existingPaths(_ names: [String]) async throws -> Set<String> {
        if let host { return try await host.paths(names, in: dir, matching: .existing) }
        return try Set(names.filter { name in
            try Task.checkCancellation()
            return try FileID.read(dir.withSlash + name) != nil
        })
    }
}

extension SyncPlan {
    fileprivate func versions(of paths: RecoveryPaths) async throws -> (source: FileVersions, destination: FileVersions) {
        // Parent stamps catch a new occupant of a previously absent path.
        // Selections omit the root so unrelated siblings can change freely.
        let root = scope == .folder || paths.rootChanged ? ["."] : []
        async let incoming = FileVersions(root + paths.incoming, at: source)
        async let outgoing = FileVersions(root + paths.before, at: destination)
        return try await (incoming, outgoing)
    }

    func preview(optionalDeletions: Bool = false) async throws -> SyncPreview {
        try requireRsync()
        let folders = try await validateFolders()
        let result = try await command(dryRun: true, folders: folders).run()
        let output = try (source.host ?? destination.host).map { try result.sshOutput(for: $0.name) } ?? result.output()
        var changes: [FileChange] = []
        var specials = [String]()
        var deleted = Set<String>()
        var newDirectories = Set<String>()
        var names = DestinationNames(directory: destination)
        let allowed: Set<String>? = if case .recovery(let paths) = scope { Set(paths) } else { nil }
        let selected: Set<String>? = if case .selection(let items) = scope { Set(items) } else { nil }
        for line in output.split(separator: "\n") {
            try Task.checkCancellation()
            let change = try FileChange(line)
            if let allowed, change.name != ".", !allowed.contains(change.name) {
                throw UserError("Recovery stopped because rsync included an unexpected path, “\(change.displayPath)”.")
            }
            if let selected, change.name != ".", !selected.contains(change.name.firstComponent) {
                throw UserError("The preview included an unselected path, “\(change.displayPath)”. Refresh the folder.")
            }
            // openrsync can report the same deletion twice for a type replacement.
            if change.kind == .delete, !deleted.insert(change.path).inserted { continue }
            try names.insert(change.name)
            if change.isSpecial { specials.append(change.name) }
            if change.unchanged { continue }
            if change.kind == .add, change.isDirectory { newDirectories.insert(change.name) }
            changes.append(change)
        }

        // A special entry replacing a folder also produces proposed deletions for its
        // children. Keep the entire destination subtree out of the reviewed set.
        let skipped: [SkippedItem]
        if case .recovery = scope {
            skipped = [] // Restore exactly what was archived.
        } else {
            skipped = try await source.specialItems(specials)
        }
        if !skipped.isEmpty {
            let protected = Set(skipped.map(\.path))
            changes.removeAll { change in
                if protected.contains(change.name) { return true }
                guard change.kind == .delete else { return false }
                var parent = change.name.utf8[...]
                while let slash = parent.lastIndex(of: 47) {
                    parent = parent[..<slash]
                    if protected.contains(String(decoding: parent, as: UTF8.self)) { return true }
                }
                return false
            }
        }

        // rsync's +++++++++ means a new object of this type. A different type may
        // already occupy that path. Never probe through a link being replaced.
        let candidates = changes.compactMap { change -> String? in
            guard change.kind == .add else { return nil }
            let name = change.name
            if newDirectories.contains((name as NSString).deletingLastPathComponent) { return nil }
            return name
        }
        let existing = try await destination.existingPaths(candidates)
        var counts: [FileChange.Kind: Int] = [:]
        var bytes: Int64 = 0, files = 0
        for i in changes.indices {
            if changes[i].kind == .add, existing.contains(changes[i].name) {
                changes[i].kind = .replace
            }
            counts[changes[i].kind, default: 0] += 1
            if changes[i].transfersFile {
                let (total, overflow) = bytes.addingReportingOverflow(changes[i].size)
                guard !overflow else { throw UserError("The total file size is too large to represent. Choose fewer items.") }
                bytes = total
                files += 1
            }
        }
        // A review may include deletions the user will never request. In that
        // case check readability only if the destructive command is approved.
        let deferCheck = optionalDeletions && counts[.delete] != nil && counts[.replace] == nil
        if !deferCheck && (counts[.delete] != nil || counts[.replace] != nil) {
            try await source.requireReadable(changes.filter(\.transfersFile).map(\.name))
        }
        // Surface destructive operations first, even when rsync reports them last.
        let groups = Dictionary(grouping: changes, by: \.kind)
        let ordered = FileChange.Kind.allCases.flatMap { groups[$0] ?? [] }
        let paths = RecoveryPaths(ordered)
        let stamps = try await versions(of: paths)
        return SyncPreview(plan: self, folders: folders, changes: ordered, counts: counts,
                           transferBytes: bytes, transferFiles: files, skippedItems: skipped, paths: paths,
                           sourceVersions: stamps.source, destinationVersions: stamps.destination,
                           checkBeforeDeleting: deferCheck)
    }
}

extension SyncPreview {
    /// Derive the default, non-mirroring choice from the same dry run. A deletion
    /// underneath a type replacement is inseparable from that replacement.
    func keepingExtras() async throws -> SyncPreview {
        guard plan.mode == .mirror, !plan.isUndo else { return self }
        let replacements = self.replacements == 0 ? [] : Set(changes.lazy.filter { $0.kind == .replace }.map(\.name))
        let kept = try deletions == 0 ? changes : changes.filter { change in
            try Task.checkCancellation()
            guard change.kind == .delete else { return true }
            guard !replacements.isEmpty else { return false }
            var name = change.name
            while !replacements.contains(name) {
                guard let slash = name.utf8.lastIndex(of: 47) else { return false }
                name = String(decoding: name.utf8[..<slash], as: UTF8.self)
            }
            return true
        }
        let omitted = changes.count - kept.count
        let required = deletions - omitted
        let adjusted = try SyncPlan(from: plan.source, to: plan.destination, mode: .update, scope: plan.scope,
                                    direction: plan.direction, checksum: plan.checksum, sparseFiles: plan.sparseFiles)
        var totals = counts
        totals[.delete] = required == 0 ? nil : required
        let subset = omitted == 0 ? paths : RecoveryPaths(kept)
        let root = plan.scope == .folder || paths.rootChanged ? ["."] : []
        func stamps(_ versions: FileVersions, _ all: @autoclosure () -> [String],
                    _ approved: @autoclosure () -> [String]) -> FileVersions {
            guard omitted > 0 else { return versions }
            let names = root + all()
            let selected = Set(root + approved())
            guard selected.count != names.count else { return versions }
            guard !selected.isEmpty else { return .local([], folderAccess: nil) }
            // Both stat formats have one ordered record per path. Preserve
            // original stamps so an intervening edit cannot enter the review.
            switch versions {
            case .local(let records, let access):
                return .local(zip(names, records).compactMap { selected.contains($0) ? $1 : nil }, folderAccess: access)
            case .remote(let records):
                return .remote(zip(names, records.split(separator: "\n"))
                    .compactMap { selected.contains($0) ? $1 : nil }.joined(separator: "\n"))
            }
        }
        return SyncPreview(plan: adjusted, folders: folders, changes: kept, counts: totals,
                           transferBytes: transferBytes, transferFiles: transferFiles, skippedItems: skippedItems, paths: subset,
                           sourceVersions: stamps(sourceVersions, paths.incoming, subset.incoming),
                           destinationVersions: stamps(destinationVersions, paths.before, subset.before))
    }
}
