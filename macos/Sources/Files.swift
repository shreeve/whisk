import Foundation

extension String {
    /// Keep each filename on one line and make direction overrides visible.
    /// Escaped text is for display only. All filesystem operations use raw names.
    var displayPath: String {
        // The common printable ASCII case is already unambiguous.
        if utf8.allSatisfy({ (32...126).contains($0) && $0 != 92 }) { return self }
        var result = ""
        for scalar in unicodeScalars {
            switch scalar {
            case "\\": result += "\\\\"
            case "\n": result += "\\n"
            case "\r": result += "\\r"
            case "\t": result += "\\t"
            default:
                if scalar.properties.isBidiControl || scalar.properties.generalCategory == .control
                    || scalar == "\u{2028}" || scalar == "\u{2029}" {
                    result += "\\u{\(String(scalar.value, radix: 16))}"
                } else {
                    result.unicodeScalars.append(scalar)
                }
            }
        }
        return result
    }
}

/// Compact decimal sizes and rates throughout Whisk. Round before
/// changing prefixes, and retain one more digit for live speeds.
enum Units {
    static let prefixes = ["", "k", "M", "G", "T", "P", "E"]

    static func scale(_ value: Double, unit: String = "B") -> String {
        guard value >= 0, value.isFinite else { return "—" }
        var slot = 0
        var divisor = 1.0
        while value / divisor >= 999.5 && slot + 1 < prefixes.count {
            slot += 1
            divisor *= 1000
        }
        let shown = value / divisor
        guard shown < 999.5 else { return "—" }
        let tenths = Int((value / (divisor / 10)).rounded())
        let digits = slot > 0 && tenths < (unit == "B/s" ? 1000 : 100)
            ? "\(tenths / 10).\(tenths % 10)" : String(Int(shown.rounded()))
        return digits + prefixes[slot] + unit
    }
}

extension Int64 {
    var formattedFileSize: String { Units.scale(Double(self)) }
    var exactFileSize: String { self == 1 ? "1 byte" : "\(formatted()) bytes" }
}

// MARK: - FileItem

/// An entry in a local or remote directory. `path` is absolute on the machine it lives on.
struct FileItem: Identifiable, Hashable, Sendable {
    let path: String
    let name: String
    /// Only a directory entry itself can be opened as a folder.
    let isDirectory: Bool
    /// Dot files, plus local files flagged hidden (like ~/Library).
    let isHidden: Bool
    let size: Int64
    let modified: Date?
    /// The exact Whisk listing version. Remote links and special files have no preview.
    var remoteVersion: String?
    var isSymbolicLink = false
    var canPreview = false

    var id: String { path }

    /// Folders first, then by name as Finder sorts them.
    static func displayOrder(_ a: FileItem, _ b: FileItem) -> Bool {
        if a.isDirectory != b.isDirectory { return a.isDirectory }
        return a.name.localizedStandardCompare(b.name) == .orderedAscending
    }
}

// MARK: - Local files

/// Pin the folder before listing it. A stale row or a replaced ancestor must
/// never redirect navigation, and metadata must describe the link itself.
func listLocal(_ dir: String) async throws -> [FileItem] {
    guard dir.isAbsoluteFolder else { throw UserError("Choose an absolute folder path.") }
    let fd = open(whiskRoot(dir), O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC)
    guard fd >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
    guard let stream = fdopendir(fd) else {
        let error = POSIXError(.init(rawValue: errno) ?? .EIO)
        close(fd)
        throw error
    }
    defer { closedir(stream) }
    var items = [FileItem]()
    while true {
        try Task.checkCancellation()
        errno = 0
        guard let entry = readdir(stream) else {
            guard errno == 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
            break
        }
        let length = Int(entry.pointee.d_namlen)
        let raw = withUnsafeBytes(of: &entry.pointee.d_name) { String(validating: $0.prefix(length), as: UTF8.self) }
        guard let name = raw else { throw UserError("A filename in this folder is not valid UTF-8.") }
        if name == "." || name == ".." { continue }
        var info = stat()
        guard fstatat(fd, name, &info, AT_SYMLINK_NOFOLLOW) == 0 else {
            if errno == ENOENT { continue } // Removed while the folder was read.
            throw POSIXError(.init(rawValue: errno) ?? .EIO)
        }
        let type = info.st_mode & S_IFMT
        let hidden = name.utf8.first == 46 || info.st_flags & UInt32(UF_HIDDEN) != 0
        let modified = TimeInterval(info.st_mtimespec.tv_sec) + TimeInterval(info.st_mtimespec.tv_nsec) / 1_000_000_000
        items.append(FileItem(path: dir.withSlash + name, name: name, isDirectory: type == S_IFDIR,
                              isHidden: hidden, size: info.st_size, modified: Date(timeIntervalSince1970: modified),
                              isSymbolicLink: type == S_IFLNK, canPreview: type == S_IFREG))
    }
    return items.sorted(by: FileItem.displayOrder)
}

// MARK: - Path and identity checks

extension String {
    var withSlash: String { utf8.last == 47 ? self : self + "/" }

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

