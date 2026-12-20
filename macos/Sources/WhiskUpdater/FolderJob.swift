import Foundation

struct FolderPair {
    var left: URL?
    var right: URL?
    var reversed = false
    var checksum = false

    func job(_ action: FolderAction) -> FolderJob? {
        guard let left, let right, left.isFileURL, right.isFileURL, left.path != right.path else { return nil }
        return FolderJob(action: action, source: reversed ? right.path : left.path,
                         destination: reversed ? left.path : right.path, checksum: checksum || action == .verify)
    }
}

enum FolderAction: String {
    case compare, verify, sync, mirror

    var writable: Bool { self == .sync || self == .mirror }
    var title: String { rawValue.capitalized }
}

struct FolderJob: Equatable {
    static let checksumAlgorithm = "XXH3-128"
    let action: FolderAction
    let source: String
    let destination: String
    let checksum: Bool
    fileprivate var planID: String?

    var applying: Bool { planID != nil }
    var arguments: [String] {
        var args = [action == .verify ? "compare" : action.rawValue]
        if let planID { args += ["--apply", planID] }
        else if action.writable { args.append("--dry-run") }
        args.append("--json")
        if checksum { args.append("--checksum") }
        return args + ["--", source, destination]
    }
}

struct FolderChange: Identifiable {
    enum Action: String, Decodable, CaseIterable {
        case add, update, metadata, extra, delete, skip, conflict

        var writes: Bool {
            switch self {
            case .add, .update, .metadata, .delete: return true
            case .extra, .skip, .conflict: return false
            }
        }
    }
    let id: Int
    let action: Action
    let path: String
    let bytes: UInt64
}

struct FolderReview: Identifiable {
    let id = UUID()
    let job: FolderJob
    fileprivate let planID: String
    let rows: [FolderChange]
    let deletions: [FolderChange]
    let counts: [FolderChange.Action: Int]
    let changes: Int
    let bytes: UInt64
    let blocked: Bool
    let skipped: Int

    var canApply: Bool {
        job.action.writable && !blocked && changes > 0
    }

    func apply(confirmed: Bool) -> FolderJob? {
        guard canApply, job.action != .mirror || confirmed else { return nil }
        var copy = job
        copy.planID = planID
        return copy
    }
}

struct FolderReceipt: Decodable {
    let entries: UInt64
    let bytes: UInt64
    let skipped: UInt64
}

struct FolderProgress: Decodable {
    let files: UInt64
    let bytes: UInt64
    let path: String
}

struct FolderFailure: LocalizedError {
    let errorDescription: String?
    init(_ message: String = "Incomplete or unexpected response from Whisk.") { errorDescription = message }
}

/// The UI receives one immutable preview after the command has exited successfully.
struct FolderStream {
    // Require both keys, including an explicit null algorithm for a quick comparison.
    private struct Policy: Decodable {
        enum CodingKeys: CodingKey { case checksum, algorithm }
        let checksum: Bool
        let algorithm: String?

        init(from decoder: Decoder) throws {
            let fields = try decoder.container(keyedBy: CodingKeys.self)
            checksum = try fields.decode(Bool.self, forKey: .checksum)
            algorithm = try fields.decode(String?.self, forKey: .algorithm)
        }
    }

    private struct Event: Decodable {
        let event: String
        let action: FolderChange.Action?
        let path: String?
        let bytes: UInt64?
        let message: String?
        let id: String?
        let changes: Int?
        let blocked: Bool?
        let skipped: Int?
    }

    private let job: FolderJob
    private let decoder = JSONDecoder()
    private var rows = [FolderChange]()
    private var deletions = [FolderChange]()
    private var counts = [FolderChange.Action: Int]()
    private var writes = 0
    private var writeBytes: UInt64 = 0
    private(set) var review: FolderReview?
    private(set) var completion: FolderReceipt?

    init(job: FolderJob) { self.job = job }

