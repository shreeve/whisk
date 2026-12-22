import XCTest
@testable import WhiskApp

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
        ws.verifyContents = true // Keeps a job record to inspect.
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

        // Copy a protected Desktop-style folder, with sparse data, between volumes.
        let folder = src + "/Desktop"
        try createFolder(folder)
        let path = folder + "/islands"
        let (bytes, gaps) = try makeShortSparseFixture(path)
        _ = try await Command("/bin/chmod", ["+a", "everyone deny delete", folder]).run().output()
        addTeardownBlock {
            _ = try await Command("/bin/chmod", ["-N", folder]).run().output()
        }
        ws.verifyContents = false // The ordinary one-step copy.
        ws.left.refresh()
        try await waitFor { ws.canPreview && ws.left.items.contains { $0.name == "Desktop" } }
        ws.left.deselectAll()
        ws.left.toggle(try XCTUnwrap(ws.left.items.first { $0.name == "Desktop" }))
        ws.copySelection(skippingConfirmation: true)
        try await waitFor { !ws.isWorking && ws.right.isReady }
        XCTAssertTrue(try XCTUnwrap(ws.transferResult, ws.error ?? ws.status).verified, ws.error ?? ws.status)
        for dir in [folder, dst + "/Desktop"] {
            let listing = try await Command("/bin/ls", ["-lde", dir]).run().output()
            XCTAssertTrue(listing.contains("everyone deny delete"), listing)
            let url = URL(fileURLWithPath: dir + "/islands")
            XCTAssertEqual(try Data(contentsOf: url), bytes)
            let reader = try FileHandle(forReadingFrom: url)
            for gap in gaps {
                XCTAssertEqual(lseek(reader.fileDescriptor, off_t(gap.lowerBound), SEEK_HOLE), off_t(gap.lowerBound))
                let data = lseek(reader.fileDescriptor, off_t(gap.lowerBound), SEEK_DATA)
                let code = errno
                XCTAssertEqual(data, gap.upperBound == bytes.count ? -1 : off_t(gap.upperBound))
                if data == -1 { XCTAssertEqual(code, ENXIO) }
            }
            try reader.close()
        }
        ws.inspectLastJob()
        try await waitFor { !ws.isWorking }
        XCTAssertEqual(ws.status, "Whisk job completed", ws.error ?? "")
    }
}

extension XCTestCase {
    @discardableResult
    func makeShortSparseFixture(_ path: String) throws -> (Data, [Range<Int>]) {
        var bytes = Data(repeating: 0x7b, count: 65_537)
        try bytes.write(to: URL(fileURLWithPath: path))
        let writer = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        try writer.synchronize()
        let gaps = [0..<4096, 8192..<16384, 32768..<65537]
        for gap in gaps {
            var hole = fpunchhole_t(fp_flags: 0, reserved: 0, fp_offset: off_t(gap.lowerBound), fp_length: off_t(gap.count))
            XCTAssertEqual(fcntl(writer.fileDescriptor, F_PUNCHHOLE, &hole), 0)
            bytes.resetBytes(in: gap)
        }
        try writer.close()
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: path)), bytes)
        return (bytes, gaps)
    }
}
