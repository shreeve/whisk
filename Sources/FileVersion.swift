import Foundation

/// Detect edits as well as moves, including an in-place edit that preserves
/// length and modification time. Reading a file only changes its access time.
struct FileVersion: Equatable, Codable, Sendable {
    let id: FileID
    let size: off_t
    let modified: time_t
    let modifiedNanos: Int
    let changed: time_t
    let changedNanos: Int

    init(_ path: String) throws {
        var entry = stat()
        guard lstat(path, &entry) == 0 else {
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
