import Foundation

/// Group all new subtrees into one Whisk stream. Keep the exact review for verification,
/// including empty folders, hidden files, and links. Never stage a child twice.
struct WhiskTree: Sendable {
    let name: String
    let members: [FileChange]
    let size: Int64

    func manifest(index: Int) -> [String] {
        members.flatMap { change -> [String] in
            let relative = String(decoding: change.name.utf8.dropFirst(name.utf8.count + 1), as: UTF8.self)
            let kind = change.isDirectory ? "d" : change.isLink ? "l" : String(change.size)
            return [relative.isEmpty ? String(index) : "\(index)/" + relative, kind]
        }
    }

    // Private clones use numeric roots. Only translate them for display.
    static func reviewedPath(_ path: String, roots: [String]) -> String? {
        let first = path.firstComponent
        guard let index = Int(first), roots.indices.contains(index), String(index) == first else { return nil }
        return roots[index] + path.dropFirst(first.count)
    }

    static func candidates(_ changes: [FileChange]) -> [WhiskTree] {
        let added = Set(changes.lazy.filter { $0.kind == .add && $0.isDirectory }.map(\.name))
        // Avoid clone and helper overhead on small jobs. Also batch flat selections.
        let files = changes.lazy.filter { $0.kind == .add && $0.transfersFile }
        let batchCount = 2_000
        let manyFiles = files.prefix(batchCount).count == batchCount
        guard manyFiles || !added.isEmpty || files.filter({ $0.size >= 256 << 20 }).prefix(2).count == 2 else { return [] }
        let bytes = files.reduce(Int64(0)) { $0 + $1.size }
        guard bytes > 0, manyFiles || bytes >= 64 << 20 else { return [] }
        var groups = [String: [FileChange]]()
        for change in changes {
            var prefix = ""
            for part in change.name.utf8.split(separator: 47) {
                if !prefix.isEmpty { prefix += "/" }
                prefix += String(decoding: part, as: UTF8.self)
                if added.contains(prefix) || (prefix == change.name && change.kind == .add && change.transfersFile) {
                    groups[prefix, default: []].append(change)
                    break
                }
            }
        }
        return groups.keys.sorted().compactMap { name in
            guard let members = groups[name], members.allSatisfy({
                $0.kind == .add && ($0.transfersFile || $0.isDirectory || $0.isLink)
            }) else { return nil }
            let size = members.reduce(Int64(0)) { $0 + ($1.transfersFile ? $1.size : 0) }
            return WhiskTree(name: name, members: members, size: size)
        }
    }
}

extension ToolResult {
    // On failure the helper writes the literal relative path separately from
    // stderr, so newlines and Unicode survive until displayPath escapes them.
    func treeOutput(at endpoint: SyncEndpoint, numberedRoots: [String]? = nil) throws -> String {
        guard status != 0, let marker = out.range(of: "entry\0") else { return try output() }
        let raw = String(out[marker.upperBound...])
        let name = numberedRoots.flatMap { WhiskTree.reviewedPath(raw, roots: $0) } ?? raw
        throw UserError("\(failure): \(name.displayPath) (\(endpoint.machine.displayPath))")
    }
}

extension ParallelStage {
    struct TreeSeal {
        let digest: String
        let repeatedBytes: Int64

        init(_ output: String) throws {
            let parts = output.split(separator: ":", omittingEmptySubsequences: false)
            guard parts.count == 2, parts[0].count == 64, parts[0].allSatisfy(\.isHexDigit),
                  let bytes = Int64(parts[1]), bytes >= 0 else { throw UserError("Invalid folder receipt.") }
            digest = String(parts[0])
            repeatedBytes = bytes
        }
    }

    struct ReceiverCheck {
        let parent: String
        let helper: String
        let entries: Int
        let bytes: Int64
        let logicalBytes: Int64?
    }

    struct StagedBatch {
        let names: [String]
        let token: String
        let seal: String
        var named = false
        var receiver: ReceiverCheck?
    }

    func stageTrees(_ trees: [WhiskTree], size: Int64, snapshot: ParallelStage, engine: WhiskTransfer,
                    onCopy: @Sendable () async -> Void,
                    progress: @escaping @Sendable (WhiskTransfer.Sample) async -> Void) async throws -> StagedBatch {
        let token = "tree-" + UUID().uuidString
        let names = trees.map(\.name)
        let manifest = [".", "d"] + trees.enumerated().flatMap { $1.manifest(index: $0) }
        try snapshot.record()
        let fields = [token, String(names.count)] + names + manifest
        let clone = try await snapshot.command(source, Self.treeChecks + "\n" + Self.cloneTree, fields)
            .run().treeOutput(at: source, numberedRoots: names)
        guard let repeated = Int64(clone), repeated >= 0, repeated <= size else { throw UserError("Invalid clone size.") }
        try record()
        let parent = try await command(target, Self.create, [token, "0", "whisk"]).run().output()
        let upload = source.host == nil
        let original = snapshot.root + "/" + token
        let destination = root + "/" + token
        let file = SFTP.File(local: upload ? original : destination, remote: upload ? destination : original,
                             upload: upload, size: size - repeated, localID: "", sparse: false)
        await onCopy()
        try await engine.copy(file, sourceID: nil, entries: manifest.count / 2) { sample in
            // The snapshot uses numeric root names. Show the reviewed paths in the UI.
            var display = sample
            display.path = sample.path.flatMap { WhiskTree.reviewedPath($0, roots: names) }
            await progress(display)
        }
        let result = try await command(target, Self.treeChecks + "\n" + Self.sealTree,
                                       [token, parent] + manifest).run().treeOutput(at: target, numberedRoots: names)
        let seal = try TreeSeal(result)
        guard seal.repeatedBytes == repeated else { throw UserError("Hard links differ from the source clone.") }
        return StagedBatch(names: names, token: token, seal: seal.digest)
    }

