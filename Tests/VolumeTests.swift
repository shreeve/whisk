import XCTest
@testable import PairSync

@MainActor
final class VolumeTests: XCTestCase {
    func testSeparateVolumePublicationAndInspection() async throws {
        guard let mount = ProcessInfo.processInfo.environment["PAIRSYNC_TEST_VOLUME"] else {
            throw XCTSkip("Use Scripts/test-volume.sh with a disposable APFS image.")
        }
        let base = try temporaryDirectory()
        let src = base + "/source", dst = mount + "/incoming"
        let volume = try Directory(mount)
        guard mount.hasPrefix("/private/"), mount.hasSuffix("/test-volume"),
              volume.id.device != (try Directory(base)).id.device,
              try FileManager.default.contentsOfDirectory(atPath: mount).allSatisfy({ $0.hasPrefix(".") })
        else { throw UserError("Expected an empty, separately mounted test volume.") }
        try createFolder(src)
        try createFolder(dst)
        try write(src + "/one", "external")
        let suite = "PairSyncVolume.\(UUID())"
        let defaults = try XCTUnwrap(UserDefaults(suiteName: suite))
        defer { defaults.removePersistentDomain(forName: suite) }
        let history = RecoveryStore(root: URL(fileURLWithPath: base + "/history"))
        let ws = Workspace(leftPath: src, rightPath: dst, defaults: defaults, recovery: history)
        defer { ws.stop() }
        try await waitFor { ws.canPreview }
        ws.left.selectAll()
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        let result = try XCTUnwrap(ws.transferResult, ws.error ?? ws.status)
        XCTAssertTrue(result.verified, ws.error ?? ws.status)
        XCTAssertEqual(try String(contentsOfFile: dst + "/one", encoding: .utf8), "external")
        let fields = try XCTUnwrap(defaults.dictionary(forKey: "lastWhiskJob") as? [String: String])
        let record = try XCTUnwrap(WhiskRecord(saved: fields))
        XCTAssertEqual(try Directory(record.recovery).id.device, volume.id.device)
        XCTAssertFalse(record.recovery.hasPrefix(dst + "/"))
        try history.checkPrivate(URL(fileURLWithPath: record.recovery))
        ws.inspectLastJob()
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.status, "Whisk job completed", ws.error ?? "")
    }
}
