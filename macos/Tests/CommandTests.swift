import XCTest
@testable import PairSync

@MainActor
final class CommandTests: XCTestCase {
    func testCompactTransferUnits() {
        XCTAssertEqual(Units.scale(0), "0B")
        XCTAssertEqual(Units.scale(931_000_000), "931MB")
        XCTAssertEqual(Units.scale(93_000_000), "93MB")
        XCTAssertEqual(Units.scale(9_300_000), "9.3MB")
        XCTAssertEqual(Units.scale(900_000), "900kB")
        XCTAssertEqual(Units.scale(999_499), "999kB")
        XCTAssertEqual(Units.scale(999_500), "1.0MB")
        XCTAssertEqual(Units.scale(9_950_000), "10MB")
        XCTAssertEqual(Units.scale(13_200_000_000, unit: "B/s"), "13.2GB/s")
        XCTAssertEqual(Units.scale(Double(Int64.max)), "9.2EB")
        XCTAssertEqual(Units.scale(.infinity), "—")
    }

    func testLargePayloadHasExactReviewedAndPublishedBytes() async throws {
        let plan = try localPlan()
        let payload = Data(repeating: 0x3a, count: 2_800_000)
        try payload.write(to: URL(fileURLWithPath: plan.source.dir + "/movie.bin"))
        let reviewed = try await plan.preview()
        XCTAssertEqual(reviewed.summary.bytes, Int64(payload.count))
        let receipt = try await apply(reviewed)
        XCTAssertEqual(receipt.publishedBytes, Int64(payload.count))
        XCTAssertEqual(try Data(contentsOf: URL(fileURLWithPath: plan.destination.dir + "/movie.bin")), payload)
    }

    func testCapturesCarriageReturnsAndLiteralPaths() async throws {
        let script = #"printf 'folder\n\rfile\r\ncaf\303\251\n'"#
        let command = Command("/bin/sh", ["-c", script])
        let captured = try await command.run()
        XCTAssertEqual(captured.out, "folder\n\rfile\r\ncafé\n")
    }

