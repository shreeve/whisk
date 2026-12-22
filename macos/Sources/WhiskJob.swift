import CWhisk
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
    var enginePath: String { host?.master?.darwin == false ? dir : whiskRoot(dir) }
}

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

/// The only input that crosses the bridge. Review rows never come back as instructions.
struct WhiskRequest: Encodable, Sendable {
    let source, destination, mode: String
    let scope: SyncScope
    let quick, verify: Bool
    let excluded: [String] = []
    let revisions: [UInt64]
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

    init(_ plan: SyncPlan, intent: SyncIntent, verify: Bool, left: UUID, right: UUID,
         helper: String = WhiskJob.installed, thunderbolt: Bool = false, streamCopy: Bool = false) throws {
        if let host = plan.source.host ?? plan.destination.host {
            remote = try Peer(host, helper: helper, push: plan.destination.host != nil, thunderbolt: thunderbolt)
        } else {
            remote = nil
        }
        source = plan.source.enginePath
        destination = plan.destination.enginePath
        // Without verification, one pass needs no separate listing for a new folder.
        if intent == .copy, streamCopy, verify, case .selection(let names) = plan.scope, names.count == 1 {
            // The receiver establishes absence and eligibility under pinned roots.
            mode = "copyTree"
        } else {
            mode = intent == .copy ? "copy" : plan.mode == .mirror ? "mirror" : "update"
        }
        guard intent != .copy || plan.scope != .folder else { throw UserError("Review the selection again.") }
        scope = plan.scope
        quick = !plan.checksum
        self.verify = verify
        // Workspace additionally compares both full UUIDs before each transition.
        revisions = (plan.direction == .leftToRight ? [left, right] : [right, left]).map { id in
            withUnsafeBytes(of: id.uuid) { $0.loadUnaligned(as: UInt64.self) }
        }
    }

    var json: String { get throws { String(decoding: try JSONEncoder().encode(self), as: UTF8.self) } }
}

struct WhiskSummary: Decodable, Sendable {
    let rows, deletions, conflicts, skipped, skippedConflicts, quickMatches: Int
    let quickAvailable, emptySource, streaming: Bool
    /// File data travels over SSH, also when a direct connection was refused.
    var ssh: Bool? = nil
    let counts: [String: Int]
    let bytes: Int64

    var changes: Int { ["Add", "Metadata", "Replace", "Delete"].reduce(0) { $0 + counts[$1, default: 0] } }
    /// Rows worth showing. Everything else is already the same on both sides.
    var different: Int { rows - counts["Skip", default: 0] }
    var extras: Int { deletions > 0 ? deletions : counts["Keep", default: 0] }
    var requiresQuiet: Bool { changes > counts["Add", default: 0] }
    /// What a finished sync did, in plain words.
    var outcome: String {
        [("Add", "added"), ("Replace", "replaced"), ("Metadata", "with new dates or permissions only"), ("Delete", "deleted")]
            .compactMap { key, words in counts[key].flatMap { $0 > 0 ? "\($0.formatted()) \(words)" : nil } }
            .joined(separator: ", ")
    }
    static let empty = WhiskSummary(rows: 0, deletions: 0, conflicts: 0, skipped: 0, skippedConflicts: 0, quickMatches: 0,
                                    quickAvailable: true, emptySource: false, streaming: false, counts: [:], bytes: 0)
    var requiresEmptyConfirmation: Bool { emptySource && deletions > 0 }
}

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
    enum Kind: String, Sendable, Decodable {
        case pipe = "named pipe"
        case socket = "Unix socket"
        case character = "character device"
        case block = "block device"
        case special = "special file"
        case changed = "changed source"
        case missing = "missing source"
        case conflict
        case conflictAlias = "conflict alias"
        // One-pass syncs move past these and list them.
        case gone = "no longer there"
        case denied = "permission denied"
        case taken = "changed at the destination"
        case exists = "already at the destination"
        case failed = "could not copy"

        /// The destination is missing something that a person may want to fix.
        var needsAttention: Bool { [.denied, .taken, .exists, .failed].contains(self) }
        var label: String {
            switch self {
            case .pipe, .socket, .character, .block: "special file (\(rawValue))"
            case .changed: "changed while copying"
            case .missing: "no longer there"
            case .conflictAlias: "linked to a conflict"
            default: rawValue
            }
        }
    }

    let path: String
    let kind: Kind
    var description: String { "\(kind.label)  ·  \(path.displayPath)" }
}

