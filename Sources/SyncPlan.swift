import Foundation

enum SyncMode: String, CaseIterable, Sendable {
    case mirror = "Mirror"
    case update = "Update"

    var rsyncFlags: [String] {
        self == .mirror ? ["-haz", "--delete", "--force"] : ["-haz"]
    }
}

enum SyncDirection: CaseIterable, Sendable {
    case leftToRight, rightToLeft

    var arrow: String { self == .leftToRight ? "→" : "←" }
    var label: String { self == .leftToRight ? "Left to right" : "Right to left" }
}

struct SyncEndpoint: Equatable, Sendable {
    let host: RemoteHost?
    let dir: String

    init(host: RemoteHost? = nil, dir: String) {
        self.host = host
        self.dir = dir
    }

    var machine: String { host?.name ?? "This Mac" }
    var label: String { "\(machine):\(dir)" }
    var rsyncPath: String { host?.rsyncTarget ?? dir.withSlash }
    var isLocal: Bool { host?.isThisMac ?? true }
}

enum SyncScope: Equatable, Sendable {
    case folder
    case selection([String])
    /// Exact relative paths, including parents, from a reviewed sync.
    case recovery([String])

    var label: String {
        switch self {
        case .folder: "Entire folder"
        case .selection(let names): names.count == 1 ? "1 selected item" : "\(names.count.formatted()) selected items"
        case .recovery: "Affected paths only"
        }
    }
}

/// A validated request owns both endpoints and the exact scope. No later operation
/// needs to consult a live pane to determine which paths to pass to rsync.
struct SyncPlan: Equatable, Sendable {
    let source: SyncEndpoint
    let destination: SyncEndpoint
    let mode: SyncMode
    let direction: SyncDirection
    let scope: SyncScope
    let checksum: Bool
    let sparseFiles: Bool

    init(from source: SyncEndpoint, to destination: SyncEndpoint, mode: SyncMode, scope: SyncScope,
         direction: SyncDirection = .leftToRight, checksum: Bool = false, sparseFiles: Bool = true) throws {
        guard source.host == nil || destination.host == nil else {
            throw UserError("rsync can't copy between two remote hosts. Switch one pane to a local folder.")
        }
        guard source.dir.isAbsoluteFolder, destination.dir.isAbsoluteFolder else {
            throw UserError("Choose two folders with absolute paths.")
        }
        switch scope {
        case .folder:
            if mode == .mirror && destination.dir == "/" {
                throw UserError("Can't mirror an entire folder to the filesystem root.")
            }
        case .selection(let names):
            guard !names.isEmpty, names.allSatisfy(\.isItemName), Set(names).count == names.count else {
                throw UserError("The selection is invalid. Refresh the source and select the items again.")
            }
        case .recovery(let paths):
            guard paths.allSatisfy(\.isRelativeItemPath), mode != .mirror || destination.dir != "/" else {
                throw UserError("Invalid recovery paths. Inspect the saved files in Finder.")
            }
        }
        self.source = source
        self.destination = destination
        self.mode = mode
        self.direction = direction
        self.scope = scope
        self.checksum = checksum
        self.sparseFiles = sparseFiles
    }

    var isUndo: Bool {
        if case .recovery = scope { return mode == .mirror }
        return false
    }

    var title: String { isUndo ? "Undo Last Sync" : "Sync \(direction.arrow) \(scope.label)" }

