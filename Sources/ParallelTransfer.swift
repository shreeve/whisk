import Foundation

enum TransferEngine: String, Sendable {
    case whisk = "Whisk"
    case sftp = "SFTP"
    case rsync = "rsync"
}

extension RemoteHost {
    var accelerationBlocker: String? {
        guard supportsBatchMetadata else { return "The peer lacks batch metadata support." }
        guard rsyncPath != nil, rsync != .system else { return "The peer needs rsync 3." }
        guard FileManager.default.isExecutableFile(atPath: "/usr/bin/ruby") else { return "System Ruby is unavailable." }
        return nil
    }
}

extension SyncPreview {
    var accelerationBlocker: String? {
        if case .recovery = plan.scope { return "Restoring from recovery." }
        guard plan.mode == .update, !hasDestructiveChanges else { return "Mirroring, deleting, or replacing items requires rsync." }
        guard let host = plan.source.host ?? plan.destination.host else { return "Both folders are local." }
        return host.accelerationBlocker
    }

    /// Only additions have no rsync basis to reuse.
    func parallelCandidates(minimum: Int64) -> [FileChange] {
        guard accelerationBlocker == nil else { return [] }
        return changes.filter { $0.kind == .add && $0.transfersFile && $0.size >= minimum }
    }
}

extension RecoveryStore.PreparedSync {
    /// Keep the lock and the previous Undo pointer throughout speculation.
    /// After the first publish attempt there is no retry or transport fallback.
    func runTransfer(accelerated: Bool, minimum: Int64 = 256 << 20, whisk: String? = nil,
                     willApply: @Sendable (Command, Int64) async throws -> Void,
                     engineChanged: @Sendable (TransferEngine) async -> Void = { _ in },
                     notice: @Sendable (String) async -> Void = { _ in },
                     progress: @escaping @Sendable (Int64, String) async -> Void = { _, _ in },
                     stream: (@Sendable ([String], Bool, Int64) async -> Void)? = nil) async throws -> ToolResult {
        if !accelerated {
            await notice("rsync • SSH acceleration is turned off in Settings → Sync.")
        } else if let reason = preview.accelerationBlocker {
            await notice("rsync • " + reason)
        } else if !preview.changes.contains(where: { $0.kind == .add && $0.transfersFile }) {
            await notice("rsync • No new regular files. Existing files use delta comparison.")
        } else if let host = preview.plan.source.host ?? preview.plan.destination.host {
            let engine = await WhiskTransfer.available(whisk, host: host, notice: notice)
            let queues = TransferQueues(preview, minimum: minimum, whisk: engine != nil)
            let trees = queues.trees
            let covered = queues.covered
            let candidates = queues.individual
            let stage = ParallelStage(preview: preview, journal: stageJournal)
            let snapshot = ParallelStage(preview: preview, journal: snapshotJournal, isSnapshot: true)
            if trees.isEmpty && candidates.isEmpty {
                await notice("rsync • New files are below the acceleration thresholds.")
            } else {
                // Recheck approval before staging. Avoid constructing a potentially
                // huge filter list twice. Compile the writer after staging succeeds.
                try await validateForStaging()
                try await stage.retireInterruptedCopy()
                try await snapshot.retireInterruptedCopy()
            }
            var batch: ParallelStage.StagedBatch?
            var entries = [ParallelStage.Entry]()
            var completed: Int64 = 0
            var channelLimit = 4
            do {
                if let engine, !trees.isEmpty {
                    let size = trees.reduce(Int64(0)) { $0 + $1.size }
                    let label = trees.count == 1 ? trees[0].name.displayPath : "\(trees.count) new items"
                    await notice("Staging \(label) with Whisk over Thunderbolt (\(covered.count) items)")
                    await progress(0, label)
                    batch = try await stage.stageTrees(trees, size: size, snapshot: snapshot, engine: engine, onCopy: {
                        await engineChanged(.whisk)
                    }) { sample in
                        await progress(sample.bytes, sample.detail ?? label)
                    }
                    completed = size
                    try await snapshot.discard()
                }
                for candidate in candidates {
                    try Task.checkCancellation()
                    guard let entry = try await stage.prepare(candidate, usingWhisk: engine != nil, notice: notice) else { continue }
                    let offset = completed
                    let channels = min(channelLimit, candidate.size >= 256 << 20 ? 4 : candidate.size >= 64 << 20 ? 2 : 1)
                    let start = ContinuousClock.now
                    let update: @Sendable (Int64) async -> Void = { bytes in
                        await progress(offset + bytes, candidate.displayPath)
                    }
                    await engineChanged(engine == nil ? .sftp : .whisk)
                    if let engine {
                        await notice("Staging \(candidate.displayPath) with Whisk over Thunderbolt")
                        try await engine.copy(entry.file, sourceID: entry.sourceID) { await update($0.bytes) }
                    } else {
                        await notice("Staging \(candidate.displayPath) over \(channels) SFTP channels")
                        try await SFTP.copy(entry.file, host: host, channels: channels, progress: update)
                    }
                    // Avoid paying for four new logins on every file over
                    // a slow link. All channels share a single range queue.
                    let seconds = (ContinuousClock.now - start) / .seconds(1)
                    let rate = Double(candidate.size) / seconds / 1048576
                    channelLimit = rate < 16 ? 1 : rate < 64 ? 2 : 4
                    completed += candidate.size
                    entries.append(try await stage.seal(entry))
                }
            } catch {
                if snapshot.recorded { try await snapshot.discard() }
                if stage.recorded { try await stage.discard() }
                try Task.checkCancellation()
                await notice("Acceleration unavailable (\(error.localizedDescription)). Rechecking the preview before using rsync.")
                entries.removeAll()
                batch = nil
            }
            if !entries.isEmpty || batch != nil {
                let command: Command
                let stagedNames = covered.union(entries.map(\.name))
                do {
                    command = try await verifiedCommand(excluding: stagedNames)
                    try await willApply(command, completed)
                    try Task.checkCancellation()
                    let directories = preview.changes.filter { $0.isDirectory && $0.kind == .add }.map(\.name)
                    try await stage.publish(entries, directories: directories, batch: batch, beforeLaunch: beginTransfer)
                } catch {
                    try await stage.discard()
                    throw error
                }
                try await stage.discard()
                for entry in entries { await notice("Add  \(entry.name.displayPath)") }
                if batch != nil { await notice("Published \(covered.count) items with Whisk") }
                if preview.changes.contains(where: { ($0.transfersFile || $0.isLink) && !stagedNames.contains($0.name) }) {
                    await notice("rsync • Comparing existing files and transferring remaining items.")
                    await engineChanged(.rsync)
                }
                let staged = completed
                guard let stream else { return try await command.run() }
                return try await command.run { await stream($0, $1, staged) }
            }
        }
        let command = try await verifiedCommand()
        try await willApply(command, 0)
        await engineChanged(.rsync)
        guard let stream else { return try await command.run() }
        return try await command.run { await stream($0, $1, 0) }
    }
}

