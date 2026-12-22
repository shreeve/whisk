import XCTest
@testable import PairSync

// One tree, the same assertions on each receiver, and a fresh local target
// for the return leg. Each test owns its entire scratch and recovery area.
extension WhiskDirectoryTests {
    func testLocalDirectoryRoundTrip() async throws {
        try await checkDirectoryRoundTrip(at: SyncEndpoint(dir: temporaryDirectory()))
    }
}

extension VolumeTests {
    func testSeparateVolumeDirectoryRoundTrip() async throws {
        guard let mount = ProcessInfo.processInfo.environment["PAIRSYNC_TEST_VOLUME"] else {
            throw XCTSkip("Run Scripts/test-volume.sh with a disposable APFS image.")
        }
        guard mount.hasPrefix("/private/"), mount.hasSuffix("/test-volume") else {
            throw UserError("Expected the disposable test mount.")
        }
        try await checkVolumeRoundTrip(mount)
    }

    func testPhysicalExternalDirectoryRoundTrip() async throws {
        guard let mount = ProcessInfo.processInfo.environment["PAIRSYNC_TEST_EXTERNAL_VOLUME"] else {
            throw XCTSkip("Requires a dedicated, expendable external APFS volume.")
        }
        let url = URL(fileURLWithPath: mount)
        guard mount == "/Volumes/" + url.lastPathComponent, url.lastPathComponent.lowercased() != "backup",
              url.resolvingSymlinksInPath().path == mount else {
            throw UserError("Select a dedicated external test volume by its mount point.")
        }
        let info = try await Command("/usr/sbin/diskutil", ["info", "-plist", mount]).run().output()
        let fields = try PropertyListSerialization.propertyList(from: Data(info.utf8), format: nil) as? [String: Any]
        guard fields?["MountPoint"] as? String == mount, fields?["Internal"] as? Bool == false,
              fields?["FilesystemType"] as? String == "apfs",
              ["USB", "Thunderbolt", "PCI-Express"].contains(fields?["BusProtocol"] as? String ?? "") else {
            throw UserError("Expected a physical external APFS test drive.")
        }
        try await checkVolumeRoundTrip(mount)
    }

    private func checkVolumeRoundTrip(_ mount: String) async throws {
        let root = mount + "/.pairsync-test-" + UUID().uuidString
        guard try Directory(mount).id.device != Directory(NSTemporaryDirectory()).id.device,
              mkdir(root, 0o700) == 0 else { throw UserError("Expected a separate writable volume.") }
        let id = try Directory(root).id
        addTeardownBlock {
            guard try Directory(root).id == id else { throw UserError("Test folder identity changed.") }
            try FileManager.default.removeItem(atPath: root)
        }
        try await checkDirectoryRoundTrip(at: SyncEndpoint(dir: root))
    }
}

extension PeerTests {
    func testSSHDirectoryRoundTrip() async throws {
        try await checkPeerRoundTrip(direct: false)
    }

    func testThunderboltDirectoryRoundTrip() async throws {
        try await checkPeerRoundTrip(direct: true)
    }

    private func checkPeerRoundTrip(direct: Bool) async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = (direct ? nil : env["PAIRSYNC_TEST_HOST"]) ?? env["PAIRSYNC_TEST_PEER"] else {
            throw XCTSkip(direct ? "Requires a Thunderbolt peer." : "Requires a disposable sshd or test peer.")
        }
        let ssh = SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"],
                      helper: try XCTUnwrap(env["PAIRSYNC_TEST_ENGINE"] ?? env["PAIRSYNC_TEST_WHISK"]))
        var connection = try XCTUnwrap(RemoteHost(name, ssh: ssh))
        _ = try await connection.connect(preferThunderbolt: direct)
        let peer = connection
        let master = try XCTUnwrap(peer.master)
        XCTAssertTrue(master.darwin)
        if direct {
            let route = try XCTUnwrap(peer.ssh.thunderbolt)
            XCTAssertEqual(master.address, route.peer)
            XCTAssertFalse(peer.isThisMac)
        } else {
            XCTAssertNil(peer.ssh.thunderbolt)
        }
        let root = "/private/tmp/pairsync-tree-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 \(root)")
        addTeardownBlock { _ = try await peer.shell("find \(root) -depth -delete") }
        try await checkDirectoryRoundTrip(at: SyncEndpoint(host: peer, dir: root), direct: direct)
    }
}

private extension SyncEndpoint {
    func runFixture(_ commands: String) async throws -> String {
        let script = "set -eu; export LC_ALL=C; cd \(shellQuote(dir)); " + commands
        if let host { return try await host.shell(script) }
        return try await Command("/bin/sh", ["-c", script]).run().output()
    }

