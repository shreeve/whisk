import CWhisk
import Foundation

/// Mirror deletes extras at the destination. Update keeps them.
enum SyncMode: String, CaseIterable, Sendable {
    case mirror = "Mirror"
    case update = "Update"
}

enum SyncDirection: CaseIterable, Sendable {
    case leftToRight, rightToLeft

    var arrow: String { self == .leftToRight ? "→" : "←" }
    var label: String { self == .leftToRight ? "Left to right" : "Right to left" }
}

/// A folder on this Mac or on a connected computer.
struct SyncEndpoint: Equatable, Sendable {
    let host: RemoteHost?
    let dir: String

    init(host: RemoteHost? = nil, dir: String) {
        self.host = host
        self.dir = dir
    }

    var machine: String { host?.name ?? "This Mac" }
    var label: String { "\(machine):\(dir)" }
    var enginePath: String { host?.master?.darwin == false ? dir : whiskRoot(dir) }
}

/// The whole source folder, or the checked names in it.
enum SyncScope: Equatable, Sendable, Encodable {
    case folder
    case selection([String])

    func encode(to encoder: Encoder) throws {
        var value = encoder.singleValueContainer()
        switch self {
        case .folder: try value.encode("all")
        case .selection(let names): try value.encode(names)
        }
    }

    var label: String {
        switch self {
        case .folder: "Entire folder"
        case .selection(let names): names.count == 1 ? "1 selected item" : "\(names.count.formatted()) selected items"
        }
    }
}

