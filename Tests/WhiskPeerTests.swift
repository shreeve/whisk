import XCTest
@testable import PairSync

@MainActor
final class WhiskPeerTests: XCTestCase {
    func testSenderErrorSurvivesTruncatedPull() async throws {
        let dir = try temporaryDirectory()
        let tool = dir + "/sender"
        try write(tool, """
        #!/bin/sh
        if [ "$1" = --whisk-stage-protocol ]; then echo pairsync/0.3.0/stage-v4; exit 0; fi
        echo 'whisk: skipping unsafe symlink' >&2
        echo 'whisk: "root/project/fifo": unsupported special file (socket, FIFO or device)' >&2
        echo 'whisk: peer: failed to fill whole buffer' >&2
        echo '{"event":"error","message":"peer: failed to fill whole buffer"}'
        exit 1
        """)
        XCTAssertEqual(chmod(tool, 0o700), 0)
        let engine = WhiskTransfer(executable: tool, control: "", peer: "peer")
        do {
            _ = try await engine.copySelection(["project"], source: .init(dir: dir), target: .init(dir: dir)) { _ in }
            XCTFail("Incomplete stream was accepted")
        } catch {
            XCTAssertTrue(error.localizedDescription.contains("project/fifo"), error.localizedDescription)
            XCTAssertTrue(error.localizedDescription.contains("unsupported special file"), error.localizedDescription)
        }
    }

    func testWhiskRequiresVerifiedBridge() async throws {
        let host = try XCTUnwrap(RemoteHost("studio"))
        let reason = expectation(description: "Missing Thunderbolt route explained")
        let result = await WhiskTransfer.available("/usr/bin/false", host: host) { message in
            if message.contains("verified Thunderbolt") { reason.fulfill() }
        }
        XCTAssertNil(result)
        await fulfillment(of: [reason], timeout: 1)
    }

