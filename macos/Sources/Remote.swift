import Foundation
import os

/// How to run ssh for one computer.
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
            options += ["-o", "ControlMaster=auto", "-o", "ControlPath=\(dir)/\(thunderbolt?.socket ?? "%C")", "-o", "ControlPersist=3600"]
        }
        return options
    }

    /// A private directory for control sockets. Socket paths are capped at 104 bytes and ssh
    /// appends 17 while creating one, so this must be short ($TMPDIR is too long). If the
    /// directory isn't ours alone, skip multiplexing rather than trust it.
    static var controlDirectory: String? {
        let dir = "/tmp/whisk-\(getuid())"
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

    /// The shared login expired or dropped, such as after sleep.
    var connectionLost: Bool {
        guard let master else { return false }
        return (try? master.check()) == nil
    }

    /// Accepts a host name, user@host, or SSH alias. Ports belong in the SSH config.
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

    mutating func connect(thunderbolt: Bool = true) async throws -> String {
        do {
            return try await connectOnce(thunderbolt: thunderbolt)
        } catch let first as SSHConnectionIssue {
            guard let retry = first.localRetryName, var local = RemoteHost(retry, ssh: ssh) else { throw first }
            try Task.checkCancellation()
            do {
                let home = try await local.connectOnce(thunderbolt: thunderbolt)
                self = local
                return home
            } catch let second as SSHConnectionIssue {
                throw SSHConnectionIssue(reason: second.reason, host: second.host,
                                         detail: first.detail + "\n" + second.detail)
            }
        }
    }

    private mutating func connectOnce(thunderbolt: Bool) async throws -> String {
        ssh.thunderbolt = nil
        try await SSHMaster.settle()
        let script = #"printf 'Whisk\0%s\0%s' "$PWD" "$(\#(Self.sessionProbe))""#
        let fields = try await shell(script, connecting: true).components(separatedBy: "\0")
        guard fields.count == 3, fields[0].hasSuffix("Whisk"), fields[1].isAbsoluteFolder,
              !fields[2].isEmpty
        else { throw UserError("Unexpected login response from \(name).") }
        bootSession = fields[2]
        isThisMac = isThisMac || fields[2] == Self.localBootSession
        if thunderbolt, let direct = try await preferredSSH(session: fields[2], home: fields[1]) {
            ssh = direct
        }
        master = try await SSHMaster.pin(self, home: fields[1])
        try Task.checkCancellation()
        return fields[1]
    }

    /// The first lines of a script: enter the folder, and stop unless this is still the
    /// same computer. The action follows in the same shell.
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

    func remove(_ item: String, in dir: String, matching versions: String) async throws {
        guard item.isItemName else { throw UserError("Invalid item to delete.") }
        try await change(item, in: dir, matching: versions, "rm -rf -- \(shellQuote("./" + item))")
    }

    /// Never replaces another item, or moves this one into a folder of that name.
    func rename(_ item: String, to name: String, in dir: String, matching versions: String) async throws {
        guard item.isItemName, name.isItemName else { throw UserError("Invalid item to rename.") }
        let script = #"""
        from=\#(shellQuote("./" + item))
        to=\#(shellQuote("./" + name))
        inode() { ls -di -- "$1" | sed 's/^ *\([0-9]*\).*/\1/;q'; }
        if [ -e "$to" ] || [ -L "$to" ]; then
            # The same item under both spellings only needs its new one.
            \#(Naming.respells(item, name)) && [ "$(inode "$from")" = "$(inode "$to")" ] || {
                echo "This name is already taken." >&2
                exit 1
            }
        fi
        mv -- "$from" "$to"
        """#
        try await change(item, in: dir, matching: versions, script)
    }

    func makeFolder(_ name: String, in dir: String) async throws {
        guard name.isItemName else { throw UserError("Invalid folder name.") }
        let script = #"""
        \#(try checkedDirectory(dir))
        new=\#(shellQuote("./" + name))
        if [ -e "$new" ] || [ -L "$new" ]; then
            echo "This name is already taken." >&2
            exit 1
        fi
        mkdir -- "$new"
        """#
        _ = try await shell(script)
    }

    /// Compare the folder and the item with `versions`, then act, all in one SSH command,
    /// so a reconnect or a changed working directory can't redirect it.
    private func change(_ item: String, in dir: String, matching versions: String, _ action: String) async throws {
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
        \#(action)
        """#
        _ = try await shell(script, input: ["./.", "./" + item].nulDelimited)
    }
}

