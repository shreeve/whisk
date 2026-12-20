import Foundation

extension String {
    var withSlash: String { utf8.last == 47 ? self : self + "/" }
    var firstComponent: String { String(decoding: utf8.prefix { $0 != 47 }, as: UTF8.self) }

    /// A single filesystem component. Validate bytes rather than graphemes so a
    /// combining character can't hide a slash or NUL.
    var isItemName: Bool {
        !isEmpty && self != "." && self != ".." && !utf8.contains(47) && !utf8.contains(0)
    }

    var isAbsoluteFolder: Bool {
        utf8.first == 47 && !utf8.contains(0) && !utf8.split(separator: 47).contains {
            $0.elementsEqual("..".utf8) || $0.elementsEqual(".".utf8)
        }
    }

    var isRelativeItemPath: Bool {
        !isEmpty && !utf8.contains(0) && utf8.split(separator: 47, omittingEmptySubsequences: false).allSatisfy {
            !$0.isEmpty && !$0.elementsEqual(".".utf8) && !$0.elementsEqual("..".utf8)
        }
    }

    /// Anchoring also prevents names starting with a filter operator, # or ;
    /// from being parsed as instructions. rsync only interprets backslashes
    /// as escapes when there is a wildcard somewhere in the pattern.
    var rsyncInclusionRule: String {
        guard utf8.contains(where: { "*?[".utf8.contains($0) }) else { return "/" + self }
        var rule = "/"
        for scalar in unicodeScalars {
            if "\\*?[".unicodeScalars.contains(scalar) { rule.append("\\") }
            rule.unicodeScalars.append(scalar)
        }
        return rule
    }
}

/// File identity, independent of path spelling and the volume's case rules.
struct FileID: Hashable, Codable, Sendable {
    let device: dev_t
    let inode: ino_t

    static func read(_ path: String, follow: Bool = false) throws -> FileID? {
        var info = stat()
        let result = follow ? stat(path, &info) : lstat(path, &info)
        if result == 0 { return FileID(device: info.st_dev, inode: info.st_ino) }
        if errno == ENOENT || errno == ENOTDIR { return nil }
        throw UserError("Can't inspect \(path). \(String(cString: strerror(errno)))")
    }
}

/// Include the physical path and the path as browsed. A mirror can remove a
/// symlink that leads to a source even if its target lives outside the mirror.
struct Directory {
    let id: FileID
    let ancestors: Set<FileID>
    let isRoot: Bool

    init(_ path: String) throws {
        guard let physical = realpath(path, nil) else {
            throw UserError("Can't resolve \(path). Refresh the folder and try again.")
        }
        defer { free(physical) }
        guard let resolved = String(validatingCString: physical),
              let id = try FileID.read(resolved), try FileID.read(resolved + "/.", follow: true) == id
        else { throw UserError("The folder \(path) has changed. Refresh it and try again.") }
        self.id = id
        isRoot = resolved == "/"

        var ids = Set<FileID>()
        for var dir in Set([path, resolved]) {
            while !dir.isEmpty {
                if let entry = try FileID.read(dir) { ids.insert(entry) }
                if dir == "/" { break }
                dir = (dir as NSString).deletingLastPathComponent
            }
        }
        ancestors = ids
    }
}

struct FolderPair: Equatable, Sendable {
    let source: FileID?
    let destination: FileID?
    let remoteID: String?

    func checkLocalFolders(of plan: SyncPlan) throws {
        for (endpoint, expected) in [(plan.source, source), (plan.destination, destination)] {
            // SSH endpoints, including loopback aliases, do this check in the
            // server's actual working directory immediately before exec.
            if endpoint.host == nil, let expected, try FileID.read(endpoint.dir, follow: true) != expected {
                throw UserError("The folder “\(endpoint.dir.displayPath)” changed. Preview again.")
            }
        }
    }
}

