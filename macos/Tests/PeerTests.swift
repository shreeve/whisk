import XCTest
@testable import WhiskApp

/// The usual suite runs against our private loopback fixture. Opt in to a
/// second Mac with PAIRSYNC_TEST_PEER=host swift test --filter PeerTests.
/// Never accept a test directory from the environment.
@MainActor
final class PeerTests: XCTestCase {
    private var direct: Bool { ProcessInfo.processInfo.environment["PAIRSYNC_TEST_THUNDERBOLT"] == "1" }
    private func sparseRoundTrip(_ host: RemoteHost, remote: String, storage: String, server: [String]) async throws {
        let root = try temporaryDirectory()
        try createFolder(root + "/out")
        try createFolder(root + "/in")
        _ = try await Command("/usr/bin/ssh", server + ["mkdir -m 700 \(remote)"]).run().output()
        let bytes = try makeSparseFile(root + "/out/test.db", length: 64 * 1024 * 1024, seed: 0x21)
        let peer = SyncEndpoint(host: host, dir: remote)
        let push = try SyncPlan(from: .init(dir: root + "/out"), to: peer, mode: .update, scope: .folder)
        let preview = try await push.preview(thunderbolt: direct)
        XCTAssertEqual(preview.request.remote?.route, direct ? "thunderbolt" : "ssh")
        XCTAssertEqual(preview.summary.bytes, Int64(bytes.count))
        try await apply(preview, recovery: storage)
        let stat = #"if [ "$(uname)" = Darwin ]; then stat -f %b \#(remote)/test.db; else stat -c %b \#(remote)/test.db; fi"#
        let count = try await Command("/usr/bin/ssh", server + [stat]).run().output()
        let blocks = try XCTUnwrap(Int64(count.trimmingCharacters(in: .whitespacesAndNewlines)))
        XCTAssertLessThan(blocks * 512, Int64(bytes.count / 8))
        let pull = try SyncPlan(from: peer, to: .init(dir: root + "/in"), mode: .mirror, scope: .selection(["test.db"]))
        let returned = try await pull.preview(thunderbolt: direct)
        XCTAssertEqual(returned.request.remote?.route, direct ? "thunderbolt" : "ssh")
        try await apply(returned)
        try assertSparseCopy(root + "/in/test.db", bytes: bytes)
    }