/// All writes before approval is rechecked go into an unpredictable, private
/// directory. Never derive a cleanup path from a server reply or a filename.
struct ParallelStage: Sendable {
    let plan: SyncPlan
    let folders: FolderPair
    let journal: URL
    var id = UUID()
    var isSnapshot = false
    var root: String { "/private/tmp/pairsync-stage-" + id.uuidString }
    var recorded: Bool { FileManager.default.fileExists(atPath: journal.path) }

    func retireInterruptedCopy() async throws {
        guard recorded else { return }
        let data = try Data(contentsOf: journal)
        guard let previous = UUID(uuidString: String(decoding: data, as: UTF8.self)) else {
            throw UserError("The temporary transfer record is damaged. Check the recovery folder.")
        }
        try await ParallelStage(plan: plan, folders: folders, journal: journal, id: previous, isSnapshot: isSnapshot).discard()
    }

    var source: SyncEndpoint { plan.source }
    var target: SyncEndpoint { plan.destination }

    struct Entry: Sendable {
        let name: String
        let file: SFTP.File
        let token: String
        let record: [String]
        let sourceID: String
        let usingWhisk: Bool
    }

    // Both Macs run the same fixed helpers. Pass even awkward file names as
    // binary stdin and pin the working directory to the reviewed device/inode.
    func command(_ endpoint: SyncEndpoint, _ program: String, _ fields: [String],
                 cleanup: Bool = false, beforeLaunch: (@Sendable () throws -> Void)? = nil) throws -> Command {
        let dir = cleanup ? "/private/tmp" : endpoint.dir
        let id = try folders.id(for: endpoint, source: endpoint == source)
        let body = Self.common + "\n" + (cleanup ? "" : "abort unless identity(File.stat('.')) == expected\n") + program
        let input = ([id, root] + fields).nulDelimited
        let ruby = "exec \(RemoteHost.ruby) \(shellQuote(body))"
        if let host = endpoint.host {
            let script = try host.checkedDirectory(dir) + "\n" + ruby
            return Command("/usr/bin/ssh", host.ssh.options + [host.name, "sh -c \(shellQuote(script))"],
                           input: input, beforeLaunch: beforeLaunch)
        }
        return Command("/bin/sh", ["-c", "cd -P \(shellQuote(dir)) || exit 1\n" + ruby],
                       input: input, beforeLaunch: beforeLaunch)
    }