    func compressDocument() async throws {
        // Inline decmpfs type 3, zlib.compress(b"A" * 32768). A cross-volume
        // transfer can produce an ordinary file, so prepare each source leg.
        _ = try await runFixture("""
            cd Desktop/nested
            rm item-43
            touch item-43
            xattr -wx com.apple.decmpfs 66706d63030000000080000000000000789cedc181000000008020b6fda516a90a0000000000000000000000000000000000000000000000000000000000000018a81681e1 item-43
            chflags 040 item-43
            test "$(stat -f '%f %z' item-43)" = '32 32768'
            """)
    }

    // Use the receiver's own tools independently of Whisk and of the return
    // transfer. Paths in this controlled fixture contain no newlines.
    func inventory() async throws -> [String] {
        let output = try await runFixture("""
            cd Desktop
            find . -exec stat -f '%Sp %N' {} +
            find . -type f -exec shasum -a 256 {} +
            test linked -ef nested/item-99
            test "$(stat -f %l linked)" = 2
            readlink nested/dangling
            stat -f '%m %z %b' nested/islands
            xattr -p org.pairsync.test 'nested/space name'
            ls -lde . | grep 'everyone deny delete'
            """)
        return output.split(separator: "\n").map(String.init).sorted()
    }
}

@MainActor
private extension XCTestCase {
    func bridgeBytes(_ route: ThunderboltRoute, outbound: Bool) async throws -> Int64 {
        let line = try await Command("/bin/sh", ["-c", ThunderboltRoute.discovery]).run().output()
        let bridge = try XCTUnwrap(ThunderboltRoute.Bridge(line))
        XCTAssertEqual(bridge.address, route.local)
        let counters = try await Command("/usr/sbin/netstat", ["-ibnI", bridge.device]).run().output()
        let rows = counters.split(separator: "\n").map { $0.split(whereSeparator: \.isWhitespace) }
        let header = try XCTUnwrap(rows.first)
        let index = try XCTUnwrap(header.firstIndex(of: outbound ? "Obytes" : "Ibytes"))
        let link = try XCTUnwrap(rows.first { $0.count > index && $0[0] == bridge.device && $0[2].hasPrefix("<Link#") })
        return try XCTUnwrap(Int64(link[index]))
    }