    init(_ path: String) throws {
        guard let physical = realpath(path, nil) else {
            throw UserError("Can't resolve \(path). Refresh the folder and try again.")
        }
        defer { free(physical) }
        guard let resolved = String(validatingCString: physical),
              let id = try FileID.read(resolved), try FileID.read(resolved + "/.", follow: true) == id
        else { throw UserError("The folder \(path) has changed. Refresh it and try again.") }
        self.id = id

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

/// Detect edits as well as moves, including an in-place edit that preserves
/// length and modification time. Reading a file only changes its access time.
struct FileVersion: Equatable, Codable, Sendable {
    let id: FileID
    let size: off_t
    let modified: time_t
    let modifiedNanos: Int
    let changed: time_t
    let changedNanos: Int

    init(_ path: String, requireRegular: Bool = false) throws {
        var entry = stat()
        guard lstat(path, &entry) == 0, !requireRegular || entry.st_mode & S_IFMT == S_IFREG else {
            throw UserError("Can't verify “\(path.displayPath)”. Please refresh the folder.")
        }
        id = FileID(device: entry.st_dev, inode: entry.st_ino)
        size = entry.st_size
        modified = entry.st_mtimespec.tv_sec
        modifiedNanos = entry.st_mtimespec.tv_nsec
        changed = entry.st_ctimespec.tv_sec
        changedNanos = entry.st_ctimespec.tv_nsec
    }
}

// MARK: - Local recovery folders

struct RecoveryStore: Sendable {
    let root: URL
    private let volume: FileID?

    // Whisk began as PairSync. Keep its folder so existing jobs stay inspectable
    // and both apps share one recovery lock.
    init(root: URL = URL.applicationSupportDirectory.appending(path: "PairSync/Recovery")) {
        self.root = root
        volume = nil
    }

    private init(mount: String, id: FileID) {
        root = URL(fileURLWithPath: mount, isDirectory: true).appending(path: ".pairsync-recovery-\(getuid())")
        volume = id
    }

    /// An exchange needs both names on one filesystem. Use one stable private
    /// directory per account on an attached volume, outside the selected tree.
    func forDestination(_ path: String) throws -> RecoveryStore {
        let target = try Directory(path)
        var parent = root.path
        while try FileID.read(parent) == nil {
            guard parent != "/" else { throw UserError("Recovery storage is unavailable.") }
            parent = (parent as NSString).deletingLastPathComponent
        }
        if try FileID.read(parent)?.device == target.id.device { return self }
        var mount = whiskRoot(path)
        var id = target.id
        while mount != "/" {
            let next = (mount as NSString).deletingLastPathComponent
            guard let ancestor = try FileID.read(next) else { throw UserError("The destination volume changed.") }
            if ancestor.device != id.device { break }
            mount = next
            id = ancestor
        }
        guard mount != "/" else {
            throw UserError("Choose a folder inside the destination volume.")
        }
        return RecoveryStore(mount: mount, id: id)
    }

    // Resolve and check local storage off the UI thread, after approval only.
    @concurrent func prepare(_ plan: SyncPlan) async throws -> String {
        try Task.checkCancellation()
        let store = try forDestination(plan.destination.dir)
        try store.checkPlacement(plan)
        let path = try store.openFolder().path
        try store.checkPlacement(plan)
        return whiskRoot(path)
    }

    func openFolder() throws -> URL {
        if let volume {
            let fd = open(whiskRoot(root.deletingLastPathComponent().path), O_RDONLY | O_DIRECTORY | O_NOFOLLOW_ANY | O_CLOEXEC)
            guard fd >= 0 else { throw UserError("The destination volume is unavailable.") }
            defer { close(fd) }
            var info = stat()
            guard fstat(fd, &info) == 0, FileID(device: info.st_dev, inode: info.st_ino) == volume else {
                throw UserError("The destination volume changed. Preview again.")
            }
            guard mkdirat(fd, root.lastPathComponent, 0o700) == 0 || errno == EEXIST else {
                throw UserError("Cannot create a private recovery folder on this volume: \(String(cString: strerror(errno)))")
            }
        } else {
            try FileManager.default.createDirectory(at: root, withIntermediateDirectories: true,
                                                    attributes: [.posixPermissions: 0o700])
        }
        try checkPrivate(root)
        return root
    }

    func checkPrivate(_ url: URL) throws {
        var info = stat()
        guard lstat(url.path, &info) == 0, info.st_mode & S_IFMT == S_IFDIR,
              info.st_uid == getuid(), info.st_mode & 0o777 == 0o700 else {
            throw UserError("Whisk needs a private recovery folder owned by you at \(url.path.displayPath).")
        }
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
            let folder = try Directory(endpoint.dir)
            let overlap = UserError("This sync would include Whisk’s recovery folder. Choose a narrower selection.")
            if nearest == root && folder.ancestors.contains(storage.id) { throw overlap }
            guard storage.ancestors.contains(folder.id) else { continue }
            let names: Set<String>
            switch plan.scope {
            // The engine never lists the folder at the top of an attached volume.
            case .folder:
                if volume != nil { continue }
                throw overlap
            case .selection(let selected): names = Set(selected)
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
}
