import XCTest
@testable import WhiskApp

@MainActor
final class WhiskDirectoryTests: XCTestCase {
    // Run with the same two-Mac environment as WhiskPeerTests. Each target starts empty.
    func testNewTree() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"] else {
            throw XCTSkip("Set PAIRSYNC_TEST_PEER and PAIRSYNC_TEST_WHISK for a disposable Thunderbolt copy.")
        }
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: binary)))
        _ = try await host.connect()
        let peer = host
        XCTAssertNotNil(peer.ssh.thunderbolt)
        let local = try temporaryDirectory()
        let remote = "/private/tmp/pairsync-directory-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 " + remote)
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        let large = env["PAIRSYNC_TREE_BENCH"] == "1"
        let storage = remote + "/storage"
        _ = try await peer.shell("mkdir -m 700 " + storage)
        let count = large ? 21_083 : 2_048
        let size = large ? 329316 : 4096
        let tree = "new [tree] #1"
        let source = local + "/original"
        try createFolder(source)
        try createFolder(source + "/" + tree)
        try createFolder(source + "/" + tree + "/empty")
        let random = try FileHandle(forReadingFrom: URL(fileURLWithPath: "/dev/urandom"))
        defer { try? random.close() }
        for i in 0..<(large ? count : count - 1) {
            let parent = source + "/" + tree + "/group-\(i / 128)"
            if i % 128 == 0 { try createFolder(parent) }
            let data = try XCTUnwrap(random.read(upToCount: size))
            XCTAssertEqual(data.count, size)
            try data.write(to: URL(fileURLWithPath: parent + "/item-\(i)"))
        }
        try write(source + "/not selected", "stay here")
        if !large {
            // Keep the reviewed file count and logical bytes fixed, with one shared inode.
            try FileManager.default.linkItem(atPath: source + "/" + tree + "/group-0/item-0",
                                             toPath: source + "/" + tree + "/alias")
            try createFolder(source + "/sibling")
            try createFolder(source + "/sibling/empty")
            try FileManager.default.createSymbolicLink(atPath: source + "/sibling/link", withDestinationPath: "empty")
            try FileManager.default.createSymbolicLink(atPath: source + "/sibling/absolute", withDestinationPath: local + "/missing")
            try FileManager.default.createSymbolicLink(atPath: source + "/sibling/relative", withDestinationPath: "../missing")
        }
        for run in 0..<(large ? 3 : 1) {
            for whisk in (run == 1 ? [false,true] : [true,false]) {
                let key = "\(run)-\(whisk ? "direct" : "ssh")"
                let folder = remote + "/" + key
                _ = try await peer.shell("mkdir -m 700 " + folder)
                let back = local + "/" + key
                try createFolder(back)
                let endpoint = SyncEndpoint(host: peer, dir: folder)
                for push in [true, false] {
                    let plan = try SyncPlan(from: push ? .init(dir: source) : endpoint,
                                            to: push ? endpoint : .init(dir: back), mode: .update, scope: .selection(large ? [tree] : [tree, "sibling"]))
                    let start = ContinuousClock.now
                    let review = try await plan.preview(thunderbolt: whisk)
                    XCTAssertEqual(review.request.remote?.route, whisk ? "thunderbolt" : "ssh")
                    XCTAssertEqual(review.summary.bytes, Int64(count * size))
                    let copy = ContinuousClock.now
                    let receipt = try await apply(review, recovery: push ? storage : nil)
                    let end = ContinuousClock.now
                    XCTAssertEqual(receipt.publishedBytes, review.summary.bytes)
                    print("TREE \(key) \(push ? "push" : "pull") bytes=\(receipt.bytes) plan=\((copy-start) / .seconds(1)) total=\((end-start) / .seconds(1))")
                }
                XCTAssertFalse(FileManager.default.fileExists(atPath: back + "/not selected"))
                if !large {
                    let links = back + "/sibling/"
                    XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: links + "absolute"), local + "/missing")
                    XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: links + "relative"), "../missing")
                    XCTAssertEqual(try FileID.read(back + "/" + tree + "/alias"), try FileID.read(back + "/" + tree + "/group-0/item-0"))
                    XCTAssertTrue(FileManager.default.contentsEqual(atPath: source + "/" + tree + "/group-0/item-0",
                                                                    andPath: back + "/" + tree + "/alias"))
                }
                _ = try await peer.shell("find " + folder + " -depth -delete")
                try FileManager.default.removeItem(atPath: back)
            }
        }
    }

    func testChangedHardLinkGroupAndLateDirectoryAreNotPublished() async throws {
        for late in [true, false] {
            let plan = try localPlan()
            let folder = plan.source.dir + "/tree"
            try createFolder(folder)
            try write(folder + "/data", "payload")
            try FileManager.default.linkItem(atPath: folder + "/data", toPath: folder + "/alias")
            let selected = try SyncPlan(from: plan.source, to: plan.destination, mode: .update, scope: .selection(["tree"]))
            let review = try await selected.preview(intent: .copy)
            _ = try await review.approve()
            if late {
                try FileManager.default.createSymbolicLink(atPath: plan.destination.dir + "/tree", withDestinationPath: folder)
            } else {
                try FileManager.default.linkItem(atPath: folder + "/data", toPath: folder + "-external")
            }
            await assertStale(review, approved: true)
            XCTAssertEqual(try String(contentsOfFile: folder + "/data", encoding: .utf8), "payload")
            if late {
                XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: plan.destination.dir + "/tree"), folder)
            } else {
                XCTAssertNil(try FileID.read(plan.destination.dir + "/tree"))
            }
        }
    }
}
