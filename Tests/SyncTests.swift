import XCTest
@testable import PairSync

@MainActor
final class SyncPlanTests: XCTestCase {
    func testExplicitScopeAndComparison() throws {
        let folder = try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst/"), mode: .mirror, scope: .folder)
        let request = try WhiskRequest(folder, intent: .preview, verify: false, left: UUID(), right: UUID())
        XCTAssertEqual(request.source, "/src")
        XCTAssertEqual(request.destination, "/dst/")
        XCTAssertEqual(request.mode, "mirror")
        XCTAssertTrue(request.quick)
        XCTAssertFalse(request.verify)
        XCTAssertEqual(request.scope, .folder)
        let encoded = try JSONSerialization.jsonObject(with: Data(request.json.utf8)) as? [String: Any]
        XCTAssertEqual(encoded?["scope"] as? String, "all")
        XCTAssertThrowsError(try WhiskRequest(folder, intent: .copy, verify: true, left: UUID(), right: UUID()))
        let names = ["x", "y z", "new\nline", "#123", "a*?", "a\\#012"]
        let selection = try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst"), mode: .update,
                                     scope: .selection(names), checksum: true)
        for intent in [SyncIntent.copy, .preview] {
            let selected = try WhiskRequest(selection, intent: intent, verify: true, left: UUID(), right: UUID())
            let json = try JSONSerialization.jsonObject(with: Data(selected.json.utf8)) as? [String: Any]
            XCTAssertEqual(json?["scope"] as? [String], names)
            XCTAssertEqual(selected.mode, intent == .copy ? "copy" : "update")
            XCTAssertFalse(selected.quick)
            XCTAssertTrue(selected.verify)
        }
    }

    func testRemoteOptionsAndUnsupportedCombinations() throws {
        let host = try XCTUnwrap(RemoteHost("me@server"))
        let remote = SyncEndpoint(host: host, dir: "/srv/app")
        let plan = try SyncPlan(from: remote, to: .init(dir: "/tmp"), mode: .update, scope: .selection(["log"]))
        XCTAssertThrowsError(try WhiskRequest(plan, intent: .preview, verify: false, left: UUID(), right: UUID()))
        for address in ["127.0.0.1", "::1", "fe80::1%en0", "fe80::1%4"] { XCTAssertTrue(SSHMaster.numeric(address)) }
        for address in ["alias", "::1%en0", "fe80::1%", "fe80::1%en 0", "127.0.0.1%en0"] {
            XCTAssertFalse(SSHMaster.numeric(address))
        }
        XCTAssertThrowsError(try SyncPlan(from: remote, to: remote, mode: .update, scope: .folder))
        XCTAssertThrowsError(try SyncPlan(from: remote, to: .init(dir: "/"), mode: .mirror, scope: .folder))
    }

    func testInvalidSelectionNeverBroadensToFolder() {
        for names in [[], [""], ["."], [".."], ["/full/path"], ["x/y"], ["a\0b"], ["a", "a"]] {
            XCTAssertThrowsError(try SyncPlan(from: .init(dir: "/a"), to: .init(dir: "/b"), mode: .mirror, scope: .selection(names)))
        }
        for dir in ["", "relative", "/a/../b", "/bad\0name"] {
            XCTAssertThrowsError(try SyncPlan(from: .init(dir: dir), to: .init(dir: "/b"), mode: .mirror, scope: .folder))
        }
    }

    func testWholeFolderAndSelectedOverlapsInBothModes() async throws {
        let root = try temporaryDirectory()
        let parent = root + "/app"
        let child = parent + "/app"
        try createFolder(child + "/deep")
        try createFolder(parent + "/other")
        try createFolder(root + "/apple")
        for mode in SyncMode.allCases {
            for (source, destination, scope) in [
                (root, root, SyncScope.folder), (parent, root, .folder), (root, child, .folder),
                (parent, parent + "/", .selection(["app"])), (parent, root, .selection(["app"])),
                (parent, child + "/deep", .selection(["app"]))
            ] {
                let plan = try SyncPlan(from: .init(dir: source), to: .init(dir: destination), mode: mode, scope: scope)
                await assertBlocked(plan)
            }
            let safe = try SyncPlan(from: .init(dir: parent), to: .init(dir: root), mode: mode, scope: .selection(["other"]))
            await assertBlocked(safe)
            let sibling = try SyncPlan(from: .init(dir: parent), to: .init(dir: root + "/apple"), mode: mode, scope: .folder)
            _ = try await sibling.preview()
        }
    }

    func testSelectedLandingOnAncestorAndCaseAlias() async throws {
        let root = try temporaryDirectory()
        try createFolder(root + "/Case/CASE")
        try createFolder(root + "/Case/nested/Case")
        for mode in SyncMode.allCases {
            let deep = try SyncPlan(from: .init(dir: root + "/Case/nested"), to: .init(dir: root), mode: mode, scope: .selection(["Case"]))
            await assertBlocked(deep)
            let folded = try SyncPlan(from: .init(dir: root + "/Case"), to: .init(dir: root), mode: mode, scope: .selection(["CASE"]))
            await assertBlocked(folded)
        }
    }

    func testOverlapCheckFollowsSymlinksAndProtectsTheLink() async throws {
        let root = try temporaryDirectory()
        try createFolder(root + "/real/inner")
        try createFolder(root + "/aliases")
        let alias = root + "/aliases/link"
        try FileManager.default.createSymbolicLink(atPath: alias, withDestinationPath: root + "/real")
        for dir in ["/real", "/aliases"] {
            let plan = try SyncPlan(from: .init(dir: alias + "/inner"), to: .init(dir: root + dir), mode: .mirror, scope: .folder)
            await assertBlocked(plan)
        }
    }

    func testEquivalentSelectionSpellingsCannotAuthorizeTwoWrites() {
        XCTAssertThrowsError(try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst"), mode: .update,
                                          scope: .selection(["café", "cafe\u{301}"])))
    }
}

