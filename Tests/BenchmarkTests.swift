import XCTest
@testable import PairSync

@MainActor
final class BenchmarkTests: XCTestCase {
    func testMigration() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"], env["PAIRSYNC_PROFILE"] == "1"
        else { throw XCTSkip("Opt-in migration benchmark") }
        var host = try XCTUnwrap(RemoteHost(name))
        _ = try await host.connect()
        let peer = host
        XCTAssertNotNil(peer.ssh.thunderbolt)
        let local = try temporaryDirectory()
        let remote = "/private/tmp/pairsync-profile-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 " + remote)
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        let src = local + "/source"
        try createFolder(src)
        let count = 10_000
        let tree = src + "/Code"
        try createFolder(tree)
        for i in 0..<count {
            let dir = tree + "/group-\(i / 100)"
            if i % 100 == 0 { try createFolder(dir) }
            try write(dir + "/f-\(i)", "sample \(i)")
        }
        _ = try await Command("/bin/dd", ["if=/dev/urandom", "of=" + tree + "/archive", "bs=1048576", "count=1024"]).run().output()
        for round in 1...3 {
            let dest = remote + "/run-\(round)"
            _ = try await peer.shell("mkdir " + dest)
            let store = RecoveryStore(root: URL(fileURLWithPath: local + "/store-\(round)"))
            let plan = try SyncPlan(from: .init(dir: src), to: .init(host: peer, dir: dest),
                                    mode: .update, scope: .selection(["Code"]))
            let timer = QuickCopyTests.Timer()
            let result = try await QuickCopy.run(plan, store: store, whisk: binary, willPublish: {},
                                                 report: { await timer.update($0) })
            let seconds = (ContinuousClock.now - timer.start) / .seconds(1)
            let copy = try XCTUnwrap(result)
            XCTAssertEqual(copy.files, count + 1)
            XCTAssertTrue(store.hasLatest)
            let payload = await timer.copy ?? -1
            print("MIGRATION round=\(round) bytes=\(copy.bytes) payload=\(payload) tail=\(seconds-payload) total=\(seconds)")
            for mode in ["cold","warm","edit"] {
                if mode == "edit" { try write(tree + "/group-0/f-0", "changed-\(round)" + String(repeating:"x", count: round)) }
                let start = ContinuousClock.now
                let diff = try await store.preview(plan)
                print("COMPARE round=\(round) \(mode) seconds=\((ContinuousClock.now-start) / .seconds(1)) changes=\(diff.changes.count)")
                XCTAssertEqual(diff.changes.map(\.name), mode == "edit" ? ["Code/group-0/f-0"] : [])
            }
            _ = try await peer.shell("find " + dest + " -depth -delete")
        }
    }
}

extension BenchmarkTests {
    /// Generates a high-fanout, metadata-heavy tree on the sender. Timings
    /// exclude fixture creation, independent integrity checks, and teardown.
    func testLargePeerPlan() async throws {
        let env = ProcessInfo.processInfo.environment
        guard env["PAIRSYNC_LARGE_PROFILE"] == "1", let name = env["PAIRSYNC_TEST_PEER"],
              let binary = env["PAIRSYNC_TEST_WHISK"] else { throw XCTSkip("Opt-in million-file peer run") }
        var host = try XCTUnwrap(RemoteHost(name))
        _ = try await host.connect()
        let peer = host
        XCTAssertNotNil(peer.ssh.thunderbolt)
        let local = try temporaryDirectory()
        let remote = "/private/tmp/pairsync-scale-" + UUID().uuidString
        _ = try await peer.shell("mkdir -m 700 " + remote)
        addTeardownBlock { _ = try await peer.shell("find " + remote + " -depth -delete") }
        let source = local + "/source"
        try createFolder(source)
        let script = #"""
        Dir.chdir(ARGV.fetch(0))
        Dir.mkdir("Code")
        100.times do |d|
          Dir.mkdir("Code/p#{d}")
          10.times do |g|
            parent = "Code/p#{d}/g#{g}"
            Dir.mkdir(parent)
            1000.times { |n| File.open("#{parent}/f#{n}", "wx") { |f| f.write("Hello\n") } }
          end
        end
        """#
        _ = try await Command("/usr/bin/ruby", ["--disable-gems", "-e", script, source]).run().output()
        let store = RecoveryStore(root: URL(fileURLWithPath: local + "/history"))
        let plan = try SyncPlan(from: .init(dir: source), to: .init(host: peer, dir: remote),
                                mode: .update, scope: .selection(["Code"]))
        let timer = QuickCopyTests.Timer()
        let result = try await QuickCopy.run(plan, store: store, whisk: binary, willPublish: {},
                                             report: { await timer.update($0) })
        let total = (ContinuousClock.now - timer.start) / .seconds(1)
        let receipt = try XCTUnwrap(result)
        XCTAssertEqual(receipt.files, 1_000_000)
        XCTAssertEqual(receipt.bytes, 6_000_000)
        let stream = await timer.copy ?? -1
        print("SCALE copy=\(stream) tail=\(total-stream) total=\(total)")
        for run in ["cold", "warm", "edit"] {
            if run == "edit" {
                try write(source + "/Code/p12/g7/f1", "source change")
                _ = try await peer.shell("echo destination-change > \(remote)/Code/p97/g3/f8")
            }
            let start = ContinuousClock.now
            let preview = try await store.preview(plan)
            let elapsed = (ContinuousClock.now - start) / .seconds(1)
            var usage = rusage()
            getrusage(RUSAGE_SELF, &usage)
            print("SCALE \(run) seconds=\(elapsed) changes=\(preview.changes.count) peakBytes=\(usage.ru_maxrss)")
            let expected: Set<String> = run == "edit" ? ["Code/p12/g7/f1", "Code/p97/g3/f8"] : []
            XCTAssertEqual(Set(preview.changes.map(\.name)), expected)
        }
    }
}