    func record() throws {
        if !recorded { try Data(id.uuidString.utf8).write(to: journal, options: .atomic) }
    }

    func prepare(_ change: FileChange, usingWhisk: Bool,
                 notice: @Sendable (String) async -> Void) async throws -> Entry? {
        let fields = [change.name, String(change.size), usingWhisk ? "whisk" : "sftp"]
        let answer = try await command(source, Self.probe, fields).run().output()
        if answer.hasPrefix("skip:") {
            await notice("rsync • \(change.displayPath) • \(answer.dropFirst(5))")
            return nil
        }
        let info = answer.components(separatedBy: ":")
        guard info.count == 6, let mode = Int(info[2]), (0...0o777).contains(mode),
              info.allSatisfy({ Int64($0) != nil }) else { throw UserError("Unexpected file attributes.") }
        try record()
        let token = UUID().uuidString
        let made = try await command(target, Self.create, [token, String(change.size), usingWhisk ? "whisk" : "sftp"]).run().output()
        let upload = source.host == nil
        let original = source.dir.withSlash + change.name
        let path = root + "/" + token
        let file = SFTP.File(local: upload ? original : path, remote: upload ? path : original,
                             upload: upload, size: change.size,
                             localID: upload ? info.prefix(2).joined(separator: ":") : made,
                             sparse: plan.sparseFiles)
        return Entry(name: change.name, file: file, token: token,
                     record: [change.name, token, made, String(change.size)] + info.dropFirst(2),
                     sourceID: info.prefix(2).joined(separator: ":"), usingWhisk: usingWhisk)
    }

    func seal(_ entry: Entry) async throws -> Entry {
        var record = entry.record
        let fields = [entry.token, record[2], record[3], entry.usingWhisk ? "whisk" : "sftp"]
        let stamp = try await command(target, Self.seal, fields).run().output()
        let values = stamp.components(separatedBy: ":")
        guard values.count == 7, values.allSatisfy({ Int64($0) != nil }) else {
            throw UserError("Can't verify the staged file.")
        }
        if entry.usingWhisk { record[2] = values.prefix(2).joined(separator: ":") }
        return Entry(name: entry.name, file: entry.file, token: entry.token, record: record + [stamp],
                     sourceID: entry.sourceID, usingWhisk: entry.usingWhisk)
    }