struct WhiskReceipt: Decodable, Sendable, Equatable {
    let planned, published, staged, uncertain: Int
    let bytes, publishedBytes: Int64
    let skippedCount, skippedConflicts: Int
    let sourceChanged: Bool
    let skipped: [SkippedItem]
    let complete, pending: Bool
    /// A copy between Macs sent its data over SSH.
    var ssh: Bool? = nil
    /// Covers every skipped item. `skipped` holds only the last of them.
    var leftOut: Bool? = nil
    var needsReview: Bool {
        sourceChanged || skippedConflicts > 0 || leftOut == true || skipped.contains { $0.kind.needsAttention }
    }

    var publicationSummary: String {
        // An unfinished folder scan can report just the approved root and
        // zero planned bytes. Only the published amounts are certain.
        if !complete && uncertain > 0 && bytes == 0 {
            return "\(published.formatted()) items changed · \(publishedBytes.exactFileSize)"
        }
        return "\(published.formatted()) of \(planned.formatted()) items changed · \(publishedBytes.exactFileSize) of \(bytes.exactFileSize)"
    }
}

struct WhiskRecoveryInfo: Decodable, Sendable {
    let path: String
    let archive: String?
    let archived, disposable: Bool
    let journalBytes, retainedBytes: Int64
    let retainedCount, entries: Int
}

struct WhiskRecoveryEntry: Decodable, Sendable {
    let path, action, state, expected: String
    let observed, `private`: String?
    let installed: Bool
    let live, retained: Int64?
    let slot: String?
}

enum RecoveryOperation {
    case acknowledge, archive, dispose
}

/// Persist only a locator. Inspection and consent must be repeated after relaunch.
struct WhiskRecord: Identifiable, Equatable {
    let id, destination, recovery: String
    let host: String?

    static func validID(_ id: String) -> Bool {
        id.utf8.count == 32 && id.allSatisfy { $0.isASCII && $0.isHexDigit }
    }

    init?(saved: [String: String]) {
        guard let id = saved["id"], Self.validID(id),
              let path = saved["destination"], path.isAbsoluteFolder,
              let storage = saved["recovery"], storage.isAbsoluteFolder else { return nil }
        self.id = id
        destination = path
        recovery = storage
        host = saved["host"]
    }

    init(id: String, target: SyncEndpoint, recovery: String) {
        self.id = id
        destination = target.dir
        host = target.host?.name
        self.recovery = recovery
    }

    var saved: [String: String] {
        var fields = ["id": id, "destination": destination, "recovery": recovery]
        fields["host"] = host
        return fields
    }
}

struct InterruptionReview: Identifiable {
    let id = UUID()
    let job: WhiskJob
    let record: WhiskRecord
    let target: SyncEndpoint
    let receipt: WhiskReceipt
    let info: WhiskRecoveryInfo
    var operation: RecoveryOperation? {
        if receipt.pending, !receipt.complete, info.archive != nil {
            return receipt.uncertain == 0 ? .acknowledge : .archive
        }
        if info.disposable, receipt.complete, !receipt.pending, receipt.uncertain == 0, receipt.staged == 0,
           info.retainedCount == 0 { return .dispose }
        return nil
    }
    var canAcknowledge: Bool { operation == .acknowledge }
}

struct WhiskConsent: Sendable {
    var quiescent = false
    var deletions = 0
    var confirmEmpty = false
    var skippedConflicts = 0
}

struct WhiskProgress: Decodable, Sendable, Equatable {
    enum Phase: String, Decodable, Sendable {
        case streaming = "Streaming"
        case preparing = "Preparing", staging = "Staging", publishing = "Publishing", verifying = "Verifying", syncing = "Syncing"
    }
    let phase: Phase
    let entries, published: Int
    let bytes, processed: Int64
    /// The folder holding up a local comparison, relative to the source.
    var waiting: String? = nil

    var fraction: Double? {
        switch phase {
        case .staging where bytes > 0: Double(processed) / Double(bytes)
        case .publishing where entries > 0: Double(published) / Double(entries)
        // A tiny file costs about as much as 64 kB of data.
        case .syncing where entries > 0:
            (Double(processed) + 65_536 * Double(published)) / (Double(bytes) + 65_536 * Double(entries))
        default: nil
        }
    }