/// One transfer: from where, to where, and how.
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
            throw UserError("Whisk can't copy between two remote hosts. Switch one pane to a local folder.")
        }
        guard source.dir.isAbsoluteFolder, destination.dir.isAbsoluteFolder else {
            throw UserError("Choose two folders with absolute paths.")
        }
        switch scope {
        case .folder:
            if mode == .mirror && destination.dir == "/" {
                throw UserError("Whisk can’t sync a whole folder with extras deleted onto the top level of a disk.")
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

    func with(mode: SyncMode) throws -> SyncPlan {
        try SyncPlan(from: source, to: destination, mode: mode, scope: scope, direction: direction, checksum: checksum)
    }

    /// What to type in a terminal to do the same.
    func command(copying: Bool, verify: Bool, thunderbolt: Bool, skippingConflicts: Bool = false) -> String {
        func place(_ endpoint: SyncEndpoint, _ path: String) -> String {
            let text = endpoint.host.map { "\($0.name):\(path)" } ?? path
            let plain = text.utf8.allSatisfy { byte in
                (48...57).contains(byte) || (65...90).contains(byte) || (97...122).contains(byte) || "/._-:@+,".utf8.contains(byte)
            }
            return plain ? text : shellQuote(text)
        }
        func word(_ name: String) -> String { place(SyncEndpoint(dir: "/"), name) }
        var parts = copying ? ["whisk"] : ["whisk", "sync"]
        if !copying && mode == .mirror { parts.append("--delete") }
        if !copying && checksum { parts.append("--checksum") }
        if !copying && skippingConflicts { parts.append("--skip-conflicts") }
        if verify { parts.append("--verify") }
        if !thunderbolt && (source.host ?? destination.host) != nil { parts.append("--ssh") }
        switch scope {
        case .selection(let names) where copying:
            parts += names.map { place(source, source.dir.withSlash + $0) }
            parts.append(place(destination, destination.dir.withSlash))
        case .selection(let names):
            parts += names.map { ($0.hasPrefix("-") ? "--only=" : "--only ") + word($0) }
            fallthrough
        case .folder:
            parts += [place(source, source.dir), place(destination, destination.dir)]
        }
        return parts.joined(separator: " ")
    }
}

// MARK: - Engine requests and responses

/// Foundation presents macOS's two system aliases even after resolving
/// symlinks. Whisk opens every component with O_NOFOLLOW. Do not resolve
/// arbitrary links in a browsed path or any selected name.
func whiskRoot(_ path: String) -> String {
    if path == "/var" || path.hasPrefix("/var/") || path == "/tmp" || path.hasPrefix("/tmp/") {
        return "/private" + path
    }
    return path
}

/// Cache one bundled executable. Recheck identity, size, mtime, and ctime
/// before reuse and after the probe. SSH still checks the peer on every session.
private actor HelperProbe {
    static let shared = HelperProbe()
    private var verified: (path: String, version: FileVersion)?

    func check(_ path: String) async throws {
        try Task.checkCancellation()
        let version = try FileVersion(path, requireRegular: true)
        if let verified, verified.path.utf8.elementsEqual(path.utf8), verified.version == version { return }
        let protocolID = try await Command(path, ["--whisk-engine-protocol"]).run().output()
        guard protocolID == WhiskJob.engineProtocol + "\n",
              try FileVersion(path, requireRegular: true) == version else {
            throw UserError("The bundled Whisk helper does not match this app.")
        }
        verified = (path, version)
    }
}

/// What to compare or copy, as `include/whisk.h` describes it. Review rows never
/// go back to the engine as instructions.
struct WhiskRequest: Encodable, Sendable {
    let source, destination, mode: String
    let scope: SyncScope
    let quick, verify: Bool
    let excluded: [String] = []
    let remote: Peer?

    struct Peer: Encodable, Sendable {
        let host, control, helper, route, direction: String

        init(_ connection: RemoteHost, helper: String, push: Bool, thunderbolt: Bool) throws {
            guard let master = connection.master else {
                throw UserError("Reconnect to \(connection.name) to establish a private SSH connection.")
            }
            try master.check()
            guard helper.isAbsoluteFolder, FileManager.default.isExecutableFile(atPath: helper) else {
                throw UserError("The bundled Whisk helper is unavailable.")
            }
            host = master.address
            control = master.control
            self.helper = helper
            route = thunderbolt && connection.ssh.thunderbolt != nil ? "thunderbolt" : "ssh"
            direction = push ? "push" : "pull"
        }

        func verifyHelper() async throws {
            try await HelperProbe.shared.check(helper)
        }
    }

    init(_ plan: SyncPlan, intent: SyncIntent, verify: Bool,
         helper: String = WhiskJob.installed, thunderbolt: Bool = false) throws {
        guard intent != .copy || plan.scope != .folder else { throw UserError("Review the selection again.") }
        if let host = plan.source.host ?? plan.destination.host {
            remote = try Peer(host, helper: helper, push: plan.destination.host != nil, thunderbolt: thunderbolt)
        } else {
            remote = nil
        }
        source = plan.source.enginePath
        destination = plan.destination.enginePath
        mode = intent == .copy ? "copy" : plan.mode == .mirror ? "mirror" : "update"
        scope = plan.scope
        quick = !plan.checksum
        self.verify = verify
    }

    var json: String { get throws { String(decoding: try JSONEncoder().encode(self), as: UTF8.self) } }
}

/// What a comparison found.
struct WhiskSummary: Decodable, Sendable {
    let rows, deletions, conflicts, skipped, skippedConflicts: Int
    let emptySource: Bool
    /// Something that a person would expect cannot be copied.
    let needsAttention: Bool
    /// Extras that stay although they would be deleted, because something else cannot be copied.
    let kept: Int
    /// File data travels over SSH, also when a direct connection was refused.
    let ssh: Bool
    let counts: [String: Int]
    let bytes: Int64

    var changes: Int { ["Add", "Metadata", "Replace", "Delete"].reduce(0) { $0 + counts[$1, default: 0] } }
    /// Rows worth showing. Everything else is already the same on both sides.
    var different: Int { rows - counts["Skip", default: 0] }
    var extras: Int { deletions > 0 ? deletions : counts["Keep", default: 0] }
    /// Something at the destination is replaced, deleted, or gets new details.
    var changesExisting: Bool { changes > counts["Add", default: 0] }
    /// What a finished sync did, in plain words.
    var tally: String {
        [("Add", "added"), ("Replace", "replaced"), ("Metadata", "with new dates or permissions only"), ("Delete", "deleted")]
            .compactMap { key, words in counts[key].flatMap { $0 > 0 ? "\($0.formatted()) \(words)" : nil } }
            .joined(separator: ", ")
    }
    static let empty = WhiskSummary(rows: 0, deletions: 0, conflicts: 0, skipped: 0, skippedConflicts: 0,
                                    emptySource: false, needsAttention: false, kept: 0, ssh: false, counts: [:], bytes: 0)
    var requiresEmptyConfirmation: Bool { emptySource && deletions > 0 }
}

/// One item in a review.
struct WhiskRow: Decodable, Sendable, Equatable {
    static func label(_ action: String) -> String {
        switch action {
        case "Add": "New"
        case "Metadata": "Details"
        case "Keep": "Extra"
        case "Protect": "Skip"
        case "Skip": "Same"
        default: action
        }
    }

    let path, action, reason: String
    let bytes: Int64
}

struct SkippedItem: Equatable, Sendable, Decodable {
    /// The engine's own words, which already suit a person.
    let path, kind: String

    init(path: String, kind: String) {
        self.path = path
        self.kind = kind
    }

    private static let special = ["named pipe", "Unix socket", "character device", "block device"]
    var description: String {
        "\(Self.special.contains(kind) ? "special file (\(kind))" : kind)  ·  \(path.displayPath)"
    }
}

/// What a finished job did.
struct WhiskOutcome: Decodable, Sendable, Equatable {
    let items: Int
    let bytes: Int64
    let skippedCount, skippedConflicts: Int
    /// The copy lacks something that a person would expect in it.
    let needsAttention, ssh: Bool
    /// Only the last of them, if there are many.
    let skipped: [SkippedItem]
}

/// What the person agreed to. The counts must match the review.
struct WhiskConsent: Sendable {
    var deletions = 0
    var confirmEmpty = false
    var skippedConflicts = 0
}

struct WhiskProgress: Decodable, Sendable, Equatable {
    enum Phase: String, Decodable, Sendable { case preparing = "Preparing", syncing = "Syncing" }
    let phase: Phase
    let items: Int
    let bytes: Int64
    let itemsDone: Int
    let bytesDone: Int64
    /// The folder holding up a comparison, relative to the source.
    var waiting: String? = nil

    var fraction: Double? {
        guard phase == .syncing, items > 0 else { return nil }
        // A tiny file costs about as much as 64 KB of data.
        return (Double(bytesDone) + 65_536 * Double(itemsDone)) / (Double(bytes) + 65_536 * Double(items))
    }

    /// Rounded down, so that it says 100.0% only when everything is there.
    var percent: String? {
        fraction.map { String(format: "%.1f%%", ($0 * 1000).rounded(.down) / 10) }
    }
}

/// One handle per job. Rust serializes access to the state and owns a separate
/// atomic cancellation token. Each queued closure retains this object until return.
final class WhiskJob: @unchecked Sendable {
    static let engineProtocol = WHISK_ENGINE_PROTOCOL
    static let installed = Bundle.main.executableURL?.deletingLastPathComponent()
        .appendingPathComponent("whisk-engine").path ?? ""
    private let handle: OpaquePointer
    private let queue = DispatchQueue(label: "Whisk.job", qos: .userInitiated)

    init() throws {
        guard let handle = whisk_job_new() else { throw UserError("Whisk is unavailable.") }
        self.handle = handle
    }

    deinit {
        // Closing an outstanding remote review can wait for the SSH process.
        let address = UInt(bitPattern: handle)
        queue.async { whisk_job_free(OpaquePointer(bitPattern: address)) }
    }
    func cancel() { whisk_job_cancel(handle) }

    // This snapshot has a lock of its own, so it never waits for the job.
    func progress() -> WhiskProgress? {
        guard let output = whisk_job_progress(handle) else { return nil }
        defer { whisk_free(output) }
        let data = Data(bytes: output, count: strlen(output))
        return try? JSONDecoder().decode(WhiskProgress.self, from: data)
    }

    private struct Failure: Decodable {
        let error: String
        let cancelled: Bool
    }

    private func run<T: Decodable & Sendable>(
        cancelJob: Bool = true,
        _ call: @escaping @Sendable (OpaquePointer) throws -> UnsafeMutablePointer<CChar>?
    ) async throws -> T {
        try await withTaskCancellationHandler {
            try Task.checkCancellation()
            return try await withCheckedThrowingContinuation { continuation in
                queue.async { [self] in
                    continuation.resume(with: Result {
                        guard let output = try call(handle) else { throw UserError("Whisk stopped unexpectedly.") }
                        defer { whisk_free(output) }
                        let data = Data(bytes: output, count: strlen(output))
                        let decoder = JSONDecoder()
                        if let failure = try? decoder.decode(Failure.self, from: data) {
                            if failure.cancelled { throw CancellationError() }
                            throw UserError("Whisk: " + failure.error)
                        }
                        return try decoder.decode(T.self, from: data)
                    })
                }
            }
        } onCancel: { if cancelJob { self.cancel() } }
    }

    func compare(_ request: WhiskRequest) async throws -> WhiskSummary {
        try await request.remote?.verifyHelper()
        return try await run { try whisk_compare($0, request.json) }
    }

    func skipConflicts(_ request: WhiskRequest, count: Int) async throws -> WhiskSummary {
        try await run { try whisk_skip_conflicts($0, request.json, count) }
    }

    func page(offset: Int, limit: Int, action: String = "") async throws -> [WhiskRow] {
        try await run(cancelJob: false) {
            action.isEmpty ? whisk_page($0, offset, limit) : whisk_action_page($0, action, offset, limit)
        }
    }

    struct Candidates: Decodable, Sendable {
        let offset: Int
        let rows: [WhiskRow]
    }

    func candidates(action: String, term: String, offset: Int) async throws -> Candidates {
        try await run(cancelJob: false) { whisk_search_page($0, action, term, offset) }
    }

    /// The end of the list, as an outcome has it.
    func lastSkipped(of summary: WhiskSummary) async throws -> [SkippedItem] {
        guard summary.skipped > 0 else { return [] }
        let limit = WhiskReview.pageSize
        return try await skippedPage(offset: max(0, summary.skipped - limit), limit: limit)
    }

    func skippedPage(offset: Int, limit: Int) async throws -> [SkippedItem] {
        try await run(cancelJob: false) { whisk_skipped_page($0, offset, limit) }
    }

    /// Make the destination match, as reviewed.
    func apply(_ request: WhiskRequest, consent: WhiskConsent) async throws -> WhiskOutcome {
        try await run {
            try whisk_apply($0, request.json, consent.deletions, consent.confirmEmpty ? 1 : 0, consent.skippedConflicts)
        }
    }

    /// Copy new items at once. A name that is taken stays as it is.
    func copy(_ request: WhiskRequest) async throws -> WhiskOutcome {
        try await request.remote?.verifyHelper()
        return try await run { try whisk_copy($0, request.json) }
    }

    /// Ask something about a folder on another computer.
    fileprivate func ask<T: Decodable & Sendable>(
        _ target: SyncEndpoint, helper: String,
        _ call: @escaping @Sendable (OpaquePointer, String, String) -> UnsafeMutablePointer<CChar>?
    ) async throws -> T {
        guard let host = target.host, let master = host.master, target.dir.isAbsoluteFolder else {
            throw UserError("Reconnect and review the folder.")
        }
        let peer = try WhiskRequest.Peer(host, helper: helper, push: false, thunderbolt: false)
        try await peer.verifyHelper()
        try master.check()
        let json = String(decoding: try JSONEncoder().encode(peer), as: UTF8.self)
        let result: T = try await run { call($0, json, target.enginePath) }
        try master.check()
        return result
    }
}

extension RemoteHost {
    struct ListingRow: Decodable, Sendable {
        let name: String
        let directory, symlink: Bool
        let size, seconds, nanos: Int64
        let version: String?
    }

    func list(_ dir: String) async throws -> [FileItem] {
        let rows: [ListingRow] = try await WhiskJob().ask(.init(host: self, dir: dir), helper: ssh.helper) {
            whisk_list($0, $1, $2)
        }
        return try Self.items(rows, in: dir)
    }

    static func items(_ rows: [ListingRow], in dir: String) throws -> [FileItem] {
        var seen = Set<String>()
        return try rows.map { row in
            try Task.checkCancellation()
            guard row.name.isItemName, row.size >= 0, (0..<1_000_000_000).contains(row.nanos),
                  !(row.directory && row.symlink), !(row.directory || row.symlink) || row.version == nil,
                  seen.insert(row.name).inserted else {
                throw UserError("Invalid or ambiguous remote listing. Refresh the folder.")
            }
            let modified = TimeInterval(row.seconds) + TimeInterval(row.nanos) / 1_000_000_000
            return FileItem(path: dir.withSlash + row.name, name: row.name, isDirectory: row.directory,
                            isHidden: row.name.hasPrefix("."), size: row.size,
                            modified: Date(timeIntervalSince1970: modified), remoteVersion: row.version,
                            isSymbolicLink: row.symlink, canPreview: row.version != nil)
        }.sorted(by: FileItem.displayOrder)
    }

    func preview(_ item: FileItem, version: String, in dir: String, output: String, allowLarge: Bool) async throws {
        struct Download: Decodable, Sendable { let bytes: Int64 }
        guard item.name.isItemName, item.size >= 0, version == item.remoteVersion, !version.utf8.contains(0),
              output.isAbsoluteFolder else { throw UserError("Refresh the folder and select a file.") }
        let download: Download = try await WhiskJob().ask(.init(host: self, dir: dir), helper: ssh.helper) {
            whisk_preview($0, $1, $2, item.name, version, UInt64(item.size), allowLarge ? 1 : 0, whiskRoot(output))
        }
        guard download.bytes == item.size else { throw UserError("Incomplete preview download.") }
    }
}

/// A comparison, or a copy about to run, with the job that does the work.
struct WhiskReview: Identifiable {
    let id = UUID()
    let job: WhiskJob
    let plan: SyncPlan
    let intent: SyncIntent
    let verify: Bool
    let leftRevision, rightRevision: UUID
    let summary: WhiskSummary
    let firstPage: [WhiskRow]
    /// The last items that this review leaves out.
    var skipped: [SkippedItem] = []
    var comparisonTime: Duration = .zero
    /// The main window's extras setting when this review began. The preview can choose differently.
    var setting: SyncMode?
    /// One sheet stays open while its review is compared again.
    var presentation = UUID()
    /// The number of extras shown beside the checkbox when someone chose to delete them.
    var requestedDeletions: Int?
    static let pageSize = 256
    /// The engine's name for every row except those already the same.
    static let different = "Different"

    var stopped: String { intent == .copy ? "Copy stopped • Sync to finish" : "Sync stopped • Sync again to finish" }

    /// A kept folder counts once, so its contents appear only after comparing again.
    var extras: Int { summary.extras }

    func permits(_ consent: WhiskConsent) -> Bool {
        summary.conflicts == 0 && summary.changes > 0 && consent.deletions == summary.deletions &&
            consent.skippedConflicts == summary.skippedConflicts &&
            (!summary.requiresEmptyConfirmation || consent.confirmEmpty)
    }
}