    // An OVA can have a compressible header and padding around a dense payload.
    func testArchiveOverThunderbolt() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Requires a verified Thunderbolt peer and Whisk.")
        }
        var host = try XCTUnwrap(RemoteHost(name))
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

        enum Route { case rsync, whisk, copy }
        let routes: [Route] = benchmark ? [.rsync, .whisk, .copy] : [.whisk, .copy]
        for run in 0..<(benchmark ? 3 : 1) {
            for route in routes.dropFirst(run) + routes.prefix(run) {
                let whisk = route == .whisk
                let remote = "/private/tmp/pairsync-archive-" + UUID().uuidString
                _ = try await peer.shell("mkdir -m 700 " + remote)
                addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
                let endpoint = SyncEndpoint(host: peer, dir: remote)
                let back = local + "/back-\(run)-\(whisk)"
                try createFolder(back)
                for push in [true, false] {
                    let plan = try SyncPlan(from: push ? .init(dir: source) : endpoint,
                                            to: push ? endpoint : .init(dir: back),
                                            mode: .update, scope: .selection([item]))
                    let store = RecoveryStore(root: URL(fileURLWithPath: local + "/history-\(UUID())"))
                    let label = "ARCHIVE \(run) \(route) \(push ? "push" : "pull") bytes=\(bytes)"
                    if route == .copy {
                        let timer = QuickCopyTests.Timer()
                        let receipt = try await QuickCopy.run(plan, store: store, whisk: binary, copyOnly: true,
                                                              willPublish: {}, report: { await timer.update($0) })
                        let total = (ContinuousClock.now - timer.start) / .seconds(1)
                        let duration = await timer.copy
                        let copy = try XCTUnwrap(duration)
                        XCTAssertEqual(receipt?.usedRsync, false)
                        XCTAssertEqual(receipt?.bytes, bytes)
                        XCTAssertTrue(store.hasLatest)
                        print("\(label) copy=\(copy) verify=\(total-copy) total=\(total)")
                        continue
                    }
                    let start = ContinuousClock.now
                    let preview = try await store.preview(plan)
                    XCTAssertEqual(preview.transferBytes, bytes)
                    let prepared = try await store.prepare(preview)
                    let copy = ContinuousClock.now
                    let result = try await prepared.runTransfer(accelerated: whisk, whisk: binary,
                        willApply: { _, staged in XCTAssertEqual(staged, whisk ? bytes : 0) },
                        engineChanged: { engine in XCTAssertEqual(engine, whisk ? .whisk : .rsync) },
                        notice: { print($0) })
                    _ = try result.output()
                    let verify = ContinuousClock.now
                    try await prepared.finish()
                    let end = ContinuousClock.now
                    XCTAssertTrue(store.hasLatest)
                    print("\(label) copy=\((verify-copy) / .seconds(1)) verify=\((end-verify) / .seconds(1)) total=\((end-start) / .seconds(1))")
                }
                XCTAssertTrue(FileManager.default.contentsEqual(atPath: path, andPath: back + "/" + item))
                try FileManager.default.removeItem(atPath: back)
                _ = try await peer.shell("rm " + shellQuote(remote + "/" + item))
            }
        }
    }

    func testWhiskAndSFTP() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Provide PAIRSYNC_TEST_PEER and PAIRSYNC_TEST_WHISK for a disposable two-Mac test.")
        }
        var host = try XCTUnwrap(RemoteHost(name))
        _ = try await host.connect()
        let available = await WhiskTransfer.available(binary, host:host)
        _ = try XCTUnwrap(available, "Need a verified Thunderbolt login and matching Whisk")
        let local = try temporaryDirectory()
        let remote = "/private/tmp/pairsync-whisk-" + UUID().uuidString
        _ = try await host.shell("mkdir -m 700 " + remote)
        let peer = host
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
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
            for useWhisk in (run == 1 ? [false,true] : [true,false]) {
                let key = "\(run)-\(useWhisk)"
                let folder = remote + "/" + key
                _ = try await host.shell("mkdir -m 700 " + folder)
                let back = local + "/" + key
                try createFolder(back)
                let endpoint = SyncEndpoint(host:host,dir:folder)
                for push in [true,false] {
                    let plan = try SyncPlan(from:push ? .init(dir:src) : endpoint,
                                            to:push ? endpoint : .init(dir:back),mode:.update,scope:.folder)
                    let store = RecoveryStore(root: URL(fileURLWithPath:local + "/store-\(key)-\(push)"))
                    let preview = try await store.preview(plan)
                    let prepared = try await store.prepare(preview)
                    let start = ContinuousClock.now
                    let result = try await prepared.runTransfer(accelerated:true,whisk:useWhisk ? binary : nil,
                        willApply: { _, bytes in
                            guard bytes == size else { throw UserError("Expected accelerated staging, received \(bytes)") }
                        }, notice: { message in
                            if message.hasPrefix("Staging ") {
                                XCTAssertEqual(message.contains("with Whisk"), useWhisk, message)
                            }
                            print(message)
                        })
                    _ = try result.output()
                    let seconds = (ContinuousClock.now - start) / .seconds(1)
                    try await prepared.finish()
                    XCTAssertTrue(store.hasLatest)
                    print("BENCH \(key) \(push ? "push" : "pull") \(seconds) seconds before final checksum")
                }
                for item in ["payload","small"] {
                    XCTAssertTrue(FileManager.default.contentsEqual(atPath:src + "/" + item, andPath:back + "/" + item))
                }
                if useWhisk && run == 0 {
                    let store = RecoveryStore(root: URL(fileURLWithPath:local + "/store-\(key)-false"))
                    let (point, undo) = try await store.undoPreview(using:[host])
                    _ = try await transfer(undo,store:store,undoing:point)
                    XCTAssertTrue(try FileManager.default.contentsOfDirectory(atPath:back).isEmpty)
                }
            }
        }
    }
}
