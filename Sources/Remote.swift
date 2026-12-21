import CWhisk
import Foundation

struct SSH: Equatable, Sendable {
    let config: String?
    let helper: String
    var thunderbolt: ThunderboltRoute?

    init(config: String? = nil, helper: String = WhiskJob.installed) {
        self.config = config
        self.helper = helper
    }

    /// ssh never has a terminal. Share the authenticated connection across folder loads.
    var options: [String] {
        var options = config.map { ["-F", $0] } ?? []
        if let thunderbolt { options += thunderbolt.options }
        options += [
            "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "ServerAliveInterval=15",
            "-o", "ClearAllForwardings=yes", "-o", "UpdateHostKeys=no"
        ]
        if let dir = Self.controlDirectory {
            options += ["-o", "ControlMaster=auto", "-o", "ControlPath=\(dir)/\(thunderbolt?.socket ?? "%C")", "-o", "ControlPersist=60"]
        }
        return options
    }

    /// A private directory for control sockets. Socket paths are capped at 104 bytes and ssh
    /// appends 17 while creating one, so this must be short ($TMPDIR is too long). If the
    /// directory isn't ours alone, skip multiplexing rather than trust it.
    static var controlDirectory: String? {
        let dir = "/tmp/pairsync-\(getuid())"
        let fm = FileManager.default
        try? fm.createDirectory(atPath: dir, withIntermediateDirectories: false, attributes: [.posixPermissions: 0o700])
        guard let attributes = try? fm.attributesOfItem(atPath: dir),
              attributes[.type] as? FileAttributeType == .typeDirectory,
              (attributes[.ownerAccountID] as? NSNumber)?.uint32Value == getuid(),
              (attributes[.posixPermissions] as? NSNumber)?.intValue == 0o700
        else { return nil }
        return dir
    }
}

/// A connected host is a value. Plans and delete confirmations keep their own copy.
struct RemoteHost: Equatable, Sendable {
    let name: String
    private(set) var ssh: SSH
    private(set) var isThisMac: Bool
    private var bootSession: String?
    private(set) var master: SSHMaster?

    /// Ports belong in the SSH config.
    init?(_ name: String, ssh: SSH = SSH()) {
        let parts = name.split(separator: "@", omittingEmptySubsequences: false)
        guard parts.count <= 2, parts.allSatisfy({ !$0.isEmpty && !$0.hasPrefix("-") }),
              name.allSatisfy({ $0.isLetter || $0.isNumber || "._-+%@".contains($0) })
        else { return nil }
        self.name = name
        self.ssh = ssh
        let host = String(parts.last ?? "").lowercased()
        isThisMac = host == "localhost" || host == "127.0.0.1"
    }

    /// Use the Mac's boot session to recognize loopback even through ~/.ssh/config
    /// aliases. The value is not logged or persisted.
    private static let localBootSession: String? = {
        var length = 0
        guard sysctlbyname("kern.bootsessionuuid", nil, &length, nil, 0) == 0 else { return nil }
        var bytes = [UInt8](repeating: 0, count: length)
        guard sysctlbyname("kern.bootsessionuuid", &bytes, &length, nil, 0) == 0 else { return nil }
        return String(decoding: bytes.prefix { $0 != 0 }, as: UTF8.self)
    }()

    private static let sessionProbe = #"/usr/sbin/sysctl -n kern.bootsessionuuid 2>/dev/null || uname -n"#

    func shell(_ script: String, input: Data? = nil, connecting: Bool = false) async throws -> String {
        let command = Command("/usr/bin/ssh", ssh.options + [name, "sh -c \(shellQuote(script))"], input: input)
        return try await command.run().sshOutput(for: name, connecting: connecting)
    }

    mutating func connect(preferThunderbolt: Bool = true) async throws -> String {
        do {
            return try await connectOnce(preferThunderbolt: preferThunderbolt)
        } catch let first as SSHConnectionIssue {
            guard let retry = first.localRetryName, var local = RemoteHost(retry, ssh: ssh) else { throw first }
            try Task.checkCancellation()
            do {
                let home = try await local.connectOnce(preferThunderbolt: preferThunderbolt)
                self = local
                return home
            } catch let second as SSHConnectionIssue {
                throw SSHConnectionIssue(reason: second.reason, host: second.host,
                                         detail: first.detail + "\n" + second.detail)
            }
        }
    }

    private mutating func connectOnce(preferThunderbolt: Bool) async throws -> String {
        ssh.thunderbolt = nil
        let script = #"printf 'PairSync\0%s\0%s' "$PWD" "$(\#(Self.sessionProbe))""#
        let fields = try await shell(script, connecting: true).components(separatedBy: "\0")
        guard fields.count == 3, fields[0].hasSuffix("PairSync"), fields[1].isAbsoluteFolder,
              !fields[2].isEmpty
        else { throw UserError("Unexpected login response from \(name).") }
        bootSession = fields[2]
        isThisMac = isThisMac || fields[2] == Self.localBootSession
        if preferThunderbolt, let direct = try await preferredSSH(session: fields[2], home: fields[1]) {
            ssh = direct
        }
        master = try await SSHMaster.pin(self, home: fields[1])
        try Task.checkCancellation()
        return fields[1]
    }

