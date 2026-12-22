import XCTest
@testable import PairSync

/// Drive the production ABI with disposable paths. No test implementation of
/// comparison, staging, publication, or recovery.
struct NativeReview {
    let target: SyncEndpoint
    let job: WhiskJob
    let request: WhiskRequest
    let summary: WhiskSummary
    let rows: [WhiskRow]
    var changes: [WhiskRow] { rows.filter { ["Add", "Replace", "Metadata", "Delete"].contains($0.action) } }
    var deletions: Int { summary.deletions }

    func approve() async throws -> String {
        try await job.approve(request, consent: WhiskConsent(quiescent: true, deletions: summary.deletions,
                                                            confirmEmpty: summary.requiresEmptyConfirmation))
    }
}

extension SyncPlan {
    func preview(intent: SyncIntent = .preview, thunderbolt: Bool = false, summaryOnly: Bool = false,
                 verify: Bool = true, streamCopy: Bool = false) async throws -> NativeReview {
        let env = ProcessInfo.processInfo.environment
        let helper = env["PAIRSYNC_TEST_ENGINE"] ?? env["PAIRSYNC_TEST_WHISK"] ?? WhiskJob.installed
        let request = try WhiskRequest(self, intent: intent, verify: verify, left: UUID(), right: UUID(),
                                       helper: helper, thunderbolt: thunderbolt, streamCopy: streamCopy)
        let job = try WhiskJob()
        let summary = try await job.compare(request)
        if summaryOnly { return NativeReview(target: destination, job: job, request: request, summary: summary, rows: []) }
        var rows = [WhiskRow]()
        for offset in stride(from: 0, to: summary.rows, by: WhiskReview.pageSize) {
            let batch = try await job.page(offset: offset, limit: WhiskReview.pageSize)
            XCTAssertEqual(batch.count, min(WhiskReview.pageSize, summary.rows - offset))
            rows += batch
        }
        return NativeReview(target: destination, job: job, request: request, summary: summary, rows: rows)
    }
}

@MainActor
extension XCTestCase {
    func localPlan(mode: SyncMode = .update) throws -> SyncPlan {
        let base = try temporaryDirectory()
        try createFolder(base + "/source")
        try createFolder(base + "/target")
        return try SyncPlan(from: .init(dir: base + "/source"), to: .init(dir: base + "/target"),
                            mode: mode, scope: .folder)
    }

    func privateStore() throws -> String {
        let store = RecoveryStore(root: URL(fileURLWithPath: try temporaryDirectory() + "/private"))
        return whiskRoot(try store.openFolder().path)
    }

    @discardableResult
    func apply(_ review: NativeReview, recovery: String? = nil,
               received: () -> Void = {},
               file: StaticString = #filePath, line: UInt = #line) async throws -> WhiskReceipt {
        if review.request.remote?.direction == "push", recovery == nil {
            guard ProcessInfo.processInfo.environment["PAIRSYNC_TEST_HOST"] != nil,
                  review.request.remote?.host == "127.0.0.1" else {
                throw UserError("A peer test needs isolated receiver storage.")
            }
        }
        let storage = try recovery ?? privateStore()
        let id = try await review.approve()
        let receipt = try await review.job.execute(review.request, recovery: storage)
        received()
        XCTAssertTrue(receipt.complete, file: file, line: line)
        XCTAssertEqual(receipt.published, receipt.planned, file: file, line: line)
        XCTAssertEqual(receipt.publishedBytes, receipt.bytes, file: file, line: line)
        XCTAssertEqual(receipt.uncertain, 0, file: file, line: line)
        let inspected = try await WhiskJob().inspect(review.target, recovery: storage, id: id,
                                                     helper: review.request.remote?.helper ?? WhiskJob.installed)
        XCTAssertEqual(inspected, receipt, file: file, line: line)
        return receipt
    }

    func assertStale(_ review: NativeReview, approved: Bool = false, recovery: String? = nil,
                     file: StaticString = #filePath, line: UInt = #line) async {
        var executing = false
        do {
            if !approved { _ = try await review.approve() }
            executing = true
            _ = try await review.job.execute(review.request, recovery: recovery ?? privateStore())
            XCTFail("A changed item escaped review", file: file, line: line)
        } catch {
            XCTAssertTrue(executing ? error is WhiskJob.Failure : error is UserError,
                          error.localizedDescription, file: file, line: line)
            XCTAssertTrue(error.localizedDescription.hasPrefix("Whisk: "),
                          error.localizedDescription, file: file, line: line)
        }
    }
}
