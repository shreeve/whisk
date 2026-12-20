import Foundation

/// Only use the exact Thunderbolt login already checked by this workspace.
/// The caller supplies a new, private destination, never a final user path.
struct WhiskTransfer: Sendable {
    // The signed helper ships and updates with PairSync in Contents/MacOS.
    static let installed = Bundle.main.executableURL?.deletingLastPathComponent()
        .appendingPathComponent("whisk").path ?? ""
    let executable: String
    let control: String
    let peer: String

    static func available(_ executable: String?, host: RemoteHost,
                          notice: @Sendable (String) async -> Void = { _ in }) async -> Self? {
        guard let executable else {
            await notice("Whisk is turned off in Settings → Sync.")
            return nil
        }
        guard let route = host.ssh.thunderbolt else {
            await notice("Whisk requires a verified Thunderbolt connection.")
            return nil
        }
        guard let socket = host.ssh.options.first(where: { $0.hasPrefix("ControlPath=") }),
              socket.hasSuffix("/" + route.socket) else {
            await notice("Whisk requires the verified Thunderbolt SSH control socket.")
            return nil
        }
        guard FileManager.default.isExecutableFile(atPath: executable) else {
            await notice("Whisk is missing or cannot run at \(executable.displayPath).")
            return nil
        }
        do {
            let version = try await Command(executable, ["--whisk-protocol"]).run().output()
            guard version == "WHISK-8\n" else {
                await notice("Incompatible Whisk version. PairSync requires protocol WHISK-8.")
                return nil
            }
        } catch {
            await notice("Whisk protocol check failed. " + error.localizedDescription)
            return nil
        }
        return Self(executable: executable, control: String(socket.dropFirst("ControlPath=".count)), peer: route.peer)
    }

    private struct Event: Decodable {
        var event: String
        var bytes: Int64?
        var entries: Int?
        var files: Int?
        var path: String?
        var transport: String?
        var message: String?
        var kind: String?
        var stage_seal: String?
    }

    struct Sample: Sendable {
        let bytes: Int64
        var files: Int?
        var path: String?

        var detail: String? {
            guard let path else { return nil }
            guard let files else { return path.displayPath }
            return "\(Units.scale(Double(files), unit: "")) \(files == 1 ? "file" : "files")  ·  \(path.displayPath)"
        }
    }

    struct Receipt: Sendable {
        let skipped: [SkippedItem]
        let entries: Int
        let bytes: Int64
        let seal: String?
    }

    private actor Events {
        var routed = false
        var receipt: Receipt?
        var skipped = [SkippedItem]()
        var problem: String?
        var senderError: String?
        func consume(_ lines: [String], error: Bool) -> Sample? {
            var sample: Sample?
            for line in lines {
                if error {
                    // The sender reports the failing path before the receiver reports EOF.
                    if line.hasPrefix("whisk: \""), senderError == nil { senderError = line }
                    problem = line
                    continue
                }
                guard let event = try? JSONDecoder().decode(Event.self, from: Data(line.utf8)), receipt == nil else {
                    problem = "Unexpected Whisk output."
                    continue
                }
                switch event.event {
                case "route": routed = event.transport == "direct"
                case "progress":
                    if let n = event.bytes, n >= 0 {
                        sample = Sample(bytes: n, files: event.files, path: event.path)
                    }
                case "skipped":
                    if let path = event.path, path.isRelativeItemPath,
                       let label = event.kind, let kind = SkippedItem.Kind(rawValue: label) {
                        skipped.append(SkippedItem(path: path, kind: kind))
                    } else { problem = "Invalid Whisk skip report." }
                case "complete":
                    if routed, let count = event.entries, count > 0, let n = event.bytes, n >= 0 {
                        receipt = Receipt(skipped: skipped.sorted { $0.path < $1.path }, entries: count, bytes: n, seal: event.stage_seal)
                    } else { problem = "Whisk did not confirm a direct transfer." }
                case "error": problem = event.message ?? "Whisk stopped before completion."
                default: problem = "Unexpected Whisk output."
                }
            }
            return sample
        }
        func validate(_ status: Int32) throws -> Receipt {
            guard status == 0, let receipt, problem == nil else {
                throw UserError(senderError ?? problem ?? "Whisk did not confirm a complete transfer.")
            }
            return receipt
        }
    }

    func copy(_ file: SFTP.File, sourceID: String?, entries: Int = 1,
              progress: @escaping @Sendable (Sample) async -> Void) async throws {
        let remote = peer + ":" + file.remote
        // Directories come from a private clone checked against the approved paths.
        let pin = sourceID.map { ["--expect-file", $0 + ":\(file.size)"] } ?? []
        // Preserve link text just as rsync -a does. Whisk installs symlinks
        // after finishing the regular files and never follows their targets.
        let args = ["--json", "--ssh-control", control] + pin + ["--"]
            + (file.upload ? [file.local, remote] : [remote, file.local])
        let receipt = try await run(args) { sample in
            await progress(Sample(bytes: min(file.size, sample.bytes), files: sample.files, path: sample.path))
        }
        guard receipt.entries == entries, receipt.bytes == file.size else {
            throw UserError("Whisk copied a different number of entries or bytes than expected.")
        }
        await progress(Sample(bytes: file.size))
    }

    func copySelection(_ names: [String], source: SyncEndpoint, target: SyncEndpoint,
                       progress: @escaping @Sendable (Sample) async -> Void) async throws -> Receipt {
        let version = try await Command(executable, ["--whisk-stage-protocol"]).run().output()
        guard version == "pairsync/0.3.0/stage-v4\n" else {
            throw UserError("This copy requires the matching Whisk staging helper.")
        }
        let from = source.host == nil ? source.dir : peer + ":" + source.dir
        let to = target.host == nil ? target.dir : peer + ":" + target.dir
        let args = ["--json", "--ssh-control", control, "--stage-receipt", "--files-from0", "--", from, to]
        return try await run(args, input: names.nulDelimited, progress: progress)
    }

    private func run(_ args: [String], input: Data? = nil,
                     progress: @escaping @Sendable (Sample) async -> Void) async throws -> Receipt {
        let events = Events()
        let result = try await Command(executable, args, input: input).run { lines, error in
            if let sample = await events.consume(lines, error: error) { await progress(sample) }
        }
        try Task.checkCancellation()
        return try await events.validate(result.status)
    }
}
