import CWhisk
import Foundation

/// Foundation presents macOS's two system aliases even after resolving
/// symlinks. Whisk opens every component with O_NOFOLLOW. Do not resolve
/// arbitrary links in a browsed path or any selected name.
func whiskRoot(_ path: String) -> String {
    if path == "/var" || path.hasPrefix("/var/") || path == "/tmp" || path.hasPrefix("/tmp/") {
        return "/private" + path
    }
    return path
}

/// The only input that crosses the bridge. Review rows never come back as instructions.
struct WhiskRequest: Encodable, Sendable {
    let source, destination, mode: String
    let scope: Scope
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
            let protocolID = try await Command(helper, ["--whisk-engine-protocol"]).run().output()
            guard protocolID == WhiskJob.engineProtocol + "\n" else {
                throw UserError("The bundled Whisk helper does not match PairSync.")
            }
        }
    }

    enum Scope: Encodable {
        case all, selected([String])

        func encode(to encoder: Encoder) throws {
            var value = encoder.singleValueContainer()
            switch self {
            case .all: try value.encode("all")
            case let .selected(names): try value.encode(names)
            }
        }
    }

    init(_ plan: SyncPlan, intent: SyncIntent, verify: Bool, left: UUID, right: UUID,
         helper: String = WhiskJob.installed, thunderbolt: Bool = false) throws {
        if let host = plan.source.host ?? plan.destination.host {
            remote = try Peer(host, helper: helper, push: plan.destination.host != nil, thunderbolt: thunderbolt)
        } else {
            remote = nil
        }
        source = plan.source.host?.master?.darwin == false ? plan.source.dir : whiskRoot(plan.source.dir)
        destination = plan.destination.host?.master?.darwin == false ? plan.destination.dir : whiskRoot(plan.destination.dir)
        mode = intent == .copy ? "copy" : plan.mode == .mirror ? "mirror" : "update"
        switch plan.scope {
        case .folder where intent != .copy: scope = .all
        case .selection(let names) where !names.isEmpty: scope = .selected(names)
        default: throw UserError("Review the selection again.")
        }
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
    let rows, deletions, conflicts, skipped, quickMatches: Int
    let quickAvailable, emptySource: Bool
    let counts: [String: Int]
    let bytes: Int64

    var changes: Int { ["Add", "Metadata", "Replace", "Delete"].reduce(0) { $0 + counts[$1, default: 0] } }
    var requiresQuiet: Bool { changes > counts["Add", default: 0] }
    var requiresEmptyConfirmation: Bool { emptySource && deletions > 0 }
}

struct WhiskRow: Decodable, Sendable, Equatable {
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
    }

    let path: String
    let kind: Kind
    var description: String { "\(kind.rawValue)  ·  \(path.displayPath)" }
}

struct WhiskReceipt: Decodable, Sendable, Equatable {
    let planned, published, staged, uncertain: Int
    let bytes, publishedBytes: Int64
    let skippedCount: Int
    let sourceChanged: Bool
    let skipped: [SkippedItem]
    let complete, pending: Bool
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
    var canAcknowledge: Bool { receipt.pending && !receipt.complete && receipt.uncertain == 0 }
}

struct WhiskConsent: Sendable {
    var quiescent = false
    var deletions = 0
    var confirmEmpty = false
}

struct WhiskProgress: Decodable, Sendable, Equatable {
    enum Phase: String, Decodable, Sendable {
        case preparing = "Preparing", staging = "Staging", publishing = "Publishing", verifying = "Verifying"
    }
    let phase: Phase
    let entries, published: Int
    let bytes, processed: Int64

    var fraction: Double? {
        switch phase {
        case .staging where bytes > 0: Double(processed) / Double(bytes)
        case .publishing where entries > 0: Double(published) / Double(entries)
        default: nil
        }
    }
}

