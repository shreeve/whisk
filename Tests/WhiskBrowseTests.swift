import XCTest
@testable import PairSync

@MainActor
final class WhiskBrowseTests: XCTestCase {
    private func connect() async throws -> RemoteHost {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_HOST"] else { throw XCTSkip("Run Scripts/test-remote.sh") }
        let ssh = SSH(config: env["PAIRSYNC_TEST_SSH_CONFIG"], helper: try XCTUnwrap(env["PAIRSYNC_TEST_ENGINE"]))
        var host = try XCTUnwrap(RemoteHost(name, ssh: ssh))
        let home = try await host.connect()
        guard host.isThisMac, home == env["PAIRSYNC_TEST_HOME"], host.master?.address == "127.0.0.1"
        else { throw UserError("Expected a disposable loopback SSH fixture.") }
        return host
    }

    func testRepeatedHelperProbeRechecksReplacedExecutable() async throws {
        let host = try await connect()
        let dir = try temporaryDirectory()
        let helper = dir + "/helper"
        func install(_ version: String) throws {
            let script = "#!/bin/sh\necho probe >> \"$0.calls\"\necho '\(version)'\n"
            try script.write(toFile: helper, atomically: true, encoding: .utf8)
            XCTAssertEqual(chmod(helper, 0o700), 0)
        }
        try install(WhiskJob.engineProtocol)
        let peer = try WhiskRequest.Peer(host, helper: helper, push: false, thunderbolt: false)
        try await peer.verifyHelper()
        try await peer.verifyHelper()
        XCTAssertEqual(try String(contentsOfFile: helper + ".calls", encoding: .utf8), "probe\n")
        try install("wrong")
        do {
            try await peer.verifyHelper()
            XCTFail("A replacement needs its own protocol check.")
        } catch { XCTAssertTrue(error.localizedDescription.contains("does not match")) }
        try install(WhiskJob.engineProtocol)
        try await peer.verifyHelper()
        XCTAssertEqual(try String(contentsOfFile: helper + ".calls", encoding: .utf8), "probe\nprobe\nprobe\n")
    }

    func testSparsePreviewNeedsConsentAndPreservesOnlyData() async throws {
        let host = try await connect()
        let dir = try temporaryDirectory()
        let name = "-[x]'\\\nfile.bin"
        let path = dir + "/" + name
        XCTAssertTrue(FileManager.default.createFile(atPath: path, contents: Data("head".utf8)))
        let handle = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        try handle.seek(toOffset: 25_000_000)
        try handle.write(contentsOf: Data("tail".utf8))
        try handle.close()
        XCTAssertEqual(chmod(path, 0o755), 0)
        let items = try await host.list(dir)
        let item = try XCTUnwrap(items.first)
        let request = FilePreview(item: item, side: .left, endpoint: .init(host: host, dir: dir))
        XCTAssertTrue(request.needsConsent)
        do {
            _ = try await request.load()
            XCTFail("A large preview requires confirmation")
        } catch { XCTAssertTrue(error.localizedDescription.contains("Confirm")) }
        let preview = try await request.load(allowLargeDownload: true)
        let folder = preview.url.deletingLastPathComponent().path
        defer { preview.discardTemporaryCopy() }
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: folder), [name])
        XCTAssertTrue(FileManager.default.contentsEqual(atPath: path, andPath: preview.url.path))
        var local = stat(), source = stat()
        XCTAssertEqual(lstat(preview.url.path, &local), 0)
        XCTAssertEqual(lstat(path, &source), 0)
        XCTAssertEqual(local.st_mode & 0o7777, 0o400)
        XCTAssertEqual(local.st_size, 25_000_004)
        if source.st_blocks * 512 < source.st_size { XCTAssertLessThan(local.st_blocks * 512, local.st_size) }
        preview.discardTemporaryCopy()
        XCTAssertFalse(FileManager.default.fileExists(atPath: folder))
    }

    func testFolderIdentityIsBoundEvenWhenFileHasAnotherLink() async throws {
        let host = try await connect()
        let base = try temporaryDirectory()
        let dir = base + "/folder"
        try createFolder(dir)
        try createFolder(base + "/other")
        try write(dir + "/file", "listed")
        try FileManager.default.linkItem(atPath: dir + "/file", toPath: base + "/other/file")
        let items = try await host.list(dir)
        let request = FilePreview(item: try XCTUnwrap(items.first), side: .right, endpoint: .init(host: host, dir: dir))
        try FileManager.default.moveItem(atPath: dir, toPath: base + "/original")
        try FileManager.default.moveItem(atPath: base + "/other", toPath: dir)
        do {
            _ = try await request.load()
            XCTFail("A directory replacement invalidates the listing")
        } catch { XCTAssertTrue(error is UserError) }
        try FileManager.default.createSymbolicLink(atPath: base + "/alias", withDestinationPath: "folder")
        do {
            _ = try await host.list(base + "/alias")
            XCTFail("Remote browsing must not follow symlinks")
        } catch { XCTAssertTrue(error is UserError) }
    }
}
