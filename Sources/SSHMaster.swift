import Foundation

/// Resolve OpenSSH's %C once at login. Even a stale connection must never
/// open a new login or use a different route during approval or publication.
struct SSHMaster: Equatable, Sendable {
    let control: String
    let identity: FileID
    let address: String
    let home: String
    let darwin: Bool

    private static let lost = UserError("The pinned SSH connection is unavailable. Reconnect and preview again.")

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

    func check() throws {
        var info = stat()
        guard let dir = SSH.controlDirectory, control.hasPrefix(dir + "/"),
              lstat(control, &info) == 0, info.st_mode & S_IFMT == S_IFSOCK, info.st_uid == getuid(),
              FileID(device: info.st_dev, inode: info.st_ino) == identity else { throw Self.lost }
    }

}