    @discardableResult
    func publish(_ entries: [Entry], directories: [String], batch: StagedBatch?, meter: ScanMeter? = nil,
                 beforeLaunch: @escaping @Sendable () throws -> Void) async throws -> String {
        var input = [String(directories.count)] + directories + entries.flatMap(\.record)
        var program = Self.publish
        if let batch {
            if let check = batch.receiver {
                input = [check.parent, check.helper, String(check.entries), String(check.bytes),
                         check.logicalBytes.map(String.init) ?? "-"] + input
            }
            input = [batch.token, batch.seal, batch.receiver != nil ? "receipt" : batch.named ? "named" : "numbered", String(batch.names.count)] + batch.names + input
            program = Self.treeChecks + "\n" + Self.publishTrees + "\n" + program
        }
        let result = try await command(target, program, input, beforeLaunch: beforeLaunch).captured(meter: meter)
        return try result.treeOutput(at: target, numberedRoots: batch?.named == false ? batch?.names : nil)
    }

    func discard() async throws {
        // Cancellation must still reap the private files, including partials.
        let endpoint = isSnapshot ? source : target
        try await Task.detached {
            do {
                _ = try await command(endpoint, Self.cleanup, [], cleanup: true).run().output()
                try FileManager.default.removeItem(at: journal)
            } catch {
                throw UserError("Couldn't remove temporary files at \(endpoint.host?.name ?? "This Mac"):\(root). \(error.localizedDescription)")
            }
        }.value
    }

