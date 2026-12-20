import XCTest
@testable import WhiskUpdater

final class TransferTests: XCTestCase {
    @MainActor
    func testSparkleRequiresTheWhiskIdentityAndFeed() throws {
        let plist = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("Info.plist")
        let metadata = try PropertyListSerialization.propertyList(from: Data(contentsOf: plist), format: nil)
        var info = try XCTUnwrap(metadata as? [String: Any])
        XCTAssertTrue(AppDelegate.supportsUpdates(info))
        var preview = info
        preview["CFBundleIdentifier"] = "com.github.shreeve.whisk.dev"
        XCTAssertFalse(AppDelegate.supportsUpdates(preview))
        info.removeValue(forKey: "SUFeedURL")
        XCTAssertFalse(AppDelegate.supportsUpdates(info))
        XCTAssertFalse(AppDelegate.supportsUpdates([:]))
    }

    func testArgumentsAreLiteral() {
        var request = CopyRequest(source: Location(path: "/tmp/it's mine"),
                                  destination: Location(remote:true, host:"studio", path:"backups/"))
        request.exclusions = [".rip", "x y"]
        XCTAssertEqual(request.target, "studio:~/backups/it's mine")
        XCTAssertEqual(request.arguments, ["--exclude",".rip","--exclude","x y","--","/tmp/it's mine","studio:backups/"])
        XCTAssertTrue(request.command!.contains("'\\''"))
        request.source.remote = true
        request.source.host = "elsewhere"
        XCTAssertNil(request.arguments)
        request.destination = Location(path:"/tmp/foo")
        XCTAssertNil(request.arguments)
        request.source.absolute = true
        XCTAssertEqual(request.arguments?.suffix(2),["elsewhere:/tmp/it's mine","/tmp/foo"])
        request.source.host = "-oProxyCommand"
        XCTAssertNil(request.arguments)
    }

    func testRemotePathBase() {
        var remote = Location(remote: true, host: "studio")
        XCTAssertNil(remote.operand)
        for path in ["tmp/", "~/tmp/", "~//tmp/"] {
            remote.path = path
            XCTAssertEqual(remote.operand, "studio:tmp/")
        }
        remote.path = "~/"
        XCTAssertEqual(remote.operand, "studio:./")
        for path in ["/tmp/", "/", "../folder", "~/../folder", "~someone"] {
            remote.path = path
            XCTAssertNil(remote.operand)
        }
        remote.absolute = true
        for path in ["tmp/", "/", "//", "/./", "/tmp/.."] {
            remote.path = path
            XCTAssertNil(remote.operand)
        }
        remote.path = "/tmp/"
        XCTAssertEqual(remote.operand, "studio:/tmp/")
    }

    func testReviewMatchesOperands() {
        var request = CopyRequest(source: Location(remote: true, host: "studio", path: "~/project/"),
                                  destination: Location(path: "~/Downloads/"))
        let downloads = NSHomeDirectory() + "/Downloads/"
        XCTAssertEqual(request.target, downloads + "project")
        XCTAssertEqual(request.arguments, ["--", "studio:project/", downloads])
        for path in ["/", "/tmp/", "~", "~/", "~//", ".", "./", "~/./", "folder/.", "folder/..", "one\ntwo"] {
            request.source.path = path
            XCTAssertNil(request.arguments, path)
        }
        request.source = Location(remote: true, host: "studio", path: "/tmp/", absolute: true)
        XCTAssertEqual(request.target, downloads + "tmp")
        XCTAssertEqual(request.arguments, ["--", "studio:/tmp/", downloads])
        request.source = Location(path: "/tmp/project")
        request.destination = Location(remote: true, host: "studio", path: "~/")
        XCTAssertEqual(request.target, "studio:~/project")
        XCTAssertEqual(request.arguments, ["--", "/tmp/project", "studio:./"])
        request.destination.path = "/tmp/"
        XCTAssertNil(request.arguments)
        request.destination.absolute = true
        XCTAssertEqual(request.target, "studio:/tmp/project")
        XCTAssertEqual(request.arguments, ["--", "/tmp/project", "studio:/tmp/"])
        request.source.path = "/"
        XCTAssertNil(request.arguments)
    }

    func testReviewRejectsMissingSourceAndConflicts() throws {
        let files = FileManager.default
        let root = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try files.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? files.removeItem(at: root) }
        let src = root.appendingPathComponent("example")
        let dst = root.appendingPathComponent("copy")
        var request = CopyRequest(source: Location(path: src.path), destination: Location(path: dst.path))
        XCTAssertNotNil(request.localIssue)
        try Data([42]).write(to: src)
        XCTAssertNil(request.localIssue)
        request.destination.path += "/"
        XCTAssertNotNil(request.localIssue)
        try files.createDirectory(at: dst, withIntermediateDirectories: false)
        XCTAssertNil(request.localIssue)
        try files.createSymbolicLink(atPath: request.targetPath, withDestinationPath: "missing")
        XCTAssertNotNil(request.localIssue)
        request.destination.path = dst.path
        XCTAssertNotNil(request.localIssue)
        request.destination.path += "-new"
        request.source.path = dst.appendingPathComponent("example").path + "/"
        XCTAssertNotNil(request.localIssue)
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
        let remote = Location(remote: true, host: host, path: "/private/tmp/whisk-ui-" + UUID().uuidString, absolute: true)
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
    func testSpecialFileReceiptAndBrokenLink() async throws {
        let root = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString)
        try FileManager.default.createDirectory(at: root, withIntermediateDirectories: false)
        defer { try? FileManager.default.removeItem(at: root) }
        let model = TransferModel()
        let binary = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent().appendingPathComponent("target/release/whisk")
        model.request.source.path = "/dev/null"
        model.request.destination.path = root.appendingPathComponent("copy").path
        XCTAssertNil(model.request.localIssue)
        model.start(binary: binary)
        for _ in 0..<500 where model.running { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(model.success, model.status)
        XCTAssertEqual(model.skippedCount, 1)
        XCTAssertTrue(model.log.contains("character device") && model.log.contains("/dev/null"))
        XCTAssertFalse(FileManager.default.fileExists(atPath: model.request.destination.path))
        model.request.source.path = root.appendingPathComponent("broken").path
        try FileManager.default.createSymbolicLink(atPath: model.request.source.path, withDestinationPath: "../missing")
        XCTAssertNil(model.request.localIssue)
        model.start(binary: binary)
        for _ in 0..<500 where model.running { try await Task.sleep(nanoseconds: 10_000_000) }
        XCTAssertTrue(model.success, model.status)
        XCTAssertEqual(model.skippedCount, 0)
        XCTAssertTrue(model.log.isEmpty)
        XCTAssertEqual(try FileManager.default.destinationOfSymbolicLink(atPath: model.request.destination.path), "../missing")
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