extension XCTestCase {
    /// Distinct data islands, unaligned boundaries and a trailing hole exercise
    /// both logical length and physical allocation on APFS.
    func makeSparseFile(_ path: String, length: Int, seed: UInt8) throws -> Data {
        var expected = Data(count: length)
        XCTAssertTrue(FileManager.default.createFile(atPath: path, contents: nil))
        let file = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        defer { try? file.close() }
        for offset in [0, length / 3 + 123, length - 42_800] {
            let bytes = Data(repeating: seed, count: 4097)
            expected.replaceSubrange(offset..<(offset + bytes.count), with: bytes)
            try file.seek(toOffset: UInt64(offset))
            try file.write(contentsOf: bytes)
        }
        try file.truncate(atOffset: UInt64(length))
        return expected
    }

    func assertSparseCopy(_ path: String, bytes: Data, file: StaticString = #filePath, line: UInt = #line) throws {
        let url = URL(fileURLWithPath: path)
        XCTAssertEqual(try Data(contentsOf: url), bytes, file: file, line: line)
        if try url.resourceValues(forKeys: [.volumeSupportsSparseFilesKey]).volumeSupportsSparseFiles == true {
            var info = stat()
            XCTAssertEqual(stat(path, &info), 0, file: file, line: line)
            XCTAssertLessThan(info.st_blocks * 512, Int64(bytes.count / 8), file: file, line: line)
        }
    }

    func createFolder(_ path: String) throws {
        try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: true)
    }

    func write(_ path: String, _ text: String = "") throws {
        try Data(text.utf8).write(to: URL(fileURLWithPath: path))
    }

    @MainActor
    func assertBlocked(_ plan: SyncPlan, file: StaticString = #filePath, line: UInt = #line) async {
        do {
            _ = try await plan.preview()
            XCTFail("Allowed unsafe plan \(plan)", file: file, line: line)
        } catch {
            XCTAssertTrue(error is UserError, error.localizedDescription, file: file, line: line)
        }
    }
}