    static let common = #"""
    STDIN.binmode
    expected, root, *fields = STDIN.read.split("\0")
    def identity(s)
      "#{s.dev}:#{s.ino}"
    end
    def stamp(s)
      [identity(s), s.size, s.mtime.to_i, s.mtime.nsec, s.ctime.to_i, s.ctime.nsec].join(":")
    end
    def private_dir(path)
      s = File.lstat(path)
      abort unless s.directory? && s.owned? && s.mode & 07777 == 0700
    end
    def parents(name)
      parts = name.split("/")
      leaf = parts.pop
      parts.each_with_index do |part, i|
        yield parts.take(i+1).join("/")
        s = File.lstat(part)
        abort unless s.directory?
        Dir.chdir(part)
        abort unless identity(File.stat(".")) == identity(s)
      end
      leaf
    end
    """#

    // Allocation and metadata checks apply to both engines. Compression is
    // only a trade-off between parallel SFTP and rsync -z, never a Whisk veto.
    private static let probe = #"""
    def skip(reason)
      print "skip:" + reason
      exit
    end
    name, size, engine = fields
    leaf = parents(name) {}
    File.open(leaf, File::RDONLY | File::NOFOLLOW | File::NONBLOCK) do |file|
      s = file.stat
      abort unless s.file? && s.size == Integer(size)
      skip("Sparse file.") if s.blocks * 512 < s.size
      skip("Special permission bits.") if s.mode & 07000 != 0
      skip("Multiple hard links.") if s.nlink != 1
      if engine == "sftp"
        require "zlib"
        length = [65536, s.size].min
        # Archive headers and padding alone do not represent the payload.
        compressible = [0, (s.size-length)/2, s.size-length].all? do |pos|
          file.seek(pos)
          sample = file.read(length)
          abort unless sample && sample.bytesize == length
          Zlib::Deflate.deflate(sample, 1).bytesize < length * 0.90
        end
        skip("All samples compress well with rsync.") if compressible
      end
      print [identity(s), s.mode & 0777, s.mtime.to_i, s.mtime.nsec, s.gid].join(":")
    end
    """#

    static let create = #"""
    token, size, engine = fields
    tmp = File.dirname(root)
    abort if (tmp + "/").start_with?(File.realpath(".") + "/") || Dir.pwd == "/"
    abort unless File.stat(tmp).dev == File.stat(".").dev
    Dir.mkdir(root, 0700) unless File.exist?(root)
    private_dir(root)
    if engine == "whisk"
      File.chown(nil, Process.gid, root) if token.start_with?("tree-")
      # Whisk creates a new file exclusively. Pin the private parent until seal.
      print identity(File.lstat(root))
      exit
    end
    File.open(root + "/" + token, File::WRONLY | File::CREAT | File::EXCL, 0600) do |file|
      file.truncate(Integer(size))
      print identity(file.stat)
    end
    """#

    private static let seal = #"""
    private_dir(root)
    token, id, size, engine = fields
    path = root + "/" + token
    s = File.lstat(path)
    abort unless s.file? && s.owned? && s.nlink == 1 && s.size == Integer(size)
    if engine == "whisk"
      abort unless identity(File.lstat(root)) == id
      File.open(path, File::RDONLY | File::NOFOLLOW) do |file|
        abort unless identity(file.stat) == identity(s)
        file.chmod(0600)
        print stamp(file.stat)
      end
    else
      abort unless identity(s) == id
      print stamp(s)
    end
    """#

    // A link is an atomic create-if-absent on the same volume. Unlike rename
    // or --link-dest it cannot replace a late arrival. Keep parents in the
    // reviewed rsync manifest so it applies their final modes and timestamps.
    private static let publish = #"""
    private_dir(root)
    dirs = fields.shift(Integer(fields.shift))
    created = {}
    fields.each_slice(9) do |name, token, id, size, mode, sec, nsec, gid, sealed|
      path = root + "/" + token
      Dir.chdir(".") do
        leaf = parents(name) do |part|
          if dirs.include?(part) && !created[part]
            Dir.mkdir(File.basename(part), 0700)
            created[part] = true
          end
        end
        File.open(path, File::RDWR | File::NOFOLLOW) do |file|
          s = file.stat
          abort unless s.file? && s.owned? && s.nlink == 1 && identity(s) == id && s.size == Integer(size)
          abort "The staged file changed. Preview again." unless stamp(s) == sealed
          group = Process.groups.include?(Integer(gid)) ? Integer(gid) : File.stat(".").gid
          file.chown(nil, group) unless s.gid == group
          file.chmod(Integer(mode))
          time = Time.at(Integer(sec), Integer(nsec), :nanosecond)
          File.utime(time, time, path)
          abort unless identity(File.lstat(path)) == id
          File.link(path, leaf)
          File.unlink(path)
        end
      end
    end
    """#

    private static let cleanup = #"""
    # Cloned folders may be read-only. Only change private directories,
    # never a file or the target of a symlink.
    def remove_tree(path)
      s = File.lstat(path)
      return File.unlink(path) unless s.directory?
      abort unless s.owned?
      File.lchmod(0700, path) unless s.mode & 0700 == 0700
      Dir.each_child(path) { |child| remove_tree(path + "/" + child) }
      Dir.rmdir(path)
    end
    exit unless File.exist?(root)
    private_dir(root)
    Dir.each_child(root) do |token|
      path = root + "/" + token
      if token.match?(/\A(?:tree-[A-F0-9-]{36}|\.whisk-[a-zA-Z0-9]{6})\z/)
        # Only our private clone, staged tree, or interrupted Whisk container.
        # Do not follow symlinks when removing entries.
        if token.start_with?(".whisk-")
          private_dir(path)
          abort unless (Dir.children(path) - ["root"]).empty?
        end
        remove_tree(path)
      else
        # Whisk's private directory schedule is a sibling of its batch.
        abort unless token.match?(/\A(?:[A-F0-9-]{36}|tree-[A-F0-9-]{36}\.folders)\z/)
        File.unlink(path)
      end
    end
    Dir.rmdir(root)
    """#
}


extension ParallelStage {
    init(preview: SyncPreview, journal: URL, isSnapshot: Bool = false) {
        self.init(plan: preview.plan, folders: preview.folders, journal: journal, isSnapshot: isSnapshot)
    }
}

/// Compile a disjoint partition of a single immutable review. The rsync
/// writer gets the complement of *published* names, never speculative jobs.
struct TransferQueues {
    let trees: [WhiskTree]
    let covered: Set<String>
    let individual: [FileChange]

    init(_ preview: SyncPreview, minimum: Int64, whisk: Bool) {
        let groups = whisk && preview.accelerationBlocker == nil ? WhiskTree.candidates(preview.changes) : []
        trees = groups
        let owned = Set(groups.lazy.flatMap { $0.members.lazy.map(\.name) })
        covered = owned
        individual = preview.parallelCandidates(minimum: minimum).filter { !owned.contains($0.name) }
    }
}
