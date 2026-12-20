import Foundation

struct UserError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

struct ToolResult: Sendable {
    let status: Int32
    let out: String
    let err: String

    var failure: String {
        err.split(whereSeparator: \.isNewline)
            .first { !$0.hasPrefix("Warning:") && $0 != "Connection closed" }
            .map(String.init) ?? "Exit status \(status)"
    }

    func output() throws -> String {
        guard status == 0 else { throw UserError(failure) }
        return out
    }
}

/// One lifecycle for captured commands (listing and preview) and streaming transfers.
/// Data supplied on stdin is never interpreted by a shell or added to argv.
struct Command: Sendable {
    typealias Output = @Sendable (_ lines: [String], _ isError: Bool) async -> Void
    typealias FileArgument = (option: String, data: Data)

    let executable: String
    let arguments: [String]
    let input: Data?
    private let fileArgument: FileArgument?
    private let beforeLaunch: (@Sendable () throws -> Void)?

    init(_ executable: String, _ arguments: [String], input: Data? = nil, fileArgument: FileArgument? = nil,
         beforeLaunch: (@Sendable () throws -> Void)? = nil) {
        self.executable = executable
        self.arguments = arguments
        self.input = input
        self.fileArgument = fileArgument
        self.beforeLaunch = beforeLaunch
    }

    var display: String {
        let options = fileArgument.map { [$0.option + "<temporary file>"] } ?? []
        return ([executable] + options + arguments).map { word in
            if !word.isEmpty && word.allSatisfy({ $0.isASCII && ($0.isLetter || $0.isNumber || "-_./:=@,+%".contains($0)) }) {
                return word
            }
            return shellQuote(word)
        }.joined(separator: " ")
    }

    func run(stream: Output? = nil) async throws -> ToolResult {
        try await execute(stream: stream, meter: nil, captureErrors: false)
    }

    func captured(meter: ScanMeter?) async throws -> ToolResult {
        try await execute(stream: nil, meter: meter)
    }

    func readRows(_ rows: @escaping @Sendable ([String]) async -> Void) async throws -> ToolResult {
        try await execute(stream: { lines, _ in await rows(lines) }, meter: nil, captureErrors: true)
    }

    private func execute(stream: Output?, meter: ScanMeter?, captureErrors: Bool = false) async throws -> ToolResult {
        try Task.checkCancellation()
        // Foundation raises an Objective-C exception for oversized argument lists.
        guard arguments.count + (fileArgument == nil ? 0 : 1) < 4096,
              !arguments.contains(where: { $0.utf8.contains(0) }), fileArgument?.option.utf8.contains(0) != true else {
            throw UserError("Invalid arguments for \(executable).")
        }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        // rsync can take only one list on stdin. Keep the other private and
        // remove it after the child exits, including cancellation and launch errors.
        let extra = try fileArgument.map { try Self.inputFile($0.data, named: true) }
        defer { if let extra { unlink(extra.path) } }
        if let extra, let fileArgument {
            try extra.file.close()
            process.arguments = [fileArgument.option + extra.path] + arguments
        } else {
            process.arguments = arguments
        }
        // Finder doesn't provide a locale. Set it on the child only.
        var environment = ProcessInfo.processInfo.environment
        environment["LC_ALL"] = "en_US.UTF-8"
        process.environment = environment
        let out = Pipe(), err = Pipe()
        process.standardInput = try input.map { try Self.inputFile($0, named: false).file } ?? FileHandle.nullDevice
        process.standardOutput = out
        process.standardError = err

        // Install the handler before launch so even an immediate exit is captured.
        // Foundation's waitUntilExit can stall on a background thread's run loop.
        let (statuses, exit) = AsyncStream<Int32>.makeStream()
        process.terminationHandler = {
            exit.yield($0.terminationStatus)
            exit.finish()
        }
        try Task.checkCancellation()
        try beforeLaunch?()
        try process.run()
        let child = Child(process)
        // The reaper must survive cancellation of the caller.
        let status = Task { await statuses.first { _ in true } ?? -1 }
        // Register after launch. If cancellation raced with run(), Swift immediately
        // invokes the handler. Always reap the child and drain both pipes before return.
        return try await withTaskCancellationHandler {
            async let stdout = Self.drain(out, isError: false, stream: stream, meter: meter)
            async let stderr = Self.drain(err, isError: true, stream: captureErrors ? nil : stream)
            let result = await ToolResult(status: status.value, out: stdout, err: stderr)
            try Task.checkCancellation()
            return result
        } onCancel: {
            child.cancel()
        }
    }

