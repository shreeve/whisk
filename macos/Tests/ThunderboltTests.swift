import XCTest
@testable import WhiskApp

final class ThunderboltTests: XCTestCase {
    func testOnlyValidBridgePeersOnTheSameNetworkQualify() throws {
        let local = try XCTUnwrap(ThunderboltRoute.Bridge("bridge0 169.254.76.220 0xffff0000\n"))
        let peer = try XCTUnwrap(ThunderboltRoute.Bridge("bridge7 169.254.28.40 0xffff0000"))
        XCTAssertTrue(local.reaches(peer))
        XCTAssertFalse(local.reaches(local))
        XCTAssertFalse(local.reaches(try XCTUnwrap(.init("bridge0 169.254.28.40 0xffffff00"))))
        XCTAssertFalse(local.reaches(try XCTUnwrap(.init("bridge0 10.0.0.100 0xffffff00"))))
        for line in ["", "en0 169.254.28.40 0xffff0000", "bridge1 127.0.0.1 0xff000000",
                     "bridge0 169.254.1.512 0xffff0000", "bridge0 169.254.1.3;id 0xffff0000",
                     "bridge0 169.254.1.3 0xff00ff00", "bridge0 169.254.1.3 0xffff0000\nextra",
                     "bridge0;id 169.254.1.3 0xffff0000"] {
            XCTAssertNil(ThunderboltRoute.Bridge(line), line)
        }
    }

    func testRespectsSSHConfigurationAndUsesOriginalKey() {
        let config = "hostname studio.local\nport 22\naddressfamily any\ncanonicalizehostname false\n"
        XCTAssertEqual(ThunderboltRoute.lookupName(config: config), "studio.local")
        XCTAssertEqual(ThunderboltRoute.lookupName(config: config + "hostkeyalias studio"), "studio")
        for option in ["proxyjump gateway", "proxycommand custom", "bindinterface en0", "bindaddress 10.0.0.1",
                       "port 2222", "addressfamily inet6", "canonicalizehostname true", "hostkeyalias x%h",
                       "remotecommand custom"] {
            XCTAssertNil(ThunderboltRoute.lookupName(config: config + option), option)
        }
    }

    func testRequiresOriginalSessionAccountHomeAndBridgeEndpoints() {
        let route = ThunderboltRoute(local: "169.254.1.4", peer: "169.254.1.8", hostKey: "studio.local")
        let fields = ["session", "user", "/Users/user", "169.254.1.4 12345 169.254.1.8 22"]
        func accepted(_ values: [String]) -> Bool {
            route.confirms(values.joined(separator: "\0"), session: "session", account: "user", home: "/Users/user")
        }
        XCTAssertTrue(accepted(fields))
        for (i, value) in ["other", "root", "/tmp", "10.0.0.2 12345 169.254.1.8 22"].enumerated() {
            var changed = fields
            changed[i] = value
            XCTAssertFalse(accepted(changed))
        }
        XCTAssertFalse(accepted(fields + ["banner"]))
        XCTAssertFalse(accepted(["session", "user", "/Users/user", "169.254.1.4 12345 10.0.0.2 22"]))
    }

    func testSSHUsesTheVerifiedDirectRoute() throws {
        var ssh = SSH(config: "/tmp/test config")
        let original = ssh.options
        let route = ThunderboltRoute(local: "169.254.1.4", peer: "169.254.1.8", hostKey: "studio.local")
        ssh.thunderbolt = route
        let host = try XCTUnwrap(RemoteHost("user@studio", ssh: ssh))
        XCTAssertEqual(host.ssh.thunderbolt, route)
        for option in ["HostName=169.254.1.8", "BindAddress=169.254.1.4", "HostKeyAlias=studio.local",
                       "StrictHostKeyChecking=yes", "BatchMode=yes", "UpdateHostKeys=no"] {
            XCTAssertTrue(host.ssh.options.contains(option))
        }
        XCTAssertTrue(host.ssh.options.contains { $0.hasSuffix("/" + route.socket) })
        XCTAssertFalse(original.contains("HostName=169.254.1.8"))
        XCTAssertFalse(host.ssh.options.contains(where: { $0.hasSuffix("/%C") }))
    }
}