    // All bytes are staged before a streaming folder's final checks.
    // Its single rename has no intermediate published count.
    // The recheck before applying knows its total from the reviewed rows.
    func displayFraction(streamingCopy: Bool, reviewed: Int = 0) -> Double? {
        if streamingCopy { return nil }
        // An SSH job has several phases. Give each a share of one bar so that it never runs backward.
        return switch phase {
        case .preparing: reviewed > 0 ? 0.05 * min(1, Double(entries) / Double(reviewed)) : nil
        case .staging: 0.05 + 0.85 * (fraction ?? 1)
        case .publishing: 0.9 + 0.1 * (fraction ?? 1)
        case .verifying: 1
        case .syncing, .streaming: fraction
        }
    }
}

/// One handle per job. Rust serializes access to the state and owns a separate
/// atomic cancellation token. Each queued closure retains this object until return.
final class WhiskJob: @unchecked Sendable {
    static let engineProtocol = PAIRSYNC_ENGINE_PROTOCOL
    static let installed = Bundle.main.executableURL?.deletingLastPathComponent()
        .appendingPathComponent("whisk-engine").path ?? ""
    private let handle: OpaquePointer
    private let queue = DispatchQueue(label: "Whisk.job", qos: .userInitiated)

    init() throws {
        guard let handle = whisk_job_new_v1() else { throw UserError("Whisk is unavailable.") }
        self.handle = handle
    }

    deinit {
        // Closing an outstanding remote review can wait for the SSH process.
        let address = UInt(bitPattern: handle)
        queue.async { whisk_job_free(OpaquePointer(bitPattern: address)) }
    }
    func cancel() { whisk_job_cancel(handle) }

    // This snapshot uses a separate lock in Rust. Enqueuing behind execute
    // would prevent the UI from seeing any progress until after publication.
    func progress() -> WhiskProgress? {
        guard let output = whisk_job_progress(handle) else { return nil }
        defer { whisk_free(output) }
        let data = Data(bytes: output, count: strlen(output))
        return try? JSONDecoder().decode(WhiskProgress.self, from: data)
    }

    struct Failure: Decodable, LocalizedError {
        let error: String
        let cancelled, unpublished: Bool
        var errorDescription: String? { "Whisk: " + error }
    }
    private struct Approval: Decodable { let id: String }

