import Foundation

enum SyncMode: String, CaseIterable, Sendable {
    case mirror = "Mirror"
    case update = "Update"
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
    var isLocal: Bool { host?.isThisMac ?? true }
}

enum SyncScope: Equatable, Sendable {
    case folder
    case selection([String])

    var label: String {
        switch self {
        case .folder: "Entire folder"
        case .selection(let names): names.count == 1 ? "1 selected item" : "\(names.count.formatted()) selected items"
        }
    }
}

struct SyncPlan: Equatable, Sendable {
    let source: SyncEndpoint
    let destination: SyncEndpoint
    let mode: SyncMode
    let direction: SyncDirection
    let scope: SyncScope
    let checksum: Bool

    init(from source: SyncEndpoint, to destination: SyncEndpoint, mode: SyncMode, scope: SyncScope,
         direction: SyncDirection = .leftToRight, checksum: Bool = false) throws {
        guard source.host == nil || destination.host == nil else {
            throw UserError("PairSync can't copy between two remote hosts. Switch one pane to a local folder.")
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
        }
        self.source = source
        self.destination = destination
        self.mode = mode
        self.direction = direction
        self.scope = scope
        self.checksum = checksum
    }

    var title: String { "Sync \(direction.arrow) \(scope.label)" }
}