    /// Run all guard checks in the same remote working directory as the action.
    func checkedDirectory(_ dir: String) throws -> String {
        guard dir.isAbsoluteFolder, let bootSession else { throw UserError("Reconnect to \(name) and review the folder.") }
        return #"""
        cd -P \#(shellQuote(dir)) || exit 1
        [ "$(\#(Self.sessionProbe))" = \#(shellQuote(bootSession)) ] || {
            echo "The remote machine changed. Reconnect and review the folders again." >&2
            exit 1
        }
        """#
    }

    private static let statVersions = #"""
    case "$(uname)" in
        Darwin) xargs -0 stat -f '%d:%i:%z:%p:%.9Fm:%.9Fc' ;;
        *) xargs -0 stat -c '%d:%i:%s:%f:%y:%z' ;;
    esac
    """#

    /// One record per path, in input order. No filenames are parsed from stat.
    func versions(_ paths: [String], in dir: String) async throws -> String {
        guard !paths.isEmpty else { return "" }
        let script = try checkedDirectory(dir) + "\n" + Self.statVersions
        let output = try await shell(script, input: paths.lazy.map { "./" + $0 }.nulDelimited)
        guard output.utf8.last == 10, output.utf8.lazy.filter({ $0 == 10 }).count == paths.count else {
            throw UserError("Can't verify the files on \(name). Please refresh the folder.")
        }
        return String(output.dropLast())
    }

    private func browsePeer(_ dir: String) async throws -> (String, String) {
        guard dir.isAbsoluteFolder else { throw UserError("Choose a folder with an absolute path.") }
        let peer = try WhiskRequest.Peer(self, helper: ssh.helper, push: false, thunderbolt: false)
        try await peer.verifyHelper()
        try master?.check()
        let json = String(decoding: try JSONEncoder().encode(peer), as: UTF8.self)
        return (json, master?.darwin == true ? whiskRoot(dir) : dir)
    }

    struct ListingRow: Decodable, Sendable {
        let name: String
        let directory: Bool
        let size, seconds, nanos: Int64
        let version: String?
    }

    func list(_ dir: String) async throws -> [FileItem] {
        let (peer, path) = try await browsePeer(dir)
        let rows: [ListingRow] = try await WhiskJob().run { whisk_list($0, peer, path) }
        try master?.check()
        return try Self.items(rows, in: dir)
    }

    static func items(_ rows: [ListingRow], in dir: String) throws -> [FileItem] {
        var seen = Set<String>()
        return try rows.map { row in
            try Task.checkCancellation()
            guard row.name.isItemName, row.size >= 0, (0..<1_000_000_000).contains(row.nanos),
                  !row.directory || row.version == nil, seen.insert(row.name).inserted else {
                throw UserError("Invalid or ambiguous remote listing. Refresh the folder.")
            }
            let modified = TimeInterval(row.seconds) + TimeInterval(row.nanos) / 1_000_000_000
            return FileItem(path: dir.withSlash + row.name, name: row.name, isDirectory: row.directory,
                            isHidden: row.name.hasPrefix("."), size: row.size,
                            modified: Date(timeIntervalSince1970: modified), remoteVersion: row.version)
        }.sorted(by: FileItem.displayOrder)
    }

    func preview(_ item: FileItem, version: String, in dir: String, output: String, allowLarge: Bool) async throws {
        struct Receipt: Decodable, Sendable { let bytes: Int64 }
        guard item.name.isItemName, item.size >= 0, version == item.remoteVersion, !version.utf8.contains(0),
              output.isAbsoluteFolder else { throw UserError("Refresh the folder and select a file.") }
        let (peer, path) = try await browsePeer(dir)
        let receipt: Receipt = try await WhiskJob().run {
            whisk_preview($0, peer, path, item.name, version, UInt64(item.size), allowLarge ? 1 : 0, whiskRoot(output))
        }
        try master?.check()
        guard receipt.bytes == item.size else { throw UserError("Incomplete preview download.") }
    }

    /// Compare both stamps and remove the item in a single SSH command, so
    /// a reconnect or a changed working directory can't redirect a deletion.
    func remove(_ item: String, in dir: String, matching versions: String) async throws {
        guard item.isItemName else { throw UserError("Invalid item to delete.") }
        let script = #"""
        \#(try checkedDirectory(dir))
        read_versions() {
            \#(Self.statVersions)
        }
        current=$(read_versions) || exit 1
        [ "$current" = \#(shellQuote(versions)) ] || {
            echo "The item changed. Refresh the folder and try again." >&2
            exit 1
        }
        rm -rf -- \#(shellQuote("./" + item))
        """#
        _ = try await shell(script, input: ["./.", "./" + item].nulDelimited)
    }
}
