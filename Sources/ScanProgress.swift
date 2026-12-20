import Foundation

/// Counts belong to a single pass. A discovery pass has no denominator.
struct ScanProgress: Sendable {
    typealias Report = @Sendable (ScanProgress) async -> Void
    let phase: String
    let count: Int
    let total: Int?
    let path: String?
    let elapsed: Double
    var fraction: Double? {
        guard let total, total > 0, count <= total else { return nil }
        return Double(count) / Double(total)
    }
    var label: String {
        var text = Units.scale(Double(count), unit: "")
        if let total, let fraction {
            text += " of " + Units.scale(Double(total), unit: "") + " items  ·  \(Int(fraction * 100))%"
        } else { text += " items" }
        if elapsed >= 0.5, count > 0 {
            let rate = Double(count) / elapsed
            text += "  ·  " + Units.scale(rate, unit: "/s")
            if elapsed >= 3, let total, total > count {
                let left = ceil(Double(total - count) / rate)
                if left < 86400 { text += String(format: "  ·  ~%d:%02d left", Int(left)/60, Int(left)%60) }
            }
        }
        return text
    }
}

/// Count on the pipe reader. Decode only the sampled name, never send each row to SwiftUI.
struct ScanMeter: Sendable {
    let phase: String
    let total: Int?
    let report: ScanProgress.Report
    private let start = ContinuousClock.now
    private var next = ContinuousClock.now
    private var count = 0

    init(_ phase: String, total: Int? = nil, report: @escaping ScanProgress.Report) {
        self.phase = phase
        self.total = total
        self.report = report
    }

    mutating func observe(_ rows: [Data.SubSequence]) async {
        if let last = rows.last, last.starts(with: "progress:".utf8) {
            let fields = last.split(separator: 58, maxSplits: 2)
            guard fields.count == 3, let n = Int(String(decoding: fields[1], as: UTF8.self)), n >= count else { return }
            await add(n - count, last: String(decoding: fields[2].dropFirst().dropLast(), as: UTF8.self).displayPath)
        } else if rows.first?.starts(with: "PS|".utf8) == true || rows.first?.starts(with: "*deleting".utf8) == true {
            await add(rows.count, last: rows.last.flatMap { try? FileChange(String(decoding: $0, as: UTF8.self)[...]).displayPath })
        }
    }

    mutating func add(_ n: Int, last: @autoclosure () -> String?, final: Bool = false) async {
        count += n
        let now = ContinuousClock.now
        guard final || now >= next else { return }
        next = now + .milliseconds(500)
        await report(ScanProgress(phase: phase, count: count, total: total, path: last(),
                                  elapsed: (now - start) / .seconds(1)))
    }
}
