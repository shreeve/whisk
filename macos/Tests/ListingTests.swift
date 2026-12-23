import XCTest
@testable import WhiskApp

@MainActor
final class ListingTests: XCTestCase {
    func testWhiskListingKeepsLiteralNamesVersionsAndTimes() throws {
        let names = [" lead", "two  spaces.txt", "café", "back\\#012slash", "new\nline"]
        var rows = names.map {
            RemoteHost.ListingRow(name: $0, directory: false, symlink: false, size: 5_000_000_000, seconds: 100,
                                  nanos: 500_000_000, version: "exact version")
        }
        rows.append(.init(name: ".hidden", directory: true, symlink: false, size: 0, seconds: 200, nanos: 0, version: nil))
        let items = try RemoteHost.items(rows, in: "/")
        XCTAssertEqual(items.first?.path, "/.hidden")
        XCTAssertTrue(items[0].isHidden && items[0].isDirectory)
        XCTAssertEqual(Set(items.dropFirst().map(\.name)), Set(names))
        XCTAssertEqual(items[1].modified, Date(timeIntervalSince1970: 100.5))
        XCTAssertEqual(items[1].size, 5_000_000_000)
        XCTAssertEqual(items[1].remoteVersion, "exact version")
        XCTAssertTrue(items[1].canPreview)
        let alias = RemoteHost.ListingRow(name: "alias", directory: false, symlink: true, size: 6, seconds: 100, nanos: 0, version: nil)
        let link = try XCTUnwrap(RemoteHost.items([alias], in: "/").first)
        XCTAssertTrue(link.isSymbolicLink)
        XCTAssertFalse(link.isDirectory)
        XCTAssertFalse(link.canPreview)
        XCTAssertTrue(try RemoteHost.items([], in: "/").isEmpty)
        XCTAssertThrowsError(try JSONDecoder().decode([RemoteHost.ListingRow].self, from: Data("[{}]".utf8)))
    }

    func testDrivesAreEasyToReach() async throws {
        let volumes = try await listLocal("/").first { $0.name == "Volumes" }
        XCTAssertEqual(volumes?.isHidden, false)
        XCTAssertFalse(connectedDrives().contains { $0.path == "/" })
    }

