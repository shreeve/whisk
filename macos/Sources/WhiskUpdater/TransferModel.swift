import Foundation

struct TransferEvent: Decodable {
    let event: String
    var bytes: UInt64?
    var entries: UInt64?
    var elapsed_ms: UInt64?
    var transport: String?
    var message: String?
    var target: String?
    var kind: String?
    var path: String?
}

@MainActor
final class TransferModel: ObservableObject {
    @Published var request = CopyRequest() {
        didSet { clearResult() }
    }
    @Published var pair = FolderPair() {
        didSet {
            dismissReview()
            clearResult()
        }
    }
    @Published private(set) var review: FolderReview?
    @Published private(set) var refreshID = UUID()
    @Published private(set) var skippedCount = 0
    private var route = ""
    @Published private(set) var running = false
    @Published private(set) var stopping = false
    @Published private(set) var status = ""
    @Published private(set) var progress = ""
    @Published private(set) var log = ""
    @Published private(set) var success = false
    var afterTransfer: (() -> Void)?
    private var process: Process?
    private var completion: TransferEvent?
    private var failure: String?

    func clearResult() {
        guard !running else { return }
        status = ""
        log = ""
        progress = ""
        success = false
    }

    func refreshFolders() {
        guard !running, review == nil else { return }
        clearResult()
        refreshID = UUID()
    }

    private static var packagedCLI: URL? {
        Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("whisk")
    }

    func preview(_ action: FolderAction, binary: URL? = nil) {
        guard !running, review == nil, let job = pair.job(action), let url = binary ?? Self.packagedCLI else { return }
        run(binary: url, arguments: job.arguments, job: job)
    }

    func dismissReview() { review = nil }

    func apply(_ id: UUID, confirmed: Bool, binary: URL? = nil) {
        guard !running, let review, review.id == id, pair.job(review.job.action) == review.job,
              let job = review.apply(confirmed: confirmed), let url = binary ?? Self.packagedCLI else { return }
        dismissReview()
        run(binary: url, arguments: job.arguments, job: job)
    }

    func start(reviewed: CopyRequest) {
        guard reviewed.arguments == request.arguments, let binary = Self.packagedCLI else { return }
        start(binary: binary)
    }
    func start(binary: URL) {
        guard !running, review == nil, let arguments = request.arguments else { return }
        run(binary: binary, arguments: ["--json"] + arguments)
    }

    private func run(binary: URL, arguments: [String], job: FolderJob? = nil) {
        let child = Process()
        child.executableURL = binary
        child.arguments = arguments
        child.standardInput = FileHandle.nullDevice
        let out = Pipe(), err = Pipe()
        child.standardOutput = out
        child.standardError = err
        log = ""
        skippedCount = 0
        failure = nil
        route = ""
        completion = nil
        success = false
        stopping = false
        if let job {
            status = job.applying ? "\(job.action.title) in progress…" :
                (job.checksum ? "Comparing checksums…" : "Comparing folders…")
            progress = job.destination
        } else {
            status = "Preparing copy…"
            progress = request.target
        }
        running = true
        process = child
        Task {
            let (exits, continuation) = AsyncStream<Int32>.makeStream()
            child.terminationHandler = { process in
                continuation.yield(process.terminationStatus)
                continuation.finish()
            }
            do {
                try child.run()
                if stopping { child.terminate() }
                async let diagnostics = Self.drain(err.fileHandleForReading)
                var skipped = [String]()
                var stream: FolderStream?
                do {
                    if let job {
                        stream = try await FolderStream.read(out.fileHandleForReading, job: job) { report in
                            Task { @MainActor in
                                guard self.process === child, !self.stopping else { return }
                                let count = report.files
                                self.progress = "Preparing \(count) \(count == 1 ? "change" : "changes")  ·  \(report.bytes.fileSize)  ·  \(report.path.displayPath)"
                            }
                        }
                    } else {
                        for try await line in out.fileHandleForReading.bytes.lines {
                            if let event = try? JSONDecoder().decode(TransferEvent.self, from: Data(line.utf8)) {
                                if event.event == "skipped", let kind = event.kind, let path = event.path {
                                    skipped.append("Skipped \(kind)  ·  \(path.debugDescription)")
                                } else {
                                    receive(event)
                                }
                            }
                        }
                    }
                } catch {
                    failure = error.localizedDescription
                    if child.isRunning { child.terminate() }
                }
                var code: Int32?
                for await result in exits { code = result }
                skippedCount = skipped.count
                log = (await diagnostics) + skipped.joined(separator: "\n")
                if let job {
                    finishFolder(job, stream: stream, code: code)
                } else if code == 0, let final = completion, failure == nil, !stopping {
                    success = true
                    let count = final.entries ?? 0
                    let target = request.destination.remote ? request.target : (final.target ?? request.target)
                    status = "Copied \(count) \(count == 1 ? "item" : "items") to \(target)"
                    if count == 0 && !skipped.isEmpty { status = "No items copied" }
                    progress = route + "   ·   " + Self.metrics(final)
                } else {
                    status = failure ?? log.split(separator: "\n").last.map(String.init) ?? (stopping ? "Stopped" : "Copy failed")
                }
            } catch {
                if child.isRunning { child.terminate() }
                status = error.localizedDescription
            }
            process = nil
            stopping = false
            running = false
            let finish = afterTransfer
            afterTransfer = nil
            finish?()
        }
    }

