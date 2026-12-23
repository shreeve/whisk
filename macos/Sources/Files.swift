import AppKit

extension String {
    @MainActor func copyToPasteboard() {
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(self, forType: .string)
    }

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
        // macOS hides /Volumes, but it is the way to every other drive.
        let hidden = name.utf8.first == 46 || (info.st_flags & UInt32(UF_HIDDEN) != 0 && !(dir == "/" && name == "Volumes"))
        let modified = TimeInterval(info.st_mtimespec.tv_sec) + TimeInterval(info.st_mtimespec.tv_nsec) / 1_000_000_000
        items.append(FileItem(path: dir.withSlash + name, name: name, isDirectory: type == S_IFDIR,
                              isHidden: hidden, size: info.st_size, modified: Date(timeIntervalSince1970: modified),
                              isSymbolicLink: type == S_IFLNK, canPreview: type == S_IFREG))
    }
    return items.sorted(by: FileItem.displayOrder)
}

/// The other drives that Finder shows, by name.
func connectedDrives() -> [URL] {
    let volumes = FileManager.default.mountedVolumeURLs(includingResourceValuesForKeys: nil, options: .skipHiddenVolumes) ?? []
    return volumes.filter { $0.path != "/" }
        .sorted { $0.lastPathComponent.localizedStandardCompare($1.lastPathComponent) == .orderedAscending }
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
