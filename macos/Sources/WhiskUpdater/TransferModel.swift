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
        didSet {
            if !running && !status.isEmpty {
                status = ""
                log = ""
                progress = ""
                success = false
            }
        }
    }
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

    func start(reviewed: CopyRequest) {
        guard reviewed.arguments == request.arguments,
              let binary = Bundle.main.executableURL?.deletingLastPathComponent().appendingPathComponent("whisk")
        else { return }
        start(binary: binary)
    }
    func start(binary: URL) {
        guard !running, let arguments = request.arguments else { return }
        let child = Process()
        child.executableURL = binary
        child.arguments = ["--json"] + arguments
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
        status = "Preparing copy…"
        progress = request.target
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
                for try await line in out.fileHandleForReading.bytes.lines {
                    if let event = try? JSONDecoder().decode(TransferEvent.self, from: Data(line.utf8)) {
                        if event.event == "skipped", let kind = event.kind, let path = event.path {
                            skipped.append("Skipped \(kind)  ·  \(path.debugDescription)")
                        } else {
                            receive(event)
                        }
                    }
                }
                var code: Int32?
                for await result in exits { code = result }
                skippedCount = skipped.count
                log = (await diagnostics) + skipped.joined(separator: "\n")
                if code == 0, let final = completion {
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
