import XCTest
@testable import WhiskApp

@MainActor
final class SyncPlanTests: XCTestCase {
    func testExplicitScopeAndComparison() throws {
        let folder = try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst/"), mode: .mirror, scope: .folder)
        let request = try WhiskRequest(folder, intent: .preview, verify: false)
        XCTAssertEqual(request.source, "/src")
        XCTAssertEqual(request.destination, "/dst/")
        XCTAssertEqual(request.mode, "mirror")
        XCTAssertTrue(request.quick)
        XCTAssertFalse(request.verify)
        XCTAssertEqual(request.scope, .folder)
        let encoded = try JSONSerialization.jsonObject(with: Data(request.json.utf8)) as? [String: Any]
        XCTAssertEqual(encoded?["scope"] as? String, "all")
        XCTAssertThrowsError(try WhiskRequest(folder, intent: .copy, verify: true))
        let names = ["x", "y z", "new\nline", "#123", "a*?", "a\\#012"]
        let selection = try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst"), mode: .update,
                                     scope: .selection(names), checksum: true)
        for intent in [SyncIntent.copy, .preview] {
            let selected = try WhiskRequest(selection, intent: intent, verify: true)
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
        XCTAssertThrowsError(try WhiskRequest(plan, intent: .preview, verify: false))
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

    func testCommandSaysWhatTheWindowDoes() throws {
        let here = SyncEndpoint(dir: "/Users/me/My Files"), there = SyncEndpoint(host: RemoteHost("me@studio.local"), dir: "/data")
        func command(_ plan: SyncPlan, copying: Bool = false, verify: Bool = false, thunderbolt: Bool = true, skipping: Bool = false) -> String {
            plan.command(copying: copying, verify: verify, thunderbolt: thunderbolt, skippingConflicts: skipping)
        }
        let some = SyncScope.selection(["a", "it's $5"])
        let copy = try SyncPlan(from: here, to: there, mode: .update, scope: some, checksum: true)
        XCTAssertEqual(command(copy, copying: true),
                       #"whisk '/Users/me/My Files/a' '/Users/me/My Files/it'\''s $5' me@studio.local:/data/"#)
        XCTAssertEqual(command(copy, verify: true, thunderbolt: false, skipping: true),
                       #"whisk sync --checksum --skip-conflicts --verify --ssh --only a --only 'it'\''s $5' '/Users/me/My Files' me@studio.local:/data"#)
        let mirror = try SyncPlan(from: there, to: .init(dir: "/Volumes/Backup"), mode: .mirror, scope: .folder)
        XCTAssertEqual(command(mirror), "whisk sync --delete me@studio.local:/data /Volumes/Backup")
        // SSH only matters with another computer.
        let local = try SyncPlan(from: here, to: .init(dir: "/b"), mode: .update, scope: .folder)
        XCTAssertEqual(command(local, thunderbolt: false), "whisk sync '/Users/me/My Files' /b")
        // A name that looks like an option stays a name.
        let dash = try SyncPlan(from: .init(dir: "/a"), to: .init(dir: "/b"), mode: .update, scope: .selection(["-x"]))
        XCTAssertEqual(command(dash), "whisk sync --only=-x /a /b")
    }

    func testEquivalentSelectionSpellingsCannotAuthorizeTwoWrites() {
        XCTAssertThrowsError(try SyncPlan(from: .init(dir: "/src"), to: .init(dir: "/dst"), mode: .update,
                                          scope: .selection(["café", "cafe\u{301}"])))
    }
}

extension XCTestCase {
    func createFolder(_ path: String) throws {
        try FileManager.default.createDirectory(atPath: path, withIntermediateDirectories: true)
    }

    func write(_ path: String, _ text: String = "") throws {
        try Data(text.utf8).write(to: URL(fileURLWithPath: path))
    }
}