    private func finishFolder(_ job: FolderJob, stream: FolderStream?, code: Int32?) {
        progress = ""
        if job.applying { refreshID = UUID() }
        // A late Stop can race the final receipt. A completed apply has already published.
        guard code == 0, let stream, !stopping || stream.completion != nil else {
            let diagnostic = log.split(separator: "\n").last.map(String.init)
            if job.applying {
                status = failure ?? diagnostic ?? (stopping ? "Stopped" : "Whisk did not confirm completion.")
                progress = "See Details for the full message and any recovery path."
            } else {
                status = stopping ? "Stopped" : failure ?? diagnostic ?? "Whisk failed"
            }
            return
        }
        if let result = stream.completion {
            success = result.skipped == 0
            status = "\(job.action.title) complete  ·  \(result.entries) entries  ·  \(result.bytes.fileSize)  ·  \(result.skipped) skipped"
            progress = "Choose Verify to compare checksums."
        } else if let plan = stream.review, pair.job(job.action) == job {
            success = !plan.blocked && plan.skipped == 0 && (job.action.writable || plan.rows.isEmpty)
            let differences = plan.rows.count - plan.skipped
            let title = job.action.writable ? "\(job.action.title) preview" : job.action.title
            status = "\(title)  ·  \(differences) \(differences == 1 ? "difference" : "differences")  ·  \(plan.skipped) skipped"
            review = plan
        } else {
            status = "Folders changed. Compare again."
        }
    }

    nonisolated private static func drain(_ handle: FileHandle) async -> String {
        var text = ""
        do {
            for try await line in handle.bytes.lines {
                text += line + "\n"
                if text.utf8.count > 65536 { text = String(text.suffix(32000)) }
            }
        } catch { text += error.localizedDescription }
        return text
    }

    private static func metrics(_ report: TransferEvent) -> String {
        let size = Double(report.bytes ?? 0) / 1e6
        let seconds = Double(report.elapsed_ms ?? 0) / 1000
        guard seconds > 0 else { return "Less than 1 ms" }
        return String(format: "%.1f MB   ·   %.1f MB/s   ·   %.3f s", size, size / seconds, seconds)
    }

    private func receive(_ report: TransferEvent) {
        switch report.event {
        case "route":
            let label = ["thunderbolt":"Thunderbolt · TLS 1.3", "direct":"Direct TLS 1.3", "ssh":"SSH", "local":"Local"]
            route = label[report.transport ?? ""] ?? "Connecting"
            if !stopping { status = "Copying · " + route }
        case "progress": progress = Self.metrics(report)
        case "complete": completion = report
        case "error": failure = report.message
        default: break
        }
    }

    func stop() {
        guard running && !stopping else { return }
        stopping = true
        status = "Stopping…"
        if let process, process.isRunning { process.terminate() }
    }
}
