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

/// rsync reports deletions by name alone and rounds timestamps in its output.
/// Keep one stamp per affected entry in the order of the supplied paths.
enum FileVersions: Equatable, Encodable, Sendable {
    case local([FileVersion], folderAccess: String?)
    case remote(String)

    init(_ paths: [String], at endpoint: SyncEndpoint, includeFolderAccess: Bool = false) async throws {
        if let host = endpoint.host, !paths.isEmpty || includeFolderAccess {
            self = .remote(try await host.versions(paths, in: endpoint.dir, includeFolderAccess: includeFolderAccess))
        } else {
            let access = includeFolderAccess ? try Self.folderAccess(endpoint.dir) : nil
            self = .local(try paths.map { name in
                try Task.checkCancellation()
                return try FileVersion(endpoint.dir.withSlash + name)
            }, folderAccess: access)
        }
    }

    func requireMatch(_ current: Self, paths: @autoclosure () -> [String], side: String, at endpoint: SyncEndpoint) throws {
        guard self != current else { return }
        let ordered = paths()
        if let index = firstDifference(from: current), ordered.indices.contains(index) {
            let path = ordered[index] == "." ? endpoint.dir : ordered[index]
            throw UserError("\(side) item changed: \(path.displayPath) (\(endpoint.machine.displayPath)). Review a new preview before syncing.")
        }
        throw UserError("\(side) changed. Review a new preview before syncing.")
    }

    /// Locate a mismatch only after validation failed. Remote stamps have one
    /// line per path, so avoid splitting a multi-million-entry string.
    private func firstDifference(from other: Self) -> Int? {
        switch (self, other) {
        case let (.local(before, _), .local(after, _)):
            return zip(before, after).enumerated().first { $0.element.0 != $0.element.1 }?.offset
        case let (.remote(before), .remote(after)):
            var row = 0
            for (a, b) in zip(before.utf8, after.utf8) {
                if a != b { return row }
                if a == 10 { row += 1 }
            }
            return row
        default:
            return nil
        }
    }

    /// New siblings change directory timestamps. An undo can preserve them,
    /// but must never silently reset a later change of permissions or ownership.
    private static func folderAccess(_ dir: String) throws -> String {
        var info = stat()
        guard stat(dir, &info) == 0 else { throw UserError("Can't verify access to \(dir.displayPath).") }
        return "\(info.st_mode):\(info.st_uid):\(info.st_gid)"
    }
}
