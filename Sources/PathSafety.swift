import Foundation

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