/// One handle per job. Rust serializes access to the state and owns a separate
/// atomic cancellation token. Each queued closure retains this object until return.
final class WhiskJob: @unchecked Sendable {
    static let engineProtocol = PAIRSYNC_ENGINE_PROTOCOL
    static let installed = Bundle.main.executableURL?.deletingLastPathComponent()
        .appendingPathComponent("whisk").path ?? ""
    private let handle: OpaquePointer
    private let queue = DispatchQueue(label: "PairSync.Whisk", qos: .userInitiated)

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

    private struct Failure: Decodable { let error: String; let cancelled: Bool }
    private struct Approval: Decodable { let id: String }

    func run<T: Decodable & Sendable>(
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

    func page(offset: Int, limit: Int, action: String = "") async throws -> [WhiskRow] {
        try await run(cancelJob: false) {
            action.isEmpty ? whisk_page($0, offset, limit) : whisk_action_page($0, action, offset, limit)
        }
    }

    func skippedPage(offset: Int, limit: Int) async throws -> [SkippedItem] {
        try await run(cancelJob: false) { whisk_skipped_page($0, offset, limit) }
    }

    func approve(_ request: WhiskRequest, consent: WhiskConsent) async throws -> String {
        let approval: Approval = try await run {
            try whisk_approve($0, request.json, consent.quiescent ? 1 : 0, consent.deletions, consent.confirmEmpty ? 1 : 0)
        }
        return approval.id
    }

    func prepareUploadStorage() async throws -> String {
        try await run { whisk_remote_recovery($0, nil, nil) }
    }

    func lookupStorage(_ target: SyncEndpoint, helper: String) async throws -> String {
        guard let host = target.host, let master = host.master else { throw UserError("Reconnect to the destination.") }
        let peer = try WhiskRequest.Peer(host, helper: helper, push: true, thunderbolt: false)
        try await peer.verifyHelper()
        try master.check()
        let json = String(decoding: try JSONEncoder().encode(peer), as: UTF8.self)
        let path = master.darwin ? whiskRoot(target.dir) : target.dir
        let storage: String = try await run { whisk_remote_recovery($0, json, path) }
        try master.check()
        return storage
    }

    func execute(_ request: WhiskRequest, recovery: String) async throws -> WhiskReceipt {
        try await run { try whisk_execute($0, request.json, recovery) }
    }

    func inspect(destination: String, recovery: String, id: String) async throws -> WhiskReceipt {
        try await run { whisk_inspect($0, nil, whiskRoot(destination), whiskRoot(recovery), id) }
    }

    func inspect(_ destination: SyncEndpoint, recovery: String, id: String, helper: String) async throws -> WhiskReceipt {
        if let host = destination.host {
            // Inspection needs only the receiver's control channel.
            let peer = try WhiskRequest.Peer(host, helper: helper, push: true, thunderbolt: false)
            try await peer.verifyHelper()
            try host.master?.check()
            let path = host.master?.darwin == true ? whiskRoot(destination.dir) : destination.dir
            let json = String(decoding: try JSONEncoder().encode(peer), as: UTF8.self)
            return try await run { whisk_inspect($0, json, path, recovery, id) }
        }
        return try await inspect(destination: destination.dir, recovery: recovery, id: id)
    }

    func acknowledge(id: String, confirmed: Bool) async throws {
        struct Result: Decodable { let acknowledged: Bool }
        let result: Result = try await run { whisk_acknowledge_interrupted_copy($0, id, confirmed ? 1 : 0) }
        guard result.acknowledged else { throw UserError("Inspect the interrupted job again.") }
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
    static let pageSize = 256

    func permits(_ consent: WhiskConsent) -> Bool {
        summary.conflicts == 0 && summary.changes > 0 && consent.deletions == summary.deletions &&
            (!summary.requiresQuiet || consent.quiescent) &&
            (!summary.requiresEmptyConfirmation || consent.confirmEmpty)
    }
}