    /// A real home folder holds Whisk's recovery folder. Send a new folder to
    /// it, sync again, and bring the folder back.
    func testRealHomeFolder() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"] else { throw XCTSkip("Set PAIRSYNC_TEST_PEER for a second Mac.") }
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: try XCTUnwrap(env["PAIRSYNC_TEST_WHISK"]))))
        _ = try await host.connect()
        let home = try XCTUnwrap(host.master).home
        let folder = "whisk-test-\(UUID())"
        let options = host.ssh.options + [name]
        addTeardownBlock { _ = try await Command("/usr/bin/ssh", options + ["rm -rf ./\(folder)"]).run().output() }
        let root = try temporaryDirectory()
        try createFolder(root + "/out/" + folder)
        try createFolder(root + "/in")
        try write(root + "/out/\(folder)/file", "first")
        let peer = SyncEndpoint(host: host, dir: home)
        let push = try SyncPlan(from: .init(dir: root + "/out"), to: peer, mode: .update, scope: .selection([folder]))
        // With and without the separate reread. Only the reread keeps recovery files.
        for (text, verify) in [("first", false), ("second version", true), ("a third version", false)] {
            try write(root + "/out/\(folder)/file", text)
            let review = try await push.preview(thunderbolt: direct, verify: verify)
            // macOS can refuse an unsigned test the local network, and Whisk then uses SSH.
            if direct, review.summary.ssh == true { print("NOTE The direct connection was refused. This ran over SSH.") }
            _ = try await review.approve()
            let recovery = verify ? try await review.job.prepareUploadStorage() : root
            let receipt = try await review.job.execute(review.request, recovery: recovery)
            XCTAssertTrue(receipt.complete)
            let again = try await push.preview(thunderbolt: direct, verify: false)
            XCTAssertEqual(again.summary.changes, 0)
        }
        let pull = try SyncPlan(from: peer, to: .init(dir: root + "/in"), mode: .update, scope: .selection([folder]))
        try await apply(pull.preview(thunderbolt: direct))
        XCTAssertEqual(try String(contentsOfFile: root + "/in/\(folder)/file", encoding: .utf8), "a third version")
        // The one-step copy, to a folder that already has one of the names.
        try createFolder(root + "/copies")
        let copy = try SyncPlan(from: peer, to: .init(dir: root + "/copies"), mode: .update, scope: .selection([folder]))
        let request = try WhiskRequest(copy, intent: .copy, verify: false, left: UUID(), right: UUID(),
                                       helper: host.ssh.helper, thunderbolt: direct)
        let receipt = try await WhiskJob().copy(request)
        XCTAssertEqual([receipt.published, receipt.skippedCount], [2, 0])
        XCTAssertTrue(direct || receipt.ssh == true)
        XCTAssertEqual(try String(contentsOfFile: root + "/copies/\(folder)/file", encoding: .utf8), "a third version")
        let again = try await WhiskJob().copy(request)
        XCTAssertEqual([again.published, again.skippedCount], [0, 1])
    }

    func testRoundTrip() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_HOST"] ?? env["PAIRSYNC_TEST_PEER"] else {
            throw XCTSkip("Run Scripts/test-remote.sh or set PAIRSYNC_TEST_PEER for a second Mac.")
        }
        let ssh = SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"], helper: try XCTUnwrap(env["PAIRSYNC_TEST_ENGINE"] ?? env["PAIRSYNC_TEST_WHISK"]))
        var host = try XCTUnwrap(RemoteHost(name, ssh: ssh))
        _ = try await host.connect()
        let remoteRoot = "/private/tmp/pairsync-peer-\(UUID())"
        let options = host.ssh.options + [name]
        if direct {
            let route = try XCTUnwrap(host.ssh.thunderbolt, "Expected automatic Thunderbolt selection")
            let actual = try await Command("/usr/bin/ssh", options + [#"printf '%s' "$SSH_CONNECTION""#]).run().output()
            let addresses = actual.split(separator: " ").map(String.init)
            XCTAssertEqual(addresses.first, route.local)
            XCTAssertEqual(addresses.dropFirst(2).first, route.peer)
            XCTAssertEqual(host.name, name)
        }
        _ = try await Command("/usr/bin/ssh", options + ["mkdir -m 700 \(remoteRoot)"]).run().output()
        addTeardownBlock {
            _ = try await Command("/usr/bin/ssh", options + ["rm -r \(remoteRoot)"]).run().output()
        }

        let storage = remoteRoot + "/recovery"
        _ = try await host.shell("mkdir -m 700 " + storage)
        try await sparseRoundTrip(host, remote: remoteRoot + "/sparse", storage: storage, server: options)
        for (index, mode) in SyncMode.allCases.enumerated() {
            let dir = remoteRoot + "/run-\(index)"
            _ = try await Command("/usr/bin/ssh", options + [
                "mkdir -p \(dir)/folder \(dir)/conflict && chmod 700 \(dir) && touch \(dir)/keep \(dir)/folder/.stale \(dir)/conflict/old"
            ]).run().output()
            let root = try temporaryDirectory()
            try createFolder(root + "/src/folder")
            try createFolder(root + "/back")
            let payload = String(repeating: "café\n", count: 2048)
            let names = ["folder", "conflict", "#file", "a[1]", ";semi", " leading", "it's", "line\nbreak", "café"]
            try write(root + "/src/excluded")
            try write(root + "/src/folder/.hidden", payload)
            for name in names.dropFirst() { try write(root + "/src/" + name, name) }

            let source = SyncEndpoint(dir: root + "/src")
            let peer = SyncEndpoint(host: host, dir: dir)
            // As in a pane, use the filesystem's exact spelling. Creating a
            // URL can decompose accents while a literal manifest preserves them.
            let selected = try await listLocal(source.dir).map(\.name).filter { names.contains($0) }
            let push = try SyncPlan(from: source, to: peer, mode: mode, scope: .selection(selected))
            let preview = try await push.preview(thunderbolt: direct)
            XCTAssertEqual(preview.summary.conflicts, 1)
            XCTAssertEqual(preview.deletions, mode == .mirror ? 1 : 0)
            let before = try await host.list(dir)
            XCTAssertEqual(Set(before.map(\.name)), ["keep", "conflict", "folder"])
            await assertStale(preview, recovery: storage)
            _ = try await host.shell("mv \(dir)/conflict \(remoteRoot)/old-\(index) && echo original > \(dir)/conflict")
            let prior = try await push.preview(thunderbolt: direct)
            XCTAssertEqual(prior.summary.counts["Replace"], 1)
            _ = try await host.shell("echo updated > \(dir)/conflict")
            await assertStale(prior, recovery: storage)
            let preserved = try await host.shell("cat \(dir)/conflict")
            XCTAssertEqual(preserved, "updated\n")
            try await apply(push.preview(thunderbolt: direct), recovery: storage)
            let after = try await host.list(dir)
            XCTAssertEqual(Set(after.map(\.name)), Set(names + ["keep"]))
            let nested = try await host.list(dir + "/folder")
            XCTAssertEqual(Set(nested.map(\.name)), mode == .mirror ? [".hidden"] : [".hidden", ".stale"])

            let destination = SyncEndpoint(dir: root + "/back")
            try write(destination.dir + "/unrelated")
            try write(destination.dir + "/#file", "previous local document")
            let returned = after.map(\.name).filter { names.contains($0) }
            let pull = try SyncPlan(from: peer, to: destination, mode: .update, scope: .selection(returned), checksum: true)
            try await apply(pull.preview(thunderbolt: direct))
            let received = try FileManager.default.contentsOfDirectory(atPath: destination.dir)
            XCTAssertEqual(Set(received), Set(names + ["unrelated"]))
            for name in names.dropFirst() {
                XCTAssertEqual(try String(contentsOfFile: destination.dir + "/" + name, encoding: .utf8), name)
            }
            XCTAssertEqual(try String(contentsOfFile: destination.dir + "/folder/.hidden", encoding: .utf8), payload)
            _ = try await host.shell("chmod 750 \(dir) && touch \(dir)/later")
            let additions = try await host.list(dir)
            XCTAssertEqual(Set(additions.map(\.name)), Set(names + ["keep", "later"]))
            let stale = try SyncPlan(from: source, to: peer, mode: .mirror, scope: .folder)
            let approved = try await stale.preview(thunderbolt: direct)
            _ = try await approved.approve()
            _ = try await Command("/usr/bin/ssh", options + [
                "mv \(dir) \(dir)-previous && mkdir \(dir) && touch \(dir)/protected"
            ]).run().output()
            await assertStale(approved, approved: true, recovery: storage)
            let replacement = try await host.list(dir)
            XCTAssertEqual(replacement.map(\.name), ["protected"])
        }
    }
}