extension SyncPlan {
    /// Run before preview and again before transfer. The application only syncs
    /// between existing, successfully listed directories.
    func validateFolders(reviewed: RecoveryPaths? = nil) async throws -> FolderPair {
        try Task.checkCancellation()
        let src = source.isLocal ? try Directory(source.dir) : nil
        let dst = destination.isLocal ? try Directory(destination.dir) : nil
        if let src, let dst {
            guard src.id != dst.id else { throw UserError("The source and destination are the same folder.") }
            switch scope {
            case .folder:
                guard !src.ancestors.contains(dst.id), !dst.ancestors.contains(src.id) else {
                    throw UserError("One folder contains the other. Syncing could overwrite the source or copy it into itself.")
                }
            case .recovery(let paths):
                if src.ancestors.contains(dst.id) || dst.ancestors.contains(src.id) {
                    // A selected document in the home folder can be recovered
                    // in Application Support, provided its path cannot reach it.
                    let names = Set(paths.map(\.firstComponent))
                    try protectRecoveryTree(source.dir, names: names, from: dst)
                    try protectRecoveryTree(destination.dir, names: names, from: src)
                }
            case .selection(let names):
                for name in reviewed?.roots ?? names {
                    try Task.checkCancellation()
                    let sourcePath = source.dir.withSlash + name
                    let targetPath = destination.dir.withSlash + name
                    guard let selected = try FileID.read(sourcePath) else {
                        throw UserError("“\(name)” is missing. Refresh the source and select the items again.")
                    }
                    if dst.ancestors.contains(selected) {
                        throw UserError("Can't copy “\(name)” into itself.")
                    }
                    // /Case/CASE copied up one level could land on /Case. Ask
                    // the filesystem, including for intermediate ancestors.
                    if let target = try FileID.read(targetPath), src.ancestors.contains(target) {
                        throw UserError("Copying “\(name)” here could replace its own source folder.")
                    }
                }
            }
        }
        let protectRoot = mode == .mirror && (scope == .folder || isUndo)
        if protectRoot, dst?.isRoot == true {
            throw UserError("Can't mirror an entire folder to the filesystem root.")
        }

        let remote = source.host != nil ? source : destination
        let remoteID = try await remote.host?.identity(in: remote.dir, protectRoot: destination.host != nil && protectRoot)
        return FolderPair(source: src?.id, destination: dst?.id, remoteID: remoteID)
    }

    private func protectRecoveryTree(_ path: String, names: Set<String>, from other: Directory) throws {
        for name in names {
            if let id = try FileID.read(path.withSlash + name), other.ancestors.contains(id) {
                throw UserError("This sync would include PairSync's own recovery files. Choose a narrower selection.")
            }
        }
    }
}

/// A case-sensitive sender can have two files that become one on the receiver.
/// Also catch case-only renames, which can appear as a deletion and an unchanged
/// file in rsync's dry run. Treat unknown remote volume rules conservatively.
struct DestinationNames {
    private static let comparisonLocale = Locale(identifier: "en_US_POSIX")
    private let caseSensitive: Bool
    private var spellings: [String: String] = [:]
    private var overflow: SpellingIndex?

    init(directory: SyncEndpoint) {
        caseSensitive = directory.isLocal && pathconf(directory.dir, _PC_CASE_SENSITIVE) == 1
    }

    mutating func insert(_ name: String) throws {
        // APFS folds forms such as ß/ss and σ/ς that lowercasing misses.
        // String equality also recognizes canonically equivalent Unicode.
        let key = caseSensitive ? name : name.folding(options: .caseInsensitive, locale: Self.comparisonLocale)
        let prior: String?
        if spellings.count < 32_768 {
            prior = spellings.updateValue(name, forKey: key)
        } else if let existing = spellings[key] {
            prior = existing
        } else {
            if overflow == nil { overflow = try SpellingIndex() }
            prior = try overflow?.add(key: key, name: name)
        }
        if let other = prior, !other.utf8.elementsEqual(name.utf8) {
            if other == name {
                throw UserError("“\(name.displayPath)” has two different Unicode spellings. Rename one of the items before syncing.")
            }
            throw UserError("“\(name.displayPath)” and “\(other.displayPath)” may refer to the same destination. Rename one before syncing.")
        }
    }
}

extension SyncEndpoint {
    /// A dry run doesn't open every source file. Avoid starting a destructive run
    /// when the sender already knows that an incoming file can't be read.
    func requireReadable(_ paths: [String]) async throws {
        let unreadable: String?
        if let host {
            unreadable = try await host.paths(paths, in: dir, matching: .unreadable).first
        } else {
            unreadable = try paths.first { path in
                try Task.checkCancellation()
                return access(dir.withSlash + path, R_OK) != 0
            }
        }
        if let unreadable {
            throw UserError("Can't read “\(unreadable)”. Resolve this before deleting or replacing destination items.")
        }
    }
}