// MARK: - Pinned SSH connection

/// Resolve OpenSSH's %C once at login. Even a stale connection must never
/// open a new login or use a different route during a review or a transfer.
struct SSHMaster: Equatable, Sendable {
    let control: String
    let identity: FileID
    let address: String
    let home: String
    let darwin: Bool

    private static let lost = UserError("The SSH connection closed. Try again to reconnect.")

    private static func run(_ script: String, control: String, host: String) async throws -> String {
        let args = ["-F", "/dev/null", "-S", control, "-oControlMaster=no", "-oBatchMode=yes",
                    "-oProxyCommand=/usr/bin/false", "--", host, "sh -c \(shellQuote(script))"]
        return try await Command("/usr/bin/ssh", args).run().output()
    }

    static func pin(_ host: RemoteHost, home: String) async throws -> Self {
        let config = try await Command("/usr/bin/ssh", host.ssh.options + ["-G", host.name]).run().output()
        guard let dir = SSH.controlDirectory,
              let option = config.split(separator: "\n").first(where: { $0.hasPrefix("controlpath ") }) else { throw lost }
        let socket = String(option.dropFirst("controlpath ".count))
        guard socket.hasPrefix(dir + "/"), String(socket.dropFirst(dir.utf8.count + 1)).isItemName,
              !socket.contains("%"), let identity = try FileID.read(socket) else { throw lost }
        if let bridge = host.ssh.thunderbolt, socket != dir + "/" + bridge.socket { throw lost }
        let probe = try host.checkedDirectory(home) + "\n" + #"""
        set -- $SSH_CONNECTION
        [ "$#" = 4 ] || exit 1
        printf '%s\0%s\0%s' "$3" "$HOME" "$(uname -s)"
        """#
        let fields = try await run(probe, control: socket, host: host.name).components(separatedBy: "\0")
        guard fields.count == 3, fields[1].isAbsoluteFolder, numeric(fields[0]),
              host.ssh.thunderbolt.map({ $0.peer == fields[0] }) ?? true else { throw lost }
        let master = Self(control: socket, identity: identity, address: fields[0], home: fields[1], darwin: fields[2] == "Darwin")
        try master.check()
        return master
    }

    static func numeric(_ address: String) -> Bool {
        var ipv4 = in_addr(), ipv6 = in6_addr()
        if inet_pton(AF_INET, address, &ipv4) == 1 { return true }
        let parts = address.split(separator: "%", omittingEmptySubsequences: false)
        guard let ip = parts.first, inet_pton(AF_INET6, String(ip), &ipv6) == 1 else { return false }
        if parts.count == 1 { return true }
        return parts.count == 2 && (1..<Int(IF_NAMESIZE)).contains(parts[1].utf8.count) &&
            parts[1].allSatisfy { $0.isASCII && ($0.isLetter || $0.isNumber || "._-".contains($0)) } &&
            withUnsafeBytes(of: ipv6) { $0[0] == 0xfe && $0[1] & 0xc0 == 0x80 }
    }

    /// End the shared login now rather than when it expires. Does not wait.
    func close() {
        let process = Process()
        process.executableURL = URL(fileURLWithPath: "/usr/bin/ssh")
        process.arguments = ["-F", "/dev/null", "-S", control, "-O", "exit", "--", address]
        process.standardInput = FileHandle.nullDevice
        process.standardOutput = FileHandle.nullDevice
        process.standardError = FileHandle.nullDevice
        Self.closing.withLock { $0.append(self) }
        try? process.run()
    }

    private static let closing = OSAllocatedUnfairLock(initialState: [SSHMaster]())

    /// A login that is still closing accepts one more command and then drops it.
    static func settle() async throws {
        let masters = closing.withLock { list in
            defer { list = [] }
            return list
        }
        for master in masters {
            for _ in 0..<100 where (try? master.check()) != nil { try await Task.sleep(for: .milliseconds(20)) }
        }
    }

    func check() throws {
        var info = stat()
        guard let dir = SSH.controlDirectory, control.hasPrefix(dir + "/"),
              lstat(control, &info) == 0, info.st_mode & S_IFMT == S_IFSOCK, info.st_uid == getuid(),
              FileID(device: info.st_dev, inode: info.st_ino) == identity else { throw Self.lost }
    }

}

/// A route belongs to a single connection. Keep the original SSH name for
/// config matching, host key verification, and display.
struct ThunderboltRoute: Equatable, Sendable {
    let local: String
    let peer: String
    let hostKey: String
    let socket = "tb-" + UUID().uuidString

    var options: [String] {
        ["-o", "HostName=\(peer)", "-o", "HostKeyAlias=\(hostKey)",
         "-o", "BindAddress=\(local)", "-o", "StrictHostKeyChecking=yes"]
    }

    struct Bridge: Equatable, Sendable {
        let device: String
        let address: String
        private let ip: UInt32
        private let mask: UInt32

        init?(_ line: String) {
            let fields = line.split(whereSeparator: \.isWhitespace).map(String.init)
            guard fields.count == 3, fields[0].wholeMatch(of: /bridge[0-9]+/) != nil,
                  let ip = Self.ipv4(fields[1]), ip >> 24 != 0, ip >> 24 != 127, ip >> 24 < 224,
                  fields[2].hasPrefix("0x"), let mask = UInt32(fields[2].dropFirst(2), radix: 16),
                  mask != 0, (~mask &+ 1) & ~mask == 0, ip & ~mask != ~mask else { return nil }
            self.device = fields[0]
            self.address = fields[1]
            self.ip = ip
            self.mask = mask
        }

        static func ipv4(_ address: String) -> UInt32? {
            var value = in_addr()
            guard !address.utf8.contains(0), inet_pton(AF_INET, address, &value) == 1 else { return nil }
            return UInt32(bigEndian: value.s_addr)
        }

        func reaches(_ other: Bridge) -> Bool {
            let difference = ip ^ other.ip
            return difference != 0 && difference & (mask | other.mask) == 0
        }
    }

    // Ask each Mac for the actual hardware port. A bridge number or a
    // 169.254 address alone can also belong to unrelated network adapters.
    static let discovery = #"""
    export LC_ALL=C
    device=$(/usr/sbin/networksetup -listallhardwareports 2>/dev/null | /usr/bin/awk '
        $0 == "Hardware Port: Thunderbolt Bridge" { getline; if ($1 == "Device:") print $2; exit }
    ')
    [ -n "$device" ] || exit 1
    /sbin/ifconfig "$device" 2>/dev/null | /usr/bin/awk -v name="$device" '
        $1 == "inet" && $3 == "netmask" && !ip { ip=$2; mask=$4 }
        $1 == "status:" && $2 == "active" { active=1 }
        END { if (active && ip) print name, ip, mask; else exit 1 }
    '
    """#

    /// Respect deliberate SSH routing. Derive the lookup name from OpenSSH's
    /// effective configuration, including aliases that have a HostName entry.
    static func lookupName(config: String) -> String? {
        var values: [String: String] = [:]
        for line in config.split(separator: "\n") {
            let parts = line.split(separator: " ", maxSplits: 1)
            if parts.count == 2 { values[String(parts[0])] = String(parts[1]) }
        }
        guard values["port"] == "22", ["any", "inet"].contains(values["addressfamily"]),
              values["canonicalizehostname"] == "false",
              ["proxyjump", "proxycommand", "bindaddress", "bindinterface", "remotecommand"].allSatisfy({ values[$0] == nil }),
              let key = values["hostkeyalias"] ?? values["hostname"],
              key.wholeMatch(of: /[a-zA-Z0-9._-]+/) != nil else { return nil }
        return key
    }

    func confirms(_ answer: String, session: String, account: String, home: String) -> Bool {
        let fields = answer.components(separatedBy: "\0")
        guard fields.count == 4, fields[0] == session, fields[1] == account,
              fields[2].utf8.elementsEqual(home.utf8) else { return false }
        let endpoints = fields[3].split(separator: " ")
        return endpoints.count == 4 && endpoints[0] == local && endpoints[2] == peer && endpoints[3] == "22"
    }
}

extension RemoteHost {
    /// A login over the cable, or nil if there is none that passes every check within
    /// 4 seconds. The connection that is already open serves until then.
    func preferredSSH(session: String, home: String) async throws -> SSH? {
        guard !isThisMac, UUID(uuidString: session) != nil,
              let host = name.split(separator: "@").last,
              ThunderboltRoute.Bridge.ipv4(String(host)) == nil else { return nil }
        do {
            return try await withThrowingTaskGroup(of: SSH?.self) { group in
                group.addTask { try await self.probeBridge(session: session, home: home) }
                group.addTask {
                    try await Task.sleep(for: .seconds(4))
                    return nil
                }
                defer { group.cancelAll() }
                return try await group.next() ?? nil
            }
        } catch {
            try Task.checkCancellation()
            return nil
        }
    }

    private func probeBridge(session: String, home: String) async throws -> SSH? {
        let discover = ThunderboltRoute.discovery
        let local = try await Command("/bin/sh", ["-c", discover]).run().output()
        guard let bridge = ThunderboltRoute.Bridge(local) else { return nil }
        let config = try await Command("/usr/bin/ssh", ssh.options + ["-G", name]).run().output()
        guard let key = ThunderboltRoute.lookupName(config: config) else { return nil }

        let metadata = try await shell(#"printf '%s\0' "$(/usr/bin/id -un)""# + "\n" + discover)
            .components(separatedBy: "\0")
        guard metadata.count == 2, !metadata[0].isEmpty,
              let remote = ThunderboltRoute.Bridge(metadata[1]), bridge.reaches(remote) else { return nil }
        // Ask about the interface we bind to. An unscoped lookup may select
        // Wi-Fi when several interfaces have the same link-local subnet.
        let route = try await Command("/sbin/route", ["-n", "get", "-ifscope", bridge.device, remote.address]).run().output()
        guard route.split(separator: "\n").contains(where: {
            $0.split(whereSeparator: \.isWhitespace).map(String.init) == ["interface:", bridge.device]
        }) else { return nil }

        // A fresh control socket prevents reuse of a master authenticated to
        // another alias. Verify the return route and actual socket endpoints.
        let candidate = ThunderboltRoute(local: bridge.address, peer: remote.address, hostKey: key)
        var direct = ssh
        direct.thunderbolt = candidate
        let verify = #"""
        device=$(/sbin/route -n get -ifscope \#(remote.device) \#(bridge.address) | /usr/bin/awk '$1 == "interface:" { print $2 }')
        [ "$device" = "\#(remote.device)" ] || exit 1
        printf '%s\0%s\0%s\0%s' "$(/usr/sbin/sysctl -n kern.bootsessionuuid)" "$(/usr/bin/id -un)" "$PWD" "$SSH_CONNECTION"
        """#
        let answer = try await Command("/usr/bin/ssh", direct.options + [name, "sh -c \(shellQuote(verify))"]).run().output()
        return candidate.confirms(answer, session: session, account: metadata[0], home: home) ? direct : nil
    }
}

// MARK: - Command execution and connection errors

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

/// Run a program off the main actor: ssh, the helper check, and network queries.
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
            // A run that returns first releases this object, so no SIGKILL follows.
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
        var path = Array((NSTemporaryDirectory() + "/whisk.XXXXXX").utf8CString)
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

/// Explain transport failures separately from remote command or filesystem errors.
/// Keep SSH's actual diagnostic available without putting a multiline banner in the pane.
struct SSHConnectionIssue: LocalizedError, Equatable, Sendable {
    enum Reason: Sendable {
        case address, name, unknownKey, changedKey, login, refused, unreachable, disconnected, other
    }

    let reason: Reason
    let host: String
    let detail: String

    init(reason: Reason, host: String = "", detail: String = "") {
        self.reason = reason
        self.host = host
        self.detail = detail.trimmingCharacters(in: .whitespacesAndNewlines)
    }

    init?(host: String, diagnostic: String) {
        let text = diagnostic.lowercased()
        let reason: Reason
        // A changed identity also ends with "Host key verification failed".
        if text.contains("remote host identification has changed") || (text.contains("offending ") && text.contains("host key"))
            || text.contains("revoked host key") || text.contains("possible dns spoofing") {
            reason = .changedKey
        } else if text.contains("could not resolve hostname") || text.contains("name or service not known")
                    || text.contains("nodename nor servname provided") {
            reason = .name
        } else if text.contains("host key verification failed") || text.contains("host key is known for") {
            reason = .unknownKey
        } else if text.contains(/permission denied \([a-z]/) || text.contains("too many authentication failures")
                    || text.contains("no supported authentication methods") {
            reason = .login
        } else if text.contains("connection refused") {
            reason = .refused
        } else if text.contains("timed out") || text.contains("no route to host") || text.contains("network is unreachable") {
            reason = .unreachable
        } else if text.contains("connection reset by") || text.contains("connection closed by")
                    || text.contains("broken pipe") {
            reason = .disconnected
        } else {
            return nil
        }
        self.init(reason: reason, host: host, detail: diagnostic)
    }

    /// Retry only a lookup of the host the user entered. An SSH alias can
    /// point to another hostname, and a jump host can fail its own lookup.
    var localRetryName: String? {
        guard reason == .name, let label = host.split(separator: "@").last,
              label.utf8.count <= 63, label.lowercased() != "localhost",
              !label.allSatisfy(\.isNumber),
              label.wholeMatch(of: /[A-Za-z0-9](?:[A-Za-z0-9-]*[A-Za-z0-9])?/) != nil,
              !detail.contains(where: \.isNewline),
              detail.lowercased().hasPrefix("ssh: could not resolve hostname \(label.lowercased()):") else {
            return nil
        }
        return host + ".local"
    }

    var title: String {
        switch reason {
        case .address: "Check the SSH address"
        case .name: "Can’t find \(host)"
        case .unknownKey: "Verify the identity of \(host)"
        case .changedKey: "The identity of \(host) may have changed"
        case .login: "SSH login failed for \(host)"
        case .refused: "\(host) refused the connection"
        case .unreachable: "Can’t reach \(host)"
        case .disconnected: "Lost the connection to \(host)"
        case .other: "Couldn’t connect to \(host)"
        }
    }

    var guidance: String {
        switch reason {
        case .address:
            "Enter a hostname, user@host, or SSH alias. Put custom ports in your SSH configuration."
        case .name:
            "Check the spelling and network. On the other Mac, find the local hostname in System Settings → General → Sharing."
        case .unknownKey:
            "Run ssh \(host) in Terminal. Verify the fingerprint with the host owner before trusting it, then retry."
        case .changedKey:
            "Stop and verify the new fingerprint with the host owner. A different computer may be answering."
        case .login:
            "Check the username and authorized SSH key. Whisk needs a login that works without a password prompt."
        case .refused:
            "On the other Mac, check System Settings → General → Sharing → Remote Login. Check the SSH port too."
        case .unreachable:
            "Make sure the other computer is awake and reachable on your network or VPN."
        case .disconnected:
            "Check the network and retry. If a transfer was running, review the destination before syncing again."
        case .other:
            "Check the SSH details and try the same host in Terminal."
        }
    }

    var errorDescription: String? { "\(title). \(guidance)" }
}

extension ToolResult {
    func sshOutput(for host: String, connecting: Bool = false) throws -> String {
        if status != 0 {
            if let issue = SSHConnectionIssue(host: host, diagnostic: err) { throw issue }
            if connecting {
                throw SSHConnectionIssue(reason: .other, host: host, detail: err.isEmpty ? failure : err)
            }
        }
        return try output()
    }
}
