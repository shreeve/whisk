import XCTest
@testable import PairSync

@MainActor
final class WhiskPeerTests: XCTestCase {
    func testWhiskRequiresPinnedConnection() throws {
        let host = try XCTUnwrap(RemoteHost("studio"))
        XCTAssertThrowsError(try WhiskRequest.Peer(host, helper: "/usr/bin/true", push: true, thunderbolt: true)) {
            XCTAssertTrue($0.localizedDescription.contains("private SSH connection"))
        }
    }

    // An OVA can have a compressible header and padding around a dense payload.
    func testArchiveOverThunderbolt() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Requires a verified Thunderbolt peer and Whisk.")
        }
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: binary)))
        _ = try await host.connect()
        let peer = host
        XCTAssertNotNil(peer.ssh.thunderbolt)
        let local = try temporaryDirectory()
        let source = local + "/original"
        try createFolder(source)
        let item = "VM archive.ova"
        let path = source + "/" + item
        let benchmark = env["PAIRSYNC_ARCHIVE_BENCH"] == "1"
        let mib = benchmark ? 4096 : 256
        let bytes = Int64(mib) << 20
        let edge = Data(repeating: 65, count: 65536)
        let random = try FileHandle(forReadingFrom: URL(fileURLWithPath: "/dev/urandom"))
        defer { try? random.close() }
        try edge.write(to: URL(fileURLWithPath: path))
        let handle = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        try handle.seekToEnd()
        var remaining = Int(bytes) - 2 * edge.count
        while remaining > 0 {
            let block = try XCTUnwrap(random.read(upToCount: min(remaining, 1 << 20)))
            XCTAssertFalse(block.isEmpty)
            try handle.write(contentsOf: block)
            remaining -= block.count
        }
        try handle.write(contentsOf: edge)
        try handle.close()

        for run in 0..<(benchmark ? 3 : 1) {
            for intent in [SyncIntent.copy, .preview] {
                let remote = "/private/tmp/pairsync-archive-" + UUID().uuidString
                _ = try await peer.shell("mkdir -m 700 \(remote) && mkdir -m 700 \(remote)/data \(remote)/history")
                addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
                let endpoint = SyncEndpoint(host: peer, dir: remote + "/data")
                let back = local + "/back-\(run)-\(intent)"
                try createFolder(back)
                for push in [true, false] {
                    let plan = try SyncPlan(from: push ? .init(dir: source) : endpoint,
                                            to: push ? endpoint : .init(dir: back),
                                            mode: .update, scope: .selection([item]))
                    let start = ContinuousClock.now
                    let review = try await plan.preview(intent: intent, thunderbolt: true)
                    XCTAssertEqual(review.summary.bytes, bytes)
                    let receipt = try await apply(review, recovery: push ? remote + "/history" : nil)
                    XCTAssertEqual(receipt.publishedBytes, bytes)
                    print("ARCHIVE \(run) \(intent) \(push ? "push" : "pull") bytes=\(bytes) total=\((ContinuousClock.now - start) / .seconds(1))")
                }
                XCTAssertTrue(FileManager.default.contentsEqual(atPath: path, andPath: back + "/" + item))
                try FileManager.default.removeItem(atPath: back)
                _ = try await peer.shell("find \(remote)/data -depth -delete")
            }
        }
    }

    func testVerifiedDirectAndSSHRoutes() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Provide PAIRSYNC_TEST_PEER and PAIRSYNC_TEST_WHISK for a disposable two-Mac test.")
        }
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: binary)))
        _ = try await host.connect()
        XCTAssertNotNil(host.ssh.thunderbolt)
        let local = try temporaryDirectory()
        let remote = "/private/tmp/pairsync-whisk-" + UUID().uuidString
        _ = try await host.shell("mkdir -m 700 " + remote)
        let peer = host
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        let storage = remote + "/history"
        _ = try await host.shell("mkdir -m 700 " + storage)
        let src = local + "/source"
        try createFolder(src)
        let random = try FileHandle(forReadingFrom: URL(fileURLWithPath: "/dev/urandom"))
        let block = try XCTUnwrap(random.read(upToCount: 1 << 20))
        try random.close()
        XCTAssertEqual(block.count, 1 << 20)
        let size: Int64 = 256 << 20
        let path = src + "/payload"
        _ = FileManager.default.createFile(atPath:path,contents:nil)
        let file = try FileHandle(forWritingTo:URL(fileURLWithPath:path))
        for _ in 0..<256 { try file.write(contentsOf:block) }
        try file.close()
        try write(src + "/small", "test")
        for run in 0..<3 {
            for direct in (run == 1 ? [false,true] : [true,false]) {
                let key = "\(run)-\(direct)"
                let folder = remote + "/" + key
                _ = try await host.shell("mkdir -m 700 " + folder)
                let back = local + "/" + key
                try createFolder(back)
                let endpoint = SyncEndpoint(host:host,dir:folder)
                for push in [true,false] {
                    let plan = try SyncPlan(from:push ? .init(dir:src) : endpoint,
                                            to:push ? endpoint : .init(dir:back),mode:.update,scope:.folder)
                    let review = try await plan.preview(thunderbolt: direct)
                    XCTAssertEqual(review.request.remote?.route, direct ? "thunderbolt" : "ssh")
                    let start = ContinuousClock.now
                    let receipt = try await apply(review, recovery: push ? storage : nil)
                    XCTAssertEqual(receipt.publishedBytes, size + 4)
                    print("BENCH \(key) \(push ? "push" : "pull") seconds=\((ContinuousClock.now - start) / .seconds(1))")
                }
                for item in ["payload","small"] {
                    XCTAssertTrue(FileManager.default.contentsEqual(atPath:src + "/" + item, andPath:back + "/" + item))
                }
            }
        }
    }
}