    /// Preview the requested scope. A confirmed transfer narrows it to the
    /// reviewed paths and the parents needed to reach them.
    func command(dryRun: Bool, deletionLimit: Int = 0, folders: FolderPair? = nil,
                 reportProgress: Bool = false, reviewed: RecoveryPaths? = nil, excluding: Set<String> = [],
                 pruning: [String] = [], beforeTransfer: (@Sendable () throws -> Void)? = nil) -> Command {
        var args = mode.rsyncFlags + ["--itemize-changes", "--out-format=PS|%i|%l|%M|%n"]
        // --force exposes children displaced by a folder-to-file replacement
        // without asking rsync to delete unrelated extras. Only enable it on
        // write for a reviewed removal, never for an ordinary addition/update.
        if mode == .update, dryRun || reviewed?.removed.isEmpty == false {
            args.append("--force")
        }
        if checksum { args.append("--checksum") }
        if sparseFiles { args.append("-S") }
        if dryRun {
            // Keep the boundary directory visible for case collisions and
            // attribute checks. Never carry cache filters into a writer.
            for path in pruning {
                args.append("--exclude=/" + path + "/*")
            }
            // -ii also reports unchanged entries. One can collide with a new
            // or deleted entry when the two volumes have different case rules.
            args += ["--dry-run", "--itemize-changes"]
        } else {
            if reportProgress { args += RsyncProgress.options }
            if mode == .mirror, deletionLimit > 0 { args.append("--delete-after") }
            if mode == .mirror || reviewed?.removed.isEmpty == false { args.append("--max-delete=\(deletionLimit)") }
        }
        let remote = source.host != nil ? source : destination
        if let host = remote.host { args += host.rsyncOptions(in: remote.dir, matching: folders?.remoteID) }
        let input: Data?
        var manifest: Command.FileArgument?
        let remaining = reviewed?.all.filter { !excluding.contains($0) }
        switch (scope, remaining) {
        case (.selection, let included?) where mode == .update && reviewed?.removed.isEmpty == true
            && remote.host?.rsync != .system:
            // A flat exact membership list avoids one wildcard match per approved
            // path per directory entry. No recursive parent can acquire new children.
            args += ["--no-recursive", "--dirs", "--relative", "--from0", "--files-from=-"]
            input = included.lazy.map { "./" + $0 }.nulDelimited
        case (.selection(let names), _):
            // --files-from changes -a's recursion default. Prefix ./ to protect
            // leading # and ; from comment parsing. Don't sync the parent metadata.
            args += ["-r", "--no-relative", "--from0"]
            let roots = (remaining?.filter(\.isItemName) ?? names).lazy.map { "./" + $0 }.nulDelimited
            // --files-from already limits the top level. Repeating those
            // names as filter rules would cost a linear search per file.
            let children = remaining?.lazy.filter { !$0.isItemName }.map(\.rsyncInclusionRule).nulDelimited
            if let children, !children.isEmpty {
                manifest = ("--files-from=", roots)
                args.append("--include-from=-")
                input = children
            } else {
                args.append("--files-from=-")
                input = roots
            }
            if reviewed != nil { args.append("--exclude=/*/**") }
        case (.folder, nil):
            input = nil
        case (_, let included?), (.recovery(let included), nil):
            // A deletion count alone can't protect a new arrival. The same
            // anchored rules limit the sender and protect unlisted receiver paths.
            args += ["--from0", "--include-from=-", "--exclude=*"]
            input = included.lazy.map(\.rsyncInclusionRule).nulDelimited
        }
        args += [source.rsyncPath, destination.rsyncPath]
        return Command(rsyncTool, args, input: input, fileArgument: manifest) {
            // Recheck after preparing stdin, immediately before spawning rsync.
            try folders?.checkLocalFolders(of: self)
            try beforeTransfer?()
        }
    }
}

enum RsyncBinary: String, Sendable {
    case homebrew = "/opt/homebrew/bin/rsync"
    case macports = "/opt/local/bin/rsync"
    case system = "/usr/bin/rsync"
}

let rsyncTool = [RsyncBinary.homebrew, .macports].map(\.rawValue)
    .first(where: FileManager.default.isExecutableFile) ?? RsyncBinary.system.rawValue

func requireRsync() throws {
    guard rsyncTool != "/usr/bin/rsync" else {
        throw UserError("PairSync requires rsync 3. Install it with Homebrew (brew install rsync) or MacPorts.")
    }
}