    private func run<T: Decodable & Sendable>(
        cancelJob: Bool = true,
        executing: Bool = false,
        _ call: @escaping @Sendable (OpaquePointer) throws -> UnsafeMutablePointer<CChar>?
    ) async throws -> T {
        try await withTaskCancellationHandler {
            // Even a pre-cancelled execute must consume the approval and get
            // the receiver's disposition. The cancellation handler sets its token.
            if !executing { try Task.checkCancellation() }
            return try await withCheckedThrowingContinuation { continuation in
                queue.async { [self] in
                    continuation.resume(with: Result {
                        guard let output = try call(handle) else { throw UserError("Whisk stopped unexpectedly.") }
                        defer { whisk_free(output) }
                        let data = Data(bytes: output, count: strlen(output))
                        let decoder = JSONDecoder()
                        if let failure = try? decoder.decode(Failure.self, from: data) {
                            if executing { throw failure }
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

    func skippedPage(offset: Int, limit: Int) async throws -> [SkippedItem] {
        try await run(cancelJob: false) { whisk_skipped_page($0, offset, limit) }
    }

    func approve(_ request: WhiskRequest, consent: WhiskConsent) async throws -> String {
        let approval: Approval = try await run {
            try whisk_approve($0, request.json, consent.quiescent ? 1 : 0, consent.deletions,
                              consent.confirmEmpty ? 1 : 0, consent.skippedConflicts)
        }
        return approval.id
    }

    func prepareUploadStorage() async throws -> String {
        try await run { whisk_remote_recovery($0, nil, nil) }
    }

    func lookupStorage(_ target: SyncEndpoint, helper: String) async throws -> String {
        try await control(target, helper: helper) { whisk_remote_recovery($0, $1, $2) }
    }

    func execute(_ request: WhiskRequest, recovery: String) async throws -> WhiskReceipt {
        try await run(executing: true) { try whisk_execute($0, request.json, recovery) }
    }

    /// Copy new names in one pass without a review.
    func copy(_ request: WhiskRequest) async throws -> WhiskReceipt {
        try await request.remote?.verifyHelper()
        return try await run { try whisk_copy($0, request.json) }
    }

    func checkReceipt(_ destination: SyncEndpoint, recovery: String, id: String, helper: String) async throws -> WhiskReceipt {
        guard destination.host != nil else {
            return try await run { whisk_check_receipt($0, nil, whiskRoot(destination.dir), whiskRoot(recovery), id) }
        }
        return try await control(destination, helper: helper) { whisk_check_receipt($0, $1, $2, recovery, id) }
    }

    func inspect(destination: String, recovery: String, id: String) async throws -> WhiskReceipt {
        try await run { whisk_inspect($0, nil, whiskRoot(destination), whiskRoot(recovery), id) }
    }

    func inspect(_ destination: SyncEndpoint, recovery: String, id: String, helper: String) async throws -> WhiskReceipt {
        guard destination.host != nil else {
            return try await inspect(destination: destination.dir, recovery: recovery, id: id)
        }
        return try await control(destination, helper: helper) { whisk_inspect($0, $1, $2, recovery, id) }
    }

    // Browsing and recovery share the pinned SSH control channel.
    fileprivate func control<T: Decodable & Sendable>(
        _ target: SyncEndpoint, helper: String, push: Bool = true,
        _ call: @escaping @Sendable (OpaquePointer, String, String) -> UnsafeMutablePointer<CChar>?
    ) async throws -> T {
        guard let host = target.host, let master = host.master, target.dir.isAbsoluteFolder else {
            throw UserError("Reconnect and review the folder.")
        }
        let peer = try WhiskRequest.Peer(host, helper: helper, push: push, thunderbolt: false)
        try await peer.verifyHelper()
        try master.check()
        let json = String(decoding: try JSONEncoder().encode(peer), as: UTF8.self)
        let result: T = try await run { call($0, json, target.enginePath) }
        try master.check()
        return result
    }

    func acknowledge(id: String, confirmed: Bool) async throws {
        struct Result: Decodable { let acknowledged: Bool }
        let result: Result = try await run { whisk_acknowledge_interrupted_copy($0, id, confirmed ? 1 : 0) }
        guard result.acknowledged else { throw UserError("Inspect the interrupted job again.") }
    }

    func recoveryInfo() async throws -> WhiskRecoveryInfo {
        try await run { whisk_recovery_info($0) }
    }

    func recoveryPage(offset: Int, limit: Int) async throws -> [WhiskRecoveryEntry] {
        try await run(cancelJob: false) { whisk_recovery_page($0, offset, limit) }
    }

    func archiveUncertain(id: String, confirmed: Bool) async throws {
        struct Result: Decodable { let archived: Bool }
        let result: Result = try await run { whisk_archive_uncertain_copy($0, id, confirmed ? 1 : 0) }
        guard result.archived else { throw UserError("Inspect the interrupted job again.") }
    }

    func disposeCompleted(id: String, confirmed: Bool) async throws {
        struct Result: Decodable { let disposed: Bool }
        let result: Result = try await run { whisk_dispose_completed_copy($0, id, confirmed ? 1 : 0) }
        guard result.disposed else { throw UserError("Inspect the completed job again.") }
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
        let rows: [ListingRow] = try await WhiskJob().control(.init(host: self, dir: dir), helper: ssh.helper, push: false) {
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
        struct Receipt: Decodable, Sendable { let bytes: Int64 }
        guard item.name.isItemName, item.size >= 0, version == item.remoteVersion, !version.utf8.contains(0),
              output.isAbsoluteFolder else { throw UserError("Refresh the folder and select a file.") }
        let receipt: Receipt = try await WhiskJob().control(.init(host: self, dir: dir), helper: ssh.helper, push: false) {
            whisk_preview($0, $1, $2, item.name, version, UInt64(item.size), allowLarge ? 1 : 0, whiskRoot(output))
        }
        guard receipt.bytes == item.size else { throw UserError("Incomplete preview download.") }
    }
}

struct WhiskReview: Identifiable {
    let id = UUID()
    let job: WhiskJob
    let plan: SyncPlan
    let intent: SyncIntent
    let verify: Bool
    let leftRevision, rightRevision: UUID
    let summary: WhiskSummary
    let firstPage: [WhiskRow]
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

    /// Unless contents are verified, work happens in one pass with no job to recover. Sync again after a stop.
    var onePass: Bool { !verify }

    var stopped: String { intent == .copy ? "Copy stopped • Sync to finish" : "Sync stopped • Sync again to finish" }

    /// A kept folder counts once, so its contents appear only after comparing again.
    var extras: Int { summary.extras }

    func permits(_ consent: WhiskConsent) -> Bool {
        summary.conflicts == 0 && summary.changes > 0 && consent.deletions == summary.deletions &&
            consent.skippedConflicts == summary.skippedConflicts &&
            (!summary.requiresQuiet || consent.quiescent) &&
            (!summary.requiresEmptyConfirmation || consent.confirmEmpty)
    }
}
