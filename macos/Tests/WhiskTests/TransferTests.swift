import XCTest
@testable import WhiskUpdater

final class TransferTests: XCTestCase {
    func testArgumentsAreLiteral() {
        var request = CopyRequest(source: Location(path: "/tmp/it's mine"),
                                  destination: Location(remote:true, host:"studio", path:"backups/"))
        request.exclusions = [".rip", "x y"]
        XCTAssertEqual(request.target, "studio:backups/it's mine")
        XCTAssertEqual(request.arguments, ["--exclude",".rip","--exclude","x y","--","/tmp/it's mine","studio:backups/"])
        XCTAssertTrue(request.command!.contains("'\\''"))
        request.source.remote = true
        request.source.host = "elsewhere"
        XCTAssertNil(request.arguments)
        request.destination = Location(path:"/tmp/foo")
        XCTAssertEqual(request.arguments?.suffix(2),["elsewhere:/tmp/it's mine","/tmp/foo"])
        request.source.host = "-oProxyCommand"
        XCTAssertNil(request.arguments)
    }

    @MainActor
    func testThunderboltRoundTrip() async throws {
        guard let host = ProcessInfo.processInfo.environment["WHISK_TEST_PEER"] else {
            throw XCTSkip("Set WHISK_TEST_PEER for a two-Mac Thunderbolt test.")
        }
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        let src = root.appendingPathComponent("original")
        let dst = root.appendingPathComponent("restored")
        let payload = Data(repeating: 53, count: 16 << 20)
        try payload.write(to: src)
        let remote = Location(remote: true, host: host, path: "/private/tmp/whisk-ui-" + UUID().uuidString)
        let model = TransferModel()
        let binary = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("target/release/whisk")
        for push in [true, false] {
            model.request = CopyRequest(source: push ? Location(path: src.path) : remote,
                                        destination: push ? remote : Location(path: dst.path))
            XCTAssertTrue(model.status.isEmpty)
            model.start(binary: binary)
            for _ in 0..<600 where model.running { try await Task.sleep(nanoseconds: 50_000_000) }
            if model.running { model.stop() }
            guard model.success else { return XCTFail(model.status + model.log) }
            XCTAssertTrue(model.progress.contains("Thunderbolt"), model.progress)
            if push {
                addTeardownBlock {
                    let cleanup = Process()
                    cleanup.executableURL = URL(fileURLWithPath: "/usr/bin/ssh")
                    cleanup.arguments = ["-oBatchMode=yes", "--", host, "unlink " + remote.path]
                    try cleanup.run()
                    cleanup.waitUntilExit()
                    XCTAssertEqual(cleanup.terminationStatus, 0)
                }
            }
        }
        XCTAssertEqual(try Data(contentsOf: dst), payload)
    }

    @MainActor
    func testBundledCommand() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        let src = root.appendingPathComponent("a' b")
        let dst = root.appendingPathComponent("copy")
        let bytes = Data(repeating: 21, count: 8 << 20)
        try bytes.write(to:src)
        let model = TransferModel()
        model.request.source.path = src.path
        model.request.destination.path = dst.path
        let binary = URL(fileURLWithPath:#filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("target/release/whisk")
        for success in [true, false] {
            model.start(binary:binary)
            for _ in 0..<500 where model.running { try await Task.sleep(nanoseconds: 10_000_000) }
            XCTAssertFalse(model.running)
            XCTAssertEqual(model.success,success,model.status)
            if success { XCTAssertTrue(model.progress.contains("Local")) }
            else { XCTAssertTrue(model.status.contains("already exists"), model.status) }
            XCTAssertEqual(try Data(contentsOf:dst),bytes)
        }
    }
}
