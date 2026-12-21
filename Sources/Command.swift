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

/// Run SSH control commands and helper checks off the main actor.
/// Data supplied on stdin is never interpreted by a shell or added to argv.
struct Command: Sendable {
    let executable: String
    let arguments: [String]
    let input: Data?

    init(_ executable: String, _ arguments: [String], input: Data? = nil) {
        self.executable = executable
        self.arguments = arguments
        self.input = input
    }

    func run() async throws -> ToolResult {
        try Task.checkCancellation()
        // Foundation raises an Objective-C exception for oversized argument lists.
        guard arguments.count < 4096, !arguments.contains(where: { $0.utf8.contains(0) }) else {
            throw UserError("Invalid arguments for \(executable).")
        }
        let process = Process()
        process.executableURL = URL(fileURLWithPath: executable)
        process.arguments = arguments
        // Finder doesn't provide a locale. Set it on the child only.
        var environment = ProcessInfo.processInfo.environment
        environment["LC_ALL"] = "en_US.UTF-8"
        process.environment = environment
        let out = Pipe(), err = Pipe()
        process.standardInput = try input.map(Self.inputFile) ?? FileHandle.nullDevice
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
        try process.run()
        let child = Child(process)
        // The reaper must survive cancellation of the caller.
        let status = Task { await statuses.first { _ in true } ?? -1 }
        // Register after launch. If cancellation raced with run(), Swift immediately
        // invokes the handler. Always reap the child and drain both pipes before return.
        return try await withTaskCancellationHandler {
            async let stdout = Self.drain(out)
            async let stderr = Self.drain(err)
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
            signal(SIGTERM)
            // Normal exits disarm escalation when the pipes are drained.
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

    private static func inputFile(_ bytes: Data) throws -> FileHandle {
        var path = Array((NSTemporaryDirectory() + "/pairsync.XXXXXX").utf8CString)
        let fd = mkstemp(&path)
        guard fd >= 0 else { throw POSIXError(.init(rawValue: errno) ?? .EIO) }
        let file = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        guard unlink(path) == 0 else {
            throw POSIXError(.init(rawValue: errno) ?? .EIO)
        }
        try file.write(contentsOf: bytes)
        try file.seek(toOffset: 0)
        return file
    }

    /// Drain both pipes concurrently off Swift's cooperative pool. Decode only
    /// after EOF so a read boundary cannot split a multibyte character.
    private static func drain(_ pipe: Pipe) async -> String {
        await withCheckedContinuation { done in
            DispatchQueue.global(qos: .utility).async {
                let bytes = pipe.fileHandleForReading.readDataToEndOfFile()
                done.resume(returning: String(decoding: bytes, as: UTF8.self))
            }
        }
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