    /// A helper can outlive its parent while holding our pipe open. Only signal
    /// a process group when the launched child was its leader. Never signal the
    /// app's process group or a new process that has acquired the old PID.
    private final class Child: Sendable {
        let process: Process
        let group: pid_t?

        init(_ process: Process) {
            self.process = process
            let pid = process.processIdentifier
            group = pid > 1 && getpgid(pid) == pid ? pid : nil
        }

        func cancel() {
            let pid = process.processIdentifier
            if process.executableURL?.lastPathComponent == "rsync", pid > 1, process.isRunning {
                // Let the rsync client coordinate shutdown. Signalling its
                // receiver at the same instant can interrupt temp-file setup
                // before rsync has registered the path for cleanup.
                kill(pid, SIGTERM)
                DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 1) { [weak self] in
                    self?.signal(SIGTERM)
                }
            } else {
                signal(SIGTERM)
            }
            // Give rsync time to unwind. This object is retained only through
            // the command's exit and pipe drains, so normal exits disarm this.
            DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 3) { [weak self] in
                self?.signal(SIGKILL)
            }
        }

        private func signal(_ value: Int32) {
            if let group {
                let current = getpgid(group)
                if (current == group && process.isRunning) || (current < 0 && errno == ESRCH) {
                    killpg(group, value)
                    return
                }
            }
            let pid = process.processIdentifier
            if pid > 1, process.isRunning { kill(pid, value) }
        }
    }

    /// Unlink stdin immediately. Only a list opened by name needs to stay on disk.
    private static func inputFile(_ bytes: Data, named: Bool) throws -> (file: FileHandle, path: String) {
        var path = Array((NSTemporaryDirectory() + "/pairsync.XXXXXX").utf8CString)
        let fd = mkstemp(&path)
        guard fd >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        guard named || unlink(path) == 0 else {
            throw POSIXError(.init(rawValue: errno) ?? .EIO)
        }
        do {
            try file.write(contentsOf: bytes)
            try file.seek(toOffset: 0)
            return (file, path.withUnsafeBytes { String(decoding: $0.dropLast(), as: UTF8.self) })
        } catch {
            if named { unlink(path) }
            throw error
        }
    }

    /// Blocking reads stay off Swift's cooperative pool. Split at byte boundaries
    /// before decoding so multi-byte characters and partial lines survive.
    private static func drain(_ pipe: Pipe, isError: Bool, stream: Output?, meter: ScanMeter? = nil) async -> String {
        var meter = meter
        var offset = 0
        let handle = pipe.fileHandleForReading
        var pending = Data()
        while true {
            let chunk: Data = await withCheckedContinuation { done in
                DispatchQueue.global(qos: .utility).async { done.resume(returning: handle.availableData) }
            }
            if chunk.isEmpty { break }
            pending.append(chunk)
            if meter != nil, chunk.contains(10), let end = pending.lastIndex(of: 10) {
                let rows = pending[offset..<end].split(separator: 10)
                await meter?.observe(rows)
                offset = end + 1
            }
            // rsync redraws a single line with carriage returns during a large
            // file. Captured commands must still return the original bytes.
            guard let stream, let end = pending.lastIndex(where: { $0 == 10 || $0 == 13 }) else { continue }
            let lines = pending[..<end].split { $0 == 10 || $0 == 13 }.map { String(decoding: $0, as: UTF8.self) }
            pending.removeSubrange(...end)
            if !lines.isEmpty { await stream(lines, isError) }
        }
        if offset < pending.count { await meter?.observe([pending[offset...]]) }
        let text = String(decoding: pending, as: UTF8.self)
        guard let stream else { return text }
        if !text.isEmpty { await stream([text], isError) }
        return ""
    }
}

func shellQuote(_ word: String) -> String {
    "'" + word.replacingOccurrences(of: "'", with: #"'\''"#) + "'"
}

extension Sequence where Element == String {
    var nulDelimited: Data {
        reduce(into: Data()) { data, name in
            data.append(contentsOf: name.utf8)
            data.append(0)
        }
    }
}