    static let expandTree = #"""
    abort unless identity(File.stat(".")) == expected
    $descendants = Digest::SHA256.new
    $expand = true
    STDOUT.binmode
    digest = Digest::SHA256.new
    links = {}
    fields.sort.each { |name| scan(name, name, nil, digest, nil, links) }
    print $descendants.hexdigest
    """#

    static let treeChecks = #"""
    require "digest/sha2"
    def entry_error(reason, name)
      STDOUT.binmode.write("entry\0", name) unless name == "."
      abort reason
    end
    def scan(path, name, approved, digest, original, links)
      s = File.lstat(path)
      # The private source clone may contain special entries omitted from the review.
      return if original && !approved.key?(name) && (s.pipe? || s.socket? || s.chardev? || s.blockdev?)
      kind = if s.directory?
        "d"
      elsif s.symlink?
        "l"
      elsif s.file?
        entry_error("Sparse file requires rsync", name) if s.blocks * 512 < s.size
        if s.nlink > 1
          group = links[identity(s)] ||= [s.nlink, 0, s.size, name]
          entry_error("Hard link changed", name) unless group[0] == s.nlink && group[2] == s.size
          group[1] += 1
        end
        s.size.to_s
      else
        entry_error("Unsupported #{s.ftype}", name)
      end
      entry_error("Special permissions require rsync", name) unless s.mode & 07000 == 0
      entry_error("Folder differs from preview", name) if approved && approved.delete(name) != kind
      if original && name != "."
        index, tail = name.split("/", 2)
        source = original.fetch(Integer(index))
        source += "/" + tail if tail
        if s.symlink?
          entry_error("Link differs from source", name) unless File.readlink(path) == File.readlink(source)
        end
        live = File.lstat(source)
        entry_error("Unsupported source metadata", name) unless live.gid == Process.gid && live.mode == s.mode
        # clonefile can reset the modification time of populated folders.
        File.utime(live.mtime, live.mtime, path) if s.directory? && live.mtime != s.mtime
      end
      record = [name, kind, stamp(s), s.nlink].join("\0") << "\0"
      digest << record
      if $expand
        $descendants << record if name.include?("/")
        STDOUT.write(name, "\0")
      end
      return unless s.directory?
      Dir.children(path, encoding: Encoding::BINARY).sort.each do |child|
        scan(path + "/" + child, name == "." ? child : name + "/" + child, approved, digest, original, links)
      end
    rescue SystemCallError => error
      entry_error("Cannot inspect entry (#{error.class})", name)
    end
    def check_tree(path, manifest = nil, original = nil)
      # Expanding every path and type as an argument overflows the Ruby stack on large trees.
      approved = manifest.each_slice(2).to_h if manifest
      digest = Digest::SHA256.new
      links = {}
      scan(path, ".", approved, digest, original, links)
      entry_error("Incomplete folder", approved.each_key.first) if approved && !approved.empty?
      # Whisk sends one payload per inode. Every alias must belong to this private tree.
      repeated = links.values.sum do |expected, seen, size, first|
        entry_error("Hard link outside staged folder", first) unless seen == expected
        (seen - 1) * size
      end
      [digest.hexdigest, repeated]
    end
    """#

    private static let cloneTree = #"""
    require "fiddle"
    token = fields.shift
    names = fields.shift(Integer(fields.shift))
    abort if (File.dirname(root) + "/").start_with?(File.realpath(".") + "/") || Dir.pwd == "/"
    Dir.mkdir(root, 0700) unless File.exist?(root)
    private_dir(root)
    dest = root + "/" + token
    ptr = Fiddle::TYPE_VOIDP
    clone = Fiddle::Function.new(Fiddle::Handle::DEFAULT["clonefile"], [ptr, ptr, Fiddle::TYPE_INT], Fiddle::TYPE_INT)
    # CLONE_NOFOLLOW_ANY. Never fall back to a second full copy on the source.
    Dir.mkdir(dest, 0700)
    names.each_with_index do |name, index|
      entry_error("Can't clone the source folder", index.to_s) unless clone.call(name, dest + "/" + index.to_s, 8) == 0
    end
    print check_tree(dest, fields, names).last
    """#

    static let sealTree = #"""
    token, parent, *manifest = fields
    private_dir(root)
    abort unless identity(File.lstat(root)) == parent
    print check_tree(root + "/" + token, manifest.empty? ? nil : manifest).join(":")
    """#

    static let checkPublishedRoots = #"""
    require "digest/sha2"
    recorded = fields.shift
    roots = Digest::SHA256.new
    fields.each { |name| roots << stamp(File.lstat(name)) << "\0" }
    abort "A copied item changed after publication. Undo was not enabled." unless recorded == roots.hexdigest
    """#

    static let publishTrees = #"""
    require "fiddle"
    ptr = Fiddle::TYPE_VOIDP
    move = Fiddle::Function.new(Fiddle::Handle::DEFAULT["renamex_np"], [ptr, ptr, Fiddle::TYPE_INT], Fiddle::TYPE_INT)
    private_dir(root)
    token, sealed, layout = fields.shift(3)
    batch = root + "/" + token
    names = fields.shift(Integer(fields.shift))
    if layout == "receipt"
      parent, helper, entries, bytes, logical = fields.shift(5)
      helper = File.join(Dir.home, ".local/lib/pairsync/0.3.0/stage-v4/whisk") if helper.empty?
      abort unless identity(File.lstat(root)) == parent
      initial = File.lstat(batch)
      abort unless initial.directory?
      abort "Unexpected top-level items" unless Dir.children(batch, encoding: Encoding::BINARY).sort == names.sort
      # The authenticated receiver seal binds both the directory schedule and
      # the writer's metadata. Require fresh folder results before any move.
      result = nil
      IO.popen([helper, "--whisk-check-folders"], "r+") do |pipe|
        pipe.binmode.write(sealed, "\0", batch)
        pipe.close_write
        pipe.each_line do |line|
          abort if result
          if line.start_with?("progress:")
            STDOUT.write(line)
            STDOUT.flush
          else
            result = line.chomp.split(":")
          end
        end
      end
      abort "The staged folder changed or could not be checked." unless $?.success? && result && result.length == 6
      actual, count, files, unique, total, undo = result
      abort "The staged folder changed" unless actual == sealed && count == entries && unique == bytes
      abort "Whisk and rsync reported different contents" unless logical == "-" || total == logical
      abort unless undo.match?(/\A[0-9a-f]{64}\z/) && files.match?(/\A[0-9]+\z/) && Integer(files) < Integer(entries)
      private_dir(root)
      abort unless identity(File.lstat(root)) == parent && stamp(File.lstat(batch)) == stamp(initial)
      published = Digest::SHA256.new
      layout = "named"
    else
      abort "The staged folder changed" unless check_tree(batch).first == sealed
    end
    names.each_with_index do |name, index|
      item = layout == "named" ? name : index.to_s
      path = batch + "/" + item
      Dir.chdir(".") do
        leaf = parents(name) {}
        # RENAME_EXCL fails even if a late arrival is an empty folder.
        entry_error("Can't publish new folder", item) unless move.call(path, leaf, 4) == 0
        published << stamp(File.lstat(leaf)) << "\0" if published
      end
    end
    puts [files, undo, published.hexdigest].join(":") if undo
    """#
}

/// Keep the receipt small even for millions of descendants. Expansion is
/// deferred until an Undo request and must reproduce the private tree seal.
struct CopiedTrees: Codable, Equatable, Sendable {
    let roots: [String]
    let digest: String

    func expand(at target: SyncEndpoint, expected: String) async throws -> Set<String> {
        guard !roots.isEmpty, roots.allSatisfy(\.isItemName), digest.count == 64 else { throw RecoveryStore.invalid }
        let program = ParallelStage.common + "\n" + ParallelStage.treeChecks + "\n" + ParallelStage.expandTree
        let result = try await target.metadataCommand(program, fields: [expected, "unused"] + roots).run()
        var rows = try result.treeOutput(at: target).split(separator: "\0", omittingEmptySubsequences: false)
        guard rows.popLast() == digest[...] else {
            throw UserError("The copied folder changed after the sync. Undo stopped to protect later edits.")
        }
        let allowed = Set(roots)
        let paths = Set(rows.map(String.init))
        guard paths.count == rows.count, allowed.isSubset(of: paths),
              paths.allSatisfy({ $0.isRelativeItemPath && allowed.contains($0.firstComponent) }) else {
            throw RecoveryStore.invalid
        }
        return paths
    }
}

extension SyncEndpoint {
    func metadataCommand(_ program: String, fields: [String]) throws -> Command {
        let ruby = "exec \(RemoteHost.ruby) \(shellQuote(program))"
        if let host {
            let script = try host.checkedDirectory(dir) + "\n" + ruby
            return Command("/usr/bin/ssh", host.ssh.options + [host.name, "sh -c \(shellQuote(script))"], input: fields.nulDelimited)
        }
        return Command("/bin/sh", ["-c", "cd -P \(shellQuote(dir)) || exit 1\n" + ruby], input: fields.nulDelimited)
    }
}
