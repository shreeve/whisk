import XCTest
@testable import PairSync

@MainActor
final class BenchmarkTests: XCTestCase {
    // Edit the existing inode. Replacing its directory entry also changes
    // the parent mtime and introduces another legitimate metadata decision.
    private func edit(_ path: String, _ text: String) throws {
        let file = try FileHandle(forWritingTo: URL(fileURLWithPath: path))
        try file.truncate(atOffset: 0)
        try file.write(contentsOf: Data(text.utf8))
        try file.close()
    }

    func testMigration() async throws {
        let env = ProcessInfo.processInfo.environment
        guard let name = env["PAIRSYNC_TEST_PEER"], let binary = env["PAIRSYNC_TEST_WHISK"], env["PAIRSYNC_PROFILE"] == "1"
        else { throw XCTSkip("Opt-in migration benchmark") }
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: binary)))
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
            let storage = remote + "/storage-\(round)"
            _ = try await peer.shell("mkdir -m 700 " + storage)
            let plan = try SyncPlan(from: .init(dir: src), to: .init(host: peer, dir: dest),
                                    mode: .update, scope: .selection(["Code"]))
            let begin = ContinuousClock.now
            let review = try await plan.preview(intent: .copy, thunderbolt: true)
            XCTAssertEqual(review.rows.filter { $0.bytes > 0 }.count, count + 1)
            let copy = try await apply(review, recovery: storage)
            let seconds = (ContinuousClock.now - begin) / .seconds(1)
            print("MIGRATION round=\(round) bytes=\(copy.bytes) total=\(seconds)")
            for mode in ["cold","warm","edit"] {
                if mode == "edit" { try edit(tree + "/group-0/f-0", "changed-\(round)" + String(repeating:"x", count: round)) }
                let start = ContinuousClock.now
                let diff = try await plan.preview(thunderbolt: true)
                print("COMPARE round=\(round) \(mode) seconds=\((ContinuousClock.now-start) / .seconds(1)) changes=\(diff.changes.count)")
                // Publication replaces one entry and restores its parent's mtime.
                XCTAssertEqual(diff.changes.map(\.path), mode == "edit" ? ["Code/group-0", "Code/group-0/f-0"] : [])
                XCTAssertEqual(diff.changes.map(\.action), mode == "edit" ? ["Metadata", "Replace"] : [])
                XCTAssertEqual(diff.changes.filter { $0.action == "Replace" }.map(\.path), mode == "edit" ? ["Code/group-0/f-0"] : [])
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
        let branches = env["PAIRSYNC_SCALE_SAMPLE"] == "1" ? 2 : 100
        let verify = env["PAIRSYNC_SCALE_DEFAULT"] != "1"
        var host = try XCTUnwrap(RemoteHost(name, ssh: SSH(helper: binary)))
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
        Integer(ARGV.fetch(1)).times do |d|
          Dir.mkdir("Code/p#{d}")
          10.times do |g|
            parent = "Code/p#{d}/g#{g}"
            Dir.mkdir(parent)
            1000.times { |n| File.open("#{parent}/f#{n}", "wx") { |f| f.write("Hello\n") } }
          end
        end
        """#
        _ = try await Command("/usr/bin/ruby", ["--disable-gems", "-e", script, source, String(branches)]).run().output()
        _ = try await peer.shell("mkdir -m 700 \(remote)/data \(remote)/history")
        let plan = try SyncPlan(from: .init(dir: source), to: .init(host: peer, dir: remote + "/data"),
                                mode: .update, scope: .selection(["Code"]))
        let begin = ContinuousClock.now
        let review = try await plan.preview(intent: .copy, thunderbolt: true, summaryOnly: true, verify: verify, streamCopy: true)
        XCTAssertTrue(review.summary.streaming)
        XCTAssertEqual(review.request.verify, verify)
        let files = branches * 10_000
        print("SCALE files=\(files) verify=\(verify) review=\((ContinuousClock.now - begin) / .seconds(1))")
        let sampler = Task { [job = review.job] in
            var last: WhiskProgress.Phase?
            while !Task.isCancelled {
                if let phase = job.progress()?.phase, phase != last {
                    print("SCALE phase=\(phase.rawValue) at=\((ContinuousClock.now - begin) / .seconds(1))")
                    last = phase
                }
                try await Task.sleep(for: .milliseconds(10))
            }
        }
        defer { sampler.cancel() }
        let receipt = try await apply(review, recovery: remote + "/history", received: {
            print("SCALE receipt=\((ContinuousClock.now - begin) / .seconds(1))")
            sampler.cancel()
        })
        let total = (ContinuousClock.now - begin) / .seconds(1)
        XCTAssertEqual(receipt.published, files + branches * 11 + 1)
        XCTAssertEqual(receipt.bytes, Int64(files * 6))
        XCTAssertEqual(receipt.skippedCount, 0)
        print("SCALE total=\(total)")
        // Check all received bytes outside the Copy timer in both modes.
        // The subsequent comparison starts with a warm destination.
        let check = #"""
        Dir.chdir(ARGV.fetch(0))
        branches = Integer(ARGV.fetch(1))
        abort unless Dir.children(".") == ["Code"]
        descend = lambda do |dir, count|
          abort unless File.lstat(dir).directory? && Dir.children(dir).size == count
        end
        descend.call("Code", branches)
        branches.times do |d|
          descend.call("Code/p#{d}", 10)
          10.times do |g|
            parent = "Code/p#{d}/g#{g}"
            descend.call(parent, 1000)
            1000.times do |n|
              file = "#{parent}/f#{n}"
              s = File.lstat(file)
              abort file unless s.file? && s.nlink == 1 && File.binread(file, 7) == "Hello\n"
            end
          end
        end
        puts "checked"
        """#
        let checkStart = ContinuousClock.now
        let checked = try await peer.shell("/usr/bin/ruby --disable-gems -e \(shellQuote(check)) \(remote)/data \(branches)")
        XCTAssertEqual(checked.trimmingCharacters(in: .whitespacesAndNewlines), "checked")
        print("SCALE independent=\((ContinuousClock.now - checkStart) / .seconds(1))")
        let left = "Code/p\(branches == 100 ? 12 : 0)/g7/f1"
        let right = "Code/p\(branches == 100 ? 97 : 1)/g3/f8"
        for run in ["cold", "warm", "edit"] {
            if run == "edit" {
                try edit(source + "/" + left, "source change")
                _ = try await peer.shell("echo destination-change > \(remote)/data/\(right)")
            }
            let start = ContinuousClock.now
            let preview = try await plan.preview(thunderbolt: true, summaryOnly: true)
            let elapsed = (ContinuousClock.now - start) / .seconds(1)
            var usage = rusage()
            getrusage(RUSAGE_SELF, &usage)
            print("SCALE \(run) seconds=\(elapsed) changes=\(preview.summary.changes) peakBytes=\(usage.ru_maxrss)")
            let expected: Set<String> = run == "edit" ? [left, right] : []
            let parents = Set(expected.map { ($0 as NSString).deletingLastPathComponent })
            XCTAssertEqual(preview.summary.changes, expected.count + parents.count)
            var changed = Set<String>()
            var restored = Set<String>()
            let scanStart = ContinuousClock.now
            for offset in stride(from: 0, to: preview.summary.rows, by: 1024) {
                let page = try await preview.job.page(offset: offset, limit: 1024)
                changed.formUnion(page.filter { $0.action == "Replace" }.map(\.path))
                restored.formUnion(page.filter { $0.action == "Metadata" && $0.reason == "Directory" }.map(\.path))
            }
            XCTAssertEqual(changed, expected)
            XCTAssertEqual(restored, parents)
            let scanTime = (ContinuousClock.now - scanStart) / .seconds(1)
            let filterStart = ContinuousClock.now
            let first = try await preview.job.page(offset: 0, limit: WhiskReview.pageSize)
            let sheet = WhiskReview(job: preview.job, plan: plan, intent: .preview, verify: true,
                                    leftRevision: UUID(), rightRevision: UUID(), summary: preview.summary, firstPage: first)
            let replacements = try await sheet.filteredPage(action: "Replace", search: "", offset: 0)
            let metadata = try await sheet.filteredPage(action: "Metadata", search: "", offset: 0)
            let filterTime = (ContinuousClock.now - filterStart) / .seconds(1)
            XCTAssertNil(replacements.next)
            XCTAssertNil(metadata.next)
            XCTAssertEqual(Set(replacements.rows.map(\.path)), changed)
            XCTAssertEqual(Set(metadata.rows.map(\.path)), restored)
            print("SCALE \(run) scan=\(scanTime) filtered=\(filterTime)")
        }
    }
}
