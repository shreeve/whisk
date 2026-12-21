import Foundation

struct RecoveryStore: Sendable {
    let root: URL
    private let volume: FileID?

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
        guard mount != "/", id != target.id else {
            throw UserError("Choose a folder inside the destination volume so Whisk can stage files outside it.")
        }
        return RecoveryStore(mount: mount, id: id)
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
            throw UserError("PairSync needs a private recovery folder owned by you at \(url.path.displayPath).")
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
            let overlap = UserError("This sync would include PairSync's recovery folder. Choose a narrower selection.")
            if nearest == root && folder.ancestors.contains(storage.id) { throw overlap }
            guard storage.ancestors.contains(folder.id) else { continue }
            let names: Set<String>
            switch plan.scope {
            case .folder: throw overlap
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