    func testDisplayKeepsPathsDistinctAndOnOneLine() {
        XCTAssertEqual("café 👨‍👩‍👧".displayPath, "café 👨‍👩‍👧")
        XCTAssertEqual("a\nb\tc\rd".displayPath, #"a\nb\tc\rd"#)
        XCTAssertEqual("report\u{202e}txt".displayPath, #"report\u{202e}txt"#)
        XCTAssertNotEqual("a\nb".displayPath, "a\\nb".displayPath)
    }

    func testCompactSizesPreserveExactByteCounts() {
        XCTAssertEqual(Int64(0).formattedFileSize, "0B")
        XCTAssertEqual(Int64(0).exactFileSize, "0 bytes")
        XCTAssertEqual(Int64(1).exactFileSize, "1 byte")
        XCTAssertEqual(Int64(931_123_456).formattedFileSize, "931MB")
        XCTAssertEqual(Int64(931_123_456).exactFileSize, 931_123_456.formatted() + " bytes")
    }

    func testAmbiguousAndInvalidEntriesFailClosed() {
        func row(_ name: String, size: Int64 = 1, nanos: Int64 = 0) -> RemoteHost.ListingRow {
            .init(name: name, directory: false, symlink: false, size: size, seconds: 1, nanos: nanos, version: nil)
        }
        for name in ["", ".", "..", "../x", "/etc", "sub/file", "new\0line"] {
            XCTAssertThrowsError(try RemoteHost.items([row(name)], in: "/srv"), name)
        }
        XCTAssertThrowsError(try RemoteHost.items([row("same"), row("same")], in: "/srv"))
        XCTAssertThrowsError(try RemoteHost.items([row("é"), row("e\u{301}")], in: "/srv"))
        XCTAssertThrowsError(try RemoteHost.items([row("a", size: -1)], in: "/srv"))
        XCTAssertThrowsError(try RemoteHost.items([row("a", nanos: 1_000_000_000)], in: "/srv"))
    }

    func testHostNamesThatCouldBeOptionsAreRejected() {
        for badName in ["", "-host", "host:123", "me@-host", "user@a@b", "host/sub", "host\n"] {
            XCTAssertNil(RemoteHost(badName))
        }
        XCTAssertNil(RemoteHost("-oProxyCommand=evil"))
        XCTAssertNil(RemoteHost("user@host extra"))
        XCTAssertEqual(RemoteHost("deploy@example.com")?.name, "deploy@example.com")
        XCTAssertEqual(RemoteHost("myalias")?.name, "myalias")
    }

    func testLocalRetryOnlyForUnresolvedShortHost() {
        func lookup(_ host: String, failed: String? = nil) -> String? {
            let name = failed ?? String(host.split(separator: "@").last!)
            let diagnostic = "ssh: Could not resolve hostname \(name): Name or service not known\r\n"
            return SSHConnectionIssue(host: host, diagnostic: diagnostic)?.localRetryName
        }
        XCTAssertEqual(lookup("dude"), "dude.local")
        XCTAssertEqual(lookup("alex.s@Pop-2", failed: "pop-2"), "alex.s@Pop-2.local")
        for host in ["dude.local", "studio.example", "host.", "169.254.1.2", "localhost", "127", "user@a.local"] {
            XCTAssertNil(lookup(host), host)
        }
        XCTAssertNil(lookup("studio", failed: "jump"))
        XCTAssertNil(lookup("studio", failed: "real.example"))
        let warning = "ssh: Could not resolve hostname studio: Name or service not known\nHost key verification failed."
        XCTAssertNil(SSHConnectionIssue(host: "studio", diagnostic: warning)?.localRetryName)
    }

    func testSSHIssuesOfferGuidanceAndPreserveTheDiagnostic() throws {
        let cases: [(String, SSHConnectionIssue.Reason, String)] = [
            ("ssh: Could not resolve hostname laptop: nodename nor servname provided, or not known", .name, "Sharing"),
            ("Host key verification failed.", .unknownKey, "fingerprint"),
            ("WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\nHost key verification failed.", .changedKey, "Stop"),
            ("WARNING: REVOKED HOST KEY DETECTED!", .changedKey, "Stop"),
            ("alex@laptop: Permission denied (publickey).", .login, "username"),
            ("ssh: connect to host laptop port 22: Connection refused", .refused, "Remote Login"),
            ("ssh: connect to host laptop port 22: Operation timed out", .unreachable, "network"),
            ("Connection reset by peer", .disconnected, "destination"),
            ("Bad configuration option", .other, "Terminal")
        ]
        for (message, reason, hint) in cases {
            let result = ToolResult(status: 255, out: "", err: message + "\n")
            XCTAssertThrowsError(try result.sshOutput(for: "laptop", connecting: true)) { error in
                let issue = error as? SSHConnectionIssue
                XCTAssertEqual(issue?.reason, reason, message)
                XCTAssertEqual(issue?.localRetryName, reason == .name ? "laptop.local" : nil, message)
                XCTAssertEqual(issue?.detail, message)
                XCTAssertTrue(error.localizedDescription.contains(hint))
                XCTAssertTrue(error.localizedDescription.contains("laptop"))
            }
        }
        for diagnostic in ["stat: report: Permission denied", "rsync: opendir failed: Permission denied (13)"] {
            let denied = ToolResult(status: 1, out: "", err: diagnostic)
            XCTAssertThrowsError(try denied.sshOutput(for: "laptop")) { error in
                XCTAssertTrue(error is UserError)
                XCTAssertEqual(error.localizedDescription, diagnostic)
            }
        }
        let success = ToolResult(status: 0, out: "listing", err: "Connection closed by peer")
        XCTAssertEqual(try success.sshOutput(for: "laptop"), "listing")
    }

    func testLocalListingIncludesHiddenAndKeepsLinksLiteral() async throws {
        let dir = try temporaryDirectory()
        try FileManager.default.createDirectory(atPath: dir + "/folder", withIntermediateDirectories: true)
        try Data("x".utf8).write(to: URL(fileURLWithPath: dir + "/file10.txt"))
        try Data("x".utf8).write(to: URL(fileURLWithPath: dir + "/file9.txt"))
        try Data().write(to: URL(fileURLWithPath: dir + "/.env"))
        XCTAssertEqual(chflags(dir + "/file10.txt", UInt32(UF_HIDDEN)), 0)
        for (name, target) in [("link", "folder"), ("dangling", "missing"), ("loop", "loop")] {
            try FileManager.default.createSymbolicLink(atPath: dir + "/" + name, withDestinationPath: target)
        }

        let items = try await listLocal(dir)
        XCTAssertEqual(items.map(\.name), ["folder", ".env", "dangling", "file9.txt", "file10.txt", "link", "loop"])
        XCTAssertEqual(items.filter(\.isDirectory).map(\.name), ["folder"])
        XCTAssertEqual(items.filter(\.isHidden).map(\.name), [".env", "file10.txt"])
        XCTAssertEqual(items.filter(\.isSymbolicLink).map(\.name), ["dangling", "link", "loop"])
        XCTAssertEqual(items.filter(\.canPreview).map(\.name), [".env", "file9.txt", "file10.txt"])
        XCTAssertEqual(items.first { $0.name == "link" }?.size, Int64("folder".utf8.count))
        XCTAssertEqual(items.first { $0.name == "file9.txt" }?.size, 1)
    }

    func testLocalNavigationRejectsReplacedFolderAndRestoresLiteralSelection() async throws {
        let dir = try temporaryDirectory()
        try createFolder(dir + "/folder")
        try createFolder(dir + "/target/child")
        let pane = FileBrowserViewModel(path: dir)
        defer { pane.stop() }
        try await waitFor { pane.isReady }
        let folder = try XCTUnwrap(pane.items.first { $0.name == "folder" })
        pane.toggle(folder)
        try FileManager.default.removeItem(atPath: folder.path)
        try FileManager.default.createSymbolicLink(atPath: folder.path, withDestinationPath: "target")
        for path in [folder.path, folder.path + "/child"] {
            pane.open(path)
            try await waitFor { !pane.isLoading }
            XCTAssertNotNil(pane.loadError)
            pane.returnToListing()
            try await waitFor { !pane.isLoading }
            XCTAssertEqual(pane.path, dir)
            XCTAssertEqual(try pane.scope(), .selection(["folder"]))
            XCTAssertEqual(try pane.checkedItems().first?.isDirectory, false)
        }
    }

    func testLocalListingReportsErrors() async {
        do {
            _ = try await listLocal("/nonexistent-\(UUID())")
            XCTFail("expected an error")
        } catch {}
    }
}

extension XCTestCase {
    /// A fresh directory, removed when the test ends. Symlinks are resolved (/var → /private/var).
    func temporaryDirectory() throws -> String {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("whisk-test-\(UUID())")
        try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true)
        addTeardownBlock { try? FileManager.default.removeItem(at: url) }
        return url.resolvingSymlinksInPath().path
    }
}
