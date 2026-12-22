import XCTest
@testable import WhiskApp

final class PairSyncImportTests: XCTestCase {
    private func defaults() throws -> UserDefaults {
        let key = "WhiskImport.\(UUID())"
        let value = try XCTUnwrap(UserDefaults(suiteName: key))
        addTeardownBlock { UserDefaults.standard.removePersistentDomain(forName: key) }
        return value
    }
    private func job(_ digit: String) -> [String: String] {
        ["id": String(repeating: digit, count: 32), "destination": "/tmp/to", "recovery": "/tmp/recovery"]
    }

    func testImportsSettingsAndUnresolvedJobsOnce() throws {
        let new = try defaults()
        let old: [String: Any] = ["browserSize": "Small", "checksum": true, "useWhisk": false, "confirmNewCopies": false,
                                  "lastWhiskJob": job("c"), "outstandingWhiskJobs": [job("a"), job("b")],
                                  "SUEnableAutomaticChecks": false, "NSWindow Frame main": "0 0 1 1"]
        PairSyncImport.run(from: old, into: new)
        XCTAssertEqual(new.string(forKey: "browserSize"), "Small")
        XCTAssertTrue(new.bool(forKey: "checksum"))
        XCTAssertEqual(new.object(forKey: "useWhisk") as? Bool, false)
        XCTAssertEqual(new.array(forKey: "outstandingWhiskJobs") as? [[String: String]], [job("a"), job("b")])
        for key in ["confirmNewCopies", "lastWhiskJob", "SUEnableAutomaticChecks", "NSWindow Frame main"] {
            XCTAssertNil(new.object(forKey: key), key)
        }
        // A job resolved in Whisk must not return on the next launch.
        new.set([job("b")], forKey: "outstandingWhiskJobs")
        PairSyncImport.run(from: old, into: new)
        XCTAssertEqual(new.array(forKey: "outstandingWhiskJobs") as? [[String: String]], [job("b")])
    }

    func testKeepsExistingWhiskChoicesAndIgnoresDamagedRecords() throws {
        let new = try defaults()
        new.set("Large", forKey: "browserSize")
        new.set([job("a")], forKey: "outstandingWhiskJobs")
        PairSyncImport.run(from: ["browserSize": "Small", "showHidden": true,
                                  "outstandingWhiskJobs": [job("a"), ["id": "short"], 7, job("b")] as [Any]], into: new)
        XCTAssertEqual(new.string(forKey: "browserSize"), "Large")
        XCTAssertTrue(new.bool(forKey: "showHidden"))
        XCTAssertEqual(new.array(forKey: "outstandingWhiskJobs") as? [[String: String]], [job("a"), job("b")])
    }

    func testWithoutPairSyncNothingChanges() throws {
        let new = try defaults()
        PairSyncImport.run(from: [:], into: new)
        for key in PairSyncImport.settings + [PairSyncImport.jobs] { XCTAssertNil(new.object(forKey: key), key) }
        XCTAssertTrue(new.bool(forKey: PairSyncImport.marker))
    }
}
