import XCTest
@testable import PairSync

@MainActor
final class SyncPlanTests: XCTestCase {
    func testExplicitScopeAndComparison() throws {
        let folder = try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst/"), mode: .mirror, scope: .folder)
        let preview = folder.command(dryRun: true)
        XCTAssertNil(preview.input)
        XCTAssertEqual(preview.arguments.suffix(2), ["/src/", "/dst/"])
        XCTAssertTrue(preview.arguments.contains("--delete"))
        XCTAssertTrue(preview.arguments.contains("-S"))
        XCTAssertTrue(preview.arguments.contains("--dry-run"))
        XCTAssertFalse(preview.arguments.contains("--super"))
        XCTAssertFalse(preview.arguments.contains("--checksum"))
        let transfer = folder.command(dryRun: false, deletionLimit: 4)
        XCTAssertTrue(transfer.arguments.contains("--max-delete=4"))
        XCTAssertTrue(transfer.arguments.contains("-S"))
        XCTAssertFalse(transfer.arguments.contains("--dry-run"))
        XCTAssertFalse(transfer.arguments.contains("--super"))

        let selection = try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst"), mode: .update,
                                     scope: .selection(["x", "y z", "new\nline", "#123"]), checksum: true)
        let selected = selection.command(dryRun: true)
        XCTAssertTrue(selected.arguments.contains("--checksum"))
        XCTAssertTrue(selected.arguments.contains("-S"))
        XCTAssertTrue(selected.arguments.contains("--files-from=-"))
        XCTAssertTrue(selected.arguments.contains("--from0"))
        XCTAssertFalse(selected.arguments.contains("--delete"))
        XCTAssertEqual(selected.input, Data("./x\0./y z\0./new\nline\0./#123\0".utf8))
        XCTAssertEqual(selected.input, selection.command(dryRun: false).input)
    }

    func testRemoteOptionsAndUnsupportedCombinations() throws {
        let host = try XCTUnwrap(RemoteHost("me@server"))
        let remote = SyncEndpoint(host: host, dir: "/srv/app")
        let local = SyncEndpoint(dir: "/tmp")
        let args = try SyncPlan(from: remote, to: local, mode: .update, scope: .selection(["log"])).command(dryRun: true).arguments
        XCTAssertTrue(args.contains(host.ssh.rsh))
        XCTAssertEqual(args.suffix(2), ["me@server:./", "/tmp/"])
        XCTAssertTrue(args.contains { $0.hasPrefix("--rsync-path=") && $0.hasSuffix("'/srv/app' rsync") })
        XCTAssertThrowsError(try SyncPlan(from: remote, to: remote, mode: .update, scope: .folder))
        XCTAssertThrowsError(try SyncPlan(from: remote, to: .init(dir: "/"), mode: .mirror, scope: .folder))
        let path = "/srv/a b/'/x[1]/star*?\\\n"
        XCTAssertTrue(host.rsyncOptions(in: path).contains { $0.contains(shellQuote(path)) })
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
            _ = try await safe.validateFolders()
            let sibling = try SyncPlan(from: .init(dir: parent), to: .init(dir: root + "/apple"), mode: mode, scope: .folder)
            _ = try await sibling.validateFolders()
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
            if FileManager.default.fileExists(atPath: root + "/CASE") {
                await assertBlocked(folded)
            } else {
                _ = try await folded.validateFolders()
            }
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

    func testUnicodeCollisionsRespectVolumeCaseRules() throws {
        let root = try temporaryDirectory()
        let sensitive = pathconf(root, _PC_CASE_SENSITIVE) == 1
        var names = DestinationNames(directory: .init(dir: root))
        for (one, two) in [("Case", "case"), ("straße", "strasse"), ("σ", "ς"), ("μ", "µ")] {
            try names.insert(one)
            try names.insert(one)
            if sensitive {
                try names.insert(two)
            } else {
                XCTAssertThrowsError(try names.insert(two), one)
            }
        }
        try names.insert("café")
        XCTAssertThrowsError(try names.insert("cafe\u{301}")) { error in
            XCTAssertTrue(error.localizedDescription.contains("Unicode"))
        }
        try names.insert("cafe")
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

    func requireTools() throws {
        try XCTSkipIf(rsyncTool == "/usr/bin/rsync", "Install rsync 3 to run integration tests.")
    }

    @MainActor
    func assertBlocked(_ plan: SyncPlan, file: StaticString = #filePath, line: UInt = #line) async {
        do {
            _ = try await plan.validateFolders()
            XCTFail("Allowed unsafe plan \(plan)", file: file, line: line)
        } catch {
            XCTAssertTrue(error is UserError, error.localizedDescription, file: file, line: line)
        }
    }

    @MainActor
    func assertStale(_ preview: SyncPreview, file: StaticString = #filePath, line: UInt = #line) async {
        do {
            _ = try await preview.verifiedCommand()
            XCTFail("A changed item escaped review", file: file, line: line)
        } catch {
            XCTAssertTrue(error is UserError, error.localizedDescription, file: file, line: line)
        }
    }

    @MainActor
    func apply(_ preview: SyncPreview, file: StaticString = #filePath, line: UInt = #line) async throws {
        let result = try await preview.verifiedCommand().run()
        XCTAssertEqual(result.status, 0, result.err, file: file, line: line)
    }
}