    func checkDirectoryRoundTrip(at root: SyncEndpoint, direct: Bool = false) async throws {
        let base = try temporaryDirectory()
        let original = SyncEndpoint(dir: base + "/original")
        let receiver = SyncEndpoint(host: root.host, dir: root.dir + "/data")
        let returned = SyncEndpoint(dir: base + "/returned")
        let storage = root.enginePath + "/history"
        try createFolder(original.dir + "/Desktop/nested/empty")
        try createFolder(returned.dir)
        _ = try await root.runFixture("mkdir -m 700 data history")
        let nested = original.dir + "/Desktop/nested"
        try write(original.dir + "/outside", "unselected")
        try write(nested + "/.hidden", "initial")
        try write(nested + "/space name", "metadata")
        try write(nested + "/zero")
        try FileManager.default.createSymbolicLink(atPath: nested + "/dangling", withDestinationPath: "../missing//target")
        for index in 0..<130 { try write(nested + "/item-\(index)", "payload-\(index)") }
        let denseBytes = 1_048_577
        let random = try FileHandle(forReadingFrom: URL(fileURLWithPath: "/dev/urandom"))
        let dense = try XCTUnwrap(random.read(upToCount: denseBytes))
        try random.close()
        XCTAssertEqual(dense.count, denseBytes)
        try dense.write(to: URL(fileURLWithPath: nested + "/large"))
        try makeShortSparseFixture(nested + "/islands")
        _ = try await original.runFixture("""
            ln Desktop/nested/item-99 Desktop/linked
            chmod 2775 Desktop/nested Desktop/nested/empty
            chmod 640 'Desktop/nested/space name'
            xattr -w org.pairsync.test preserved 'Desktop/nested/space name'
            touch -t 202001020304.05 Desktop/nested/islands Desktop/nested/.hidden
            chmod +a 'everyone deny delete' Desktop
            """)
        for endpoint in [original, receiver, returned] {
            addTeardownBlock {
                _ = try await endpoint.runFixture("if test -d Desktop && ! test -L Desktop; then chmod -N Desktop; fi")
            }
        }
        try await original.compressDocument()
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: nested + "/item-43")), Data(repeating: 65, count: 32768))
        let baseline = try await original.inventory()
        XCTAssertTrue(baseline.contains("drwxrwsr-x ./nested"))
        XCTAssertTrue(baseline.contains("drwxrwsr-x ./nested/empty"))
        let files = 130 + 6 // Numbered payloads, linked, hidden, space name, zero, large, and islands.
        let entries = files + 3 + 1 // Three directories and one literal symlink.
        XCTAssertEqual(baseline.filter { $0.range(of: "^[0-9a-f]{64}  ", options: .regularExpression) != nil }.count, files)
        XCTAssertTrue(baseline.contains("../missing//target"))
        XCTAssertTrue(baseline.contains("preserved"))
        for (source, target, outbound) in [(original, receiver, true), (receiver, returned, false)] {
            if !outbound { try await source.compressDocument() }
            let history = outbound ? storage : try privateStore()
            let route = root.host == nil ? nil : direct ? "thunderbolt" : "ssh"
            let direction = outbound ? SyncDirection.leftToRight : .rightToLeft
            let scope = SyncScope.selection(["Desktop"])
            let plan = try SyncPlan(from: source, to: target, mode: .update, scope: scope,
                                    direction: direction, checksum: true)
            // macOS document tracking stays local. Hidden and nodump travel
            // with the file. Use octal because chflags has no "tracked" name.
            let document = "Desktop/nested/item-42"
            let portable = UInt32(UF_HIDDEN | UF_NODUMP)
            let tracked = portable | UInt32(UF_TRACKED)
            // The unselected source name must never appear on the target or
            // cause the next comparison to report a hard-link conflict.
            _ = try await source.runFixture("ln Desktop/nested/.hidden unselected-link")
            _ = try await source.runFixture("chflags \(String(tracked, radix: 8)) \(document)")
            _ = try await target.runFixture("printf untouched > unrelated")
            let copy = try await plan.preview(intent: .copy, thunderbolt: direct)
            XCTAssertEqual(copy.request.remote?.route, route)
            XCTAssertEqual(copy.request.remote?.direction, root.host == nil ? nil : outbound ? "push" : "pull")
            XCTAssertEqual(copy.summary.counts, ["Add": entries])
            let stream = try await plan.preview(intent: .copy, thunderbolt: direct, streamCopy: true)
            XCTAssertTrue(stream.summary.streaming)
            XCTAssertEqual(stream.rows.map(\.path), ["Desktop"])
            XCTAssertEqual(stream.request.remote?.route, route)
            let bridge = direct ? try XCTUnwrap(root.host?.ssh.thunderbolt) : nil
            let before = if let bridge { try await bridgeBytes(bridge, outbound: outbound) } else { Int64(0) }
            let receipt = try await apply(stream, recovery: history)
            if let bridge {
                let after = try await bridgeBytes(bridge, outbound: outbound)
                XCTAssertGreaterThanOrEqual(after - before, Int64(denseBytes), direction.label)
            }
            XCTAssertEqual(receipt.published, entries)
            XCTAssertEqual(receipt.skippedCount, 0)
            let originalFlags = try await source.runFixture("stat -f %f \(document)")
            let copiedFlags = try await target.runFixture("stat -f %f \(document)")
            XCTAssertEqual(originalFlags, "\(tracked)\n")
            XCTAssertEqual(copiedFlags, "\(portable)\n")
            let received = try await target.inventory()
            XCTAssertEqual(received, baseline)
            let clean = try await plan.preview(thunderbolt: direct)
            XCTAssertEqual(clean.summary.changes, 0)
            XCTAssertEqual(clean.summary.conflicts, 0)

            // Same length and timestamp, with a destination-only child.
            _ = try await target.runFixture("""
                cd Desktop/nested
                cp -p .hidden saved
                printf changed > .hidden
                touch -r saved .hidden
                mv saved extra
                """)
            let update = try await plan.preview(thunderbolt: direct)
            XCTAssertEqual(update.rows.filter { $0.action == "Replace" }.map(\.path), ["Desktop/nested/.hidden"])
            XCTAssertEqual(update.deletions, 0)
            try await apply(update, recovery: history)
            _ = try await target.runFixture("test \"$(cat Desktop/nested/.hidden)\" = initial && test -f Desktop/nested/extra")
            let mirror = try SyncPlan(from: source, to: target, mode: .mirror, scope: scope,
                                      direction: direction, checksum: true)
            let deletion = try await mirror.preview(thunderbolt: direct)
            XCTAssertEqual(deletion.rows.filter { $0.action == "Delete" }.map(\.path), ["Desktop/nested/extra"])
            XCTAssertEqual(deletion.deletions, 1)
            try await apply(deletion, recovery: history)
            let final = try await target.inventory()
            XCTAssertEqual(final, baseline)
            let unchanged = try await source.inventory()
            XCTAssertEqual(unchanged, baseline)
            _ = try await target.runFixture("test ! -e outside && test ! -e unselected-link && test \"$(cat unrelated)\" = untouched")
        }
    }
}
