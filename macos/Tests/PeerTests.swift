import XCTest
@testable import WhiskApp

/// Two real Macs: WHISK_TEST_PEER=host Scripts/test-peer.sh. Everything
/// happens in a new folder in the other Mac's home folder.
@MainActor
final class PeerTests: XCTestCase {
    func testRoundTripOverSSH() async throws { try await roundTrip(thunderbolt: false) }

    func testRoundTripOverThunderbolt() async throws { try await roundTrip(thunderbolt: true) }

    private func roundTrip(thunderbolt: Bool) async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["WHISK_TEST_PEER"] else { throw XCTSkip("Set WHISK_TEST_PEER to another Mac.") }
        var connection = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: try XCTUnwrap(env["WHISK_TEST_ENGINE"]))))
        _ = try await connection.connect()
        let host = connection
        if thunderbolt, host.ssh.thunderbolt == nil { throw XCTSkip("No cable to \(name).") }
        XCTAssertFalse(host.isThisMac)
        let folder = "whisk-test-\(UUID())", home = try XCTUnwrap(host.master).home
        addTeardownBlock { _ = try await host.shell("rm -rf ~/\(folder)") }
        let root = try temporaryDirectory(), out = root + "/out/" + folder
        try createFolder(out + "/nested/empty")
        try createFolder(root + "/in")
        for n in 0..<500 { try write(out + "/nested/\(n)", "file \(n)") }
        try Data((0..<8_000_000).map { UInt8(truncatingIfNeeded: $0 / 7) }).write(to: URL(fileURLWithPath: out + "/large"))
        try write(out + "/line\nbreak", "first")
        try FileManager.default.createSymbolicLink(atPath: out + "/link", withDestinationPath: "../missing")
        try FileManager.default.linkItem(atPath: out + "/large", toPath: out + "/large too")

        let there = SyncEndpoint(host: host, dir: home), scope = SyncScope.selection([folder])
        let push = try SyncPlan(from: .init(dir: root + "/out"), to: there, mode: .mirror, scope: scope)
        func note(_ ssh: Bool) {
            // macOS can refuse an unsigned test the local network. Whisk then uses SSH.
            if thunderbolt, ssh { print("NOTE The direct connection was refused. This ran over SSH.") }
            if !thunderbolt { XCTAssertTrue(ssh) }
        }
        let copied = try await push.copied(thunderbolt: thunderbolt)
        note(copied.ssh)
        XCTAssertEqual([copied.items, copied.skippedCount], [507, 0])
        for verify in [false, true] {
            try write(out + "/line\nbreak", "changed, verify \(verify)")
            _ = try await host.shell("touch ~/\(folder)/extra")
            let review = try await push.compared(verify: verify, thunderbolt: thunderbolt)
            XCTAssertEqual(review.paths("Replace"), [folder + "/line\nbreak"])
            XCTAssertEqual(review.paths("Delete"), [folder + "/extra"])
            note(try await review.apply().ssh)
            let again = try await push.compared(thunderbolt: thunderbolt)
            XCTAssertEqual(again.summary.changes, 0)
        }
        let pull = try SyncPlan(from: there, to: .init(dir: root + "/in"), mode: .update, scope: scope)
        let received = try await pull.copied(verify: true, thunderbolt: thunderbolt)
        note(received.ssh)
        XCTAssertEqual([received.items, received.skippedCount], [507, 0])
        _ = try await Command("/usr/bin/diff", ["-r", root + "/out/\(folder)/nested", root + "/in/\(folder)/nested"]).run().output()
        for name in ["large", "large too", "line\nbreak"] {
            XCTAssertTrue(FileManager.default.contentsEqual(atPath: out + "/" + name, andPath: root + "/in/\(folder)/" + name), name)
        }
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: root + "/in/\(folder)/link"), "../missing")
        let second = try await pull.copied(thunderbolt: thunderbolt)
        XCTAssertEqual([second.items, second.skippedCount], [0, 1])
    }
}