    @discardableResult
    mutating func receive(_ line: Data) throws -> FolderProgress? {
        guard review == nil, completion == nil else { throw FolderFailure() }
        let item = try decoder.decode(Event.self, from: line)
        switch item.event {
        case "change" where !job.applying:
            guard let action = item.action, let path = item.path, let bytes = item.bytes,
                  action != .delete || job.action == .mirror else { throw FolderFailure() }
            if action.writes {
                let (sum, overflow) = writeBytes.addingReportingOverflow(bytes)
                guard !overflow else { throw FolderFailure("Preview byte count overflowed.") }
                writes += 1
                writeBytes = sum
            }
            let row = FolderChange(id: rows.count, action: action, path: path, bytes: bytes)
            rows.append(row)
            counts[action, default: 0] += 1
            if action == .delete { deletions.append(row) }
        case "plan" where !job.applying:
            guard let policy = try? decoder.decode(Policy.self, from: line),
                  policy.checksum == job.checksum,
                  policy.algorithm == (job.checksum ? FolderJob.checksumAlgorithm : nil)
            else { throw FolderFailure("Whisk did not confirm the requested comparison method. Preview rejected.") }
            guard let id = item.id, id.utf8.count == 32, id.allSatisfy({ $0.isASCII && $0.isHexDigit }),
                  item.changes == writes, item.bytes == writeBytes, let blocked = item.blocked,
                  let skipped = item.skipped, skipped == counts[.skip, default: 0]
            else { throw FolderFailure() }
            let unsafe = counts[.conflict] != nil || (skipped > 0 && !deletions.isEmpty)
            review = FolderReview(job: job, planID: id, rows: rows, deletions: deletions, counts: counts,
                                  changes: writes, bytes: writeBytes, blocked: blocked || unsafe, skipped: skipped)
        case "progress" where job.applying:
            return try decoder.decode(FolderProgress.self, from: line)
        case "complete" where job.applying:
            completion = try decoder.decode(FolderReceipt.self, from: line)
        case "error": throw FolderFailure(item.message ?? "Whisk reported an error.")
        default: throw FolderFailure()
        }
        return nil
    }

    // Split on LF bytes only; Unicode line separators can occur inside a JSON path.
    // Drain through EOF even on a protocol error so a child cannot block on a full pipe.
    static func read(_ handle: FileHandle, job: FolderJob,
                     progress: @escaping @Sendable (FolderProgress) -> Void) async throws -> FolderStream {
        try await withCheckedThrowingContinuation { continuation in
            DispatchQueue.global(qos: .userInitiated).async {
                var stream = FolderStream(job: job)
                var buffer = Data()
                var failure: Error?
                var lastUpdate = -Double.infinity
                do {
                    // FileHandle.read(upToCount:) can wait for a full buffer on a pipe.
                    // A short POSIX read delivers progress while the writer is running.
                    var chunk = [UInt8](repeating: 0, count: 65536)
                    while true {
                        let count = Darwin.read(handle.fileDescriptor, &chunk, chunk.count)
                        if count == 0 { break }
                        if count < 0 {
                            if errno == EINTR { continue }
                            throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
                        }
                        guard failure == nil else { continue }
                        var start = 0
                        do {
                            for end in 0..<count where chunk[end] == 10 {
                                buffer.append(contentsOf: chunk[start..<end])
                                if let report = try stream.receive(buffer) {
                                    let now = ProcessInfo.processInfo.systemUptime
                                    if now - lastUpdate >= 0.1 {
                                        lastUpdate = now
                                        progress(report)
                                    }
                                }
                                buffer.removeAll(keepingCapacity: true)
                                start = end + 1
                            }
                            buffer.append(contentsOf: chunk[start..<count])
                        } catch { failure = error }
                    }
                    if let failure { throw failure }
                    if !buffer.isEmpty { try stream.receive(buffer) }
                    guard stream.review != nil || stream.completion != nil else { throw FolderFailure() }
                    continuation.resume(returning: stream)
                } catch {
                    try? handle.close()
                    continuation.resume(throwing: error)
                }
            }
        }
    }
}