    func testBothPipesAndUnterminatedUTF8() async throws {
        let script = #"""
        i=0
        while [ "$i" -lt 5000 ]; do
            echo "stdout containing several bytes $i"
            echo "stderr containing several bytes $i" >&2
            i=$((i+1))
        done
        printf 'caf\303'
        sleep 0.05
        printf '\251'
        """#
        let command = Command("/bin/sh", ["-c", script])
        let captured = try await command.run()
        XCTAssertEqual(captured.status, 0)
        XCTAssertTrue(captured.out.hasSuffix("café"))
        XCTAssertTrue(captured.err.hasSuffix("4999\n"))
        XCTAssertEqual(captured.out.split(separator: "\n").count, 5001)
        XCTAssertEqual(captured.err.split(separator: "\n").count, 5000)
    }

    func testOversizedBatchRetainsOnlyLogTail() {
        let log = TransferLog()
        log.append("prior line")
        log.append((0..<100_000).map { "error \($0)" }, isError: true)
        XCTAssertEqual(log.entries.count, 10_000)
        XCTAssertEqual(log.omitted, 90_001)
        XCTAssertEqual(log.entries.first?.message, "error 90000")
        XCTAssertEqual(log.entries.last?.message, "error 99999")
        XCTAssertTrue(log.entries.allSatisfy(\.isError))
        log.clear()
        XCTAssertTrue(log.entries.isEmpty)
        XCTAssertEqual(log.omitted, 0)
    }

    func testCancellationStopsTheChildAndWaitsForExit() async throws {
        let root = try temporaryDirectory()
        let pidFile = root + "/pid"
        let command = Command("/bin/sh", ["-c", #"echo $$ > "$1.tmp" && /bin/mv "$1.tmp" "$1" && exec /bin/sleep 15"#, "sh", pidFile])
        let task = Task { try await command.run() }
        defer { task.cancel() }
        try await waitFor { FileManager.default.fileExists(atPath: pidFile) }
        let pid = try XCTUnwrap(Int32(try String(contentsOfFile: pidFile, encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)))
        let start = ContinuousClock.now
        task.cancel()
        do {
            _ = try await task.value
            XCTFail("A cancelled child shouldn't succeed")
        } catch is CancellationError {}
        XCTAssertLessThan(start.duration(to: .now), .seconds(3))
        XCTAssertEqual(kill(pid, 0), -1)
        XCTAssertEqual(errno, ESRCH)
    }

    func testInvalidLaunchAndOversizedArgumentsAreErrors() async throws {
        for command in [Command("/missing-\(UUID())", []), Command("/bin/echo", Array(repeating: "a", count: 10_000))] {
            do {
                _ = try await command.run()
                XCTFail("Expected a launch error")
            } catch {
                XCTAssertFalse(error.localizedDescription.isEmpty)
            }
        }
        let result = try await Command("/bin/sh", ["-c", "echo failure >&2; exit 23"]).run()
        XCTAssertEqual(result.status, 23)
        XCTAssertEqual(result.failure, "failure")
    }

    func testCancelledApprovalPreservesPreviousFile() async throws {
        let plan = try localPlan()
        let destination = plan.destination.dir + "/large"
        try Data(repeating: 0x41, count: 2_000_000).write(to: URL(fileURLWithPath: plan.source.dir + "/large"))
        try write(destination, "original")
        let review = try await plan.preview()
        _ = try await review.approve()
        review.job.cancel()
        do {
            _ = try await review.job.execute(review.request, recovery: privateStore())
            XCTFail("A stopped transfer must report cancellation")
        } catch let failure as WhiskJob.Failure {
            XCTAssertTrue(failure.cancelled)
            XCTAssertTrue(failure.unpublished)
            XCTAssertEqual(failure.error, "job cancelled")
        }
        XCTAssertEqual(try String(contentsOfFile: destination, encoding: .utf8), "original")
        XCTAssertEqual(try FileManager.default.contentsOfDirectory(atPath: plan.destination.dir), ["large"])
    }

    func testEarlyExitWithLargeInput() async throws {
        let result = try await Command("/usr/bin/true", [], input: Data(repeating: 65, count: 1_500_000)).run()
        XCTAssertEqual(result.status, 0)
    }

    func testPrivateStandardInputPreservesLiteralNames() async throws {
        let contents = Data("./#name\0./line\nbreak\0".utf8)
        let copy = Command("/bin/cat", [], input: contents)
        let result = try await copy.run().output()
        XCTAssertEqual(Data(result.utf8), contents)
    }

    func testCancellationStopsAHelperHoldingThePipeAfterParentExit() async throws {
        let root = try temporaryDirectory()
        let script = #"sleep 12 & echo $$ > "$1"; sleep 0.1; exit 0"#
        let command = Command("/bin/sh", ["-c", script, "sh", root + "/pid"])
        let task = Task { try await command.run() }
        defer { task.cancel() }
        try await waitFor {
            guard let text = try? String(contentsOfFile: root + "/pid", encoding: .utf8),
                  let pid = Int32(text.trimmingCharacters(in: .whitespacesAndNewlines)) else { return false }
            return kill(pid, 0) == -1 && errno == ESRCH
        }
        let start = ContinuousClock.now
        task.cancel()
        do { _ = try await task.value; XCTFail("A cancelled command succeeded") } catch is CancellationError {}
        XCTAssertLessThan(start.duration(to: .now), .seconds(2))
    }

    func testCancellationEscalatesWhenChildIgnoresTermination() async throws {
        let root = try temporaryDirectory()
        let script = #"trap '' TERM; echo $$ > "$1.tmp" && /bin/mv "$1.tmp" "$1" && exec /bin/sleep 15"#
        let command = Command("/bin/sh", ["-c", script, "sh", root + "/pid"])
        let task = Task { try await command.run() }
        defer { task.cancel() }
        try await waitFor { FileManager.default.fileExists(atPath: root + "/pid") }
        let start = ContinuousClock.now
        task.cancel()
        do { _ = try await task.value; XCTFail("A cancelled command succeeded") } catch is CancellationError {}
        XCTAssertLessThan(start.duration(to: .now), .seconds(5))
    }

    func testRapidExitsAlwaysDeliverStatus() async throws {
        for _ in 0..<40 {
            async let first = Command("/usr/bin/true", []).run()
            async let second = Command("/usr/bin/false", []).run()
            let statuses = try await [first.status, second.status]
            XCTAssertEqual(statuses, [0, 1])
        }
    }
}

extension XCTestCase {
    @MainActor
    func waitFor(seconds: Int = 10, _ condition: @escaping @MainActor () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(seconds)
        while !condition() {
            guard ContinuousClock.now < deadline else { throw UserError("Timed out waiting for state change.") }
            try await Task.sleep(for: .milliseconds(10))
        }
    }
}
