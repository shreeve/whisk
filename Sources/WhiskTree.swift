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

extension ParallelStage {
    struct StagedBatch {
        let names: [String]
        let token: String
        let seal: String
        var named = false
    }

    func stageTrees(_ trees: [WhiskTree], size: Int64, snapshot: ParallelStage, engine: WhiskTransfer,
                    onCopy: @Sendable () async -> Void,
                    progress: @escaping @Sendable (WhiskTransfer.Sample) async -> Void) async throws -> StagedBatch {
        let token = "tree-" + UUID().uuidString
        let names = trees.map(\.name)
        let manifest = [".", "d"] + trees.enumerated().flatMap { $1.manifest(index: $0) }
        try snapshot.record()
        let fields = [token, String(names.count)] + names + manifest
        _ = try await snapshot.command(source, Self.treeChecks + "\n" + Self.cloneTree, fields).run().output()
        try record()
        let parent = try await command(target, Self.create, [token, "0", "whisk"]).run().output()
        let upload = source.host == nil
        let original = snapshot.root + "/" + token
        let destination = root + "/" + token
        let file = SFTP.File(local: upload ? original : destination, remote: upload ? destination : original,
                             upload: upload, size: size, localID: "", sparse: false)
        await onCopy()
        try await engine.copy(file, sourceID: nil, entries: manifest.count / 2) { sample in
            // The snapshot uses numeric root names. Show the reviewed paths in the UI.
            var display = sample
            if let path = sample.path {
                let parts = path.split(separator: "/", maxSplits: 1)
                if let first = parts.first, let index = Int(first), names.indices.contains(index) {
                    display.path = names[index] + path.dropFirst(first.count)
                } else {
                    display.path = nil
                }
            }
            await progress(display)
        }
        let seal = try await command(target, Self.treeChecks + "\n" + Self.sealTree,
                                    [token, parent] + manifest).run().output()
        guard seal.count == 64, seal.allSatisfy(\.isHexDigit) else { throw UserError("Invalid folder receipt.") }
        return StagedBatch(names: names, token: token, seal: seal)
    }

    // The source clone isolates a changing live tree. Check every byte of every
    // path against the preview before sending, then independently on receipt.
    static let treeChecks = #"""
    require "digest/sha2"
    def scan(path, name, approved, digest, original)
      s = File.lstat(path)
      # The private source clone may contain special entries omitted from the review.
      return if original && !approved.key?(name) && (s.pipe? || s.socket? || s.chardev? || s.blockdev?)
      kind = if s.directory?
        "d"
      elsif s.symlink?
        "l"
      elsif s.file? && s.nlink == 1 && s.blocks * 512 >= s.size
        s.size.to_s
      end
      abort "Unsupported folder entry" unless kind && s.mode & 07000 == 0
      abort "Folder differs from preview" if approved && approved.delete(name) != kind
      if original && name != "."
        index, tail = name.split("/", 2)
        source = original.fetch(Integer(index))
        source += "/" + tail if tail
        if s.symlink?
          abort "Link differs from source" unless File.readlink(path) == File.readlink(source)
        end
        live = File.lstat(source)
        abort "Unsupported source metadata" unless live.gid == Process.gid && live.mode == s.mode
        # clonefile can reset the modification time of populated folders.
        File.utime(live.mtime, live.mtime, path) if s.directory? && live.mtime != s.mtime
      end
      digest << name << "\0" << kind << "\0" << stamp(s) << "\0"
      return unless s.directory?
      Dir.children(path, encoding: Encoding::BINARY).sort.each do |child|
        scan(path + "/" + child, name == "." ? child : name + "/" + child, approved, digest, original)
      end
    end
    def check_tree(path, manifest = nil, original = nil)
      # Expanding every path and type as an argument overflows the Ruby stack on large trees.
      approved = manifest.each_slice(2).to_h if manifest
      digest = Digest::SHA256.new
      scan(path, ".", approved, digest, original)
      abort "Incomplete folder" if approved && !approved.empty?
      digest.hexdigest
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
      abort "Can't clone the source folder" unless clone.call(name, dest + "/" + index.to_s, 8) == 0
    end
    check_tree(dest, fields, names)
    """#

    static let sealTree = #"""
    token, parent, *manifest = fields
    private_dir(root)
    abort unless identity(File.lstat(root)) == parent
    print check_tree(root + "/" + token, manifest.empty? ? nil : manifest)
    """#

    static let publishTrees = #"""
    require "fiddle"
    ptr = Fiddle::TYPE_VOIDP
    move = Fiddle::Function.new(Fiddle::Handle::DEFAULT["renamex_np"], [ptr, ptr, Fiddle::TYPE_INT], Fiddle::TYPE_INT)
    private_dir(root)
    token, sealed, layout = fields.shift(3)
    batch = root + "/" + token
    abort "The staged folder changed" unless check_tree(batch) == sealed
    names = fields.shift(Integer(fields.shift))
    names.each_with_index do |name, index|
      path = batch + "/" + (layout == "named" ? name : index.to_s)
      Dir.chdir(".") do
        leaf = parents(name) {}
        # RENAME_EXCL fails even if a late arrival is an empty folder.
        abort "Can't publish new folder" unless move.call(path, leaf, 4) == 0
      end
    end
    """#
}
