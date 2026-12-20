import Foundation

/// Both rsync peers already perform a paired directory walk. Consume the
/// incremental merge once and retain only actionable rows and collision keys.
actor ComparisonRows {
    struct Result: Sendable {
        var changes = [FileChange]()
        var specials = [String]()
        var newDirectories = Set<String>()
        var summary = ComparisonIndex.Summary()
    }
    private var result = Result()
    private let allowed: Set<String>?
    private let selected: Set<String>?
    private var names: DestinationNames
    private var deleted = Set<String>()
    private var failure: Error?
    private var meter: ScanMeter?

    init(plan: SyncPlan, meter: ScanMeter?) {
        allowed = if case .recovery(let paths) = plan.scope { Set(paths) } else { nil }
        selected = if case .selection(let items) = plan.scope { Set(items) } else { nil }
        names = DestinationNames(directory: plan.destination)
        self.meter = meter
    }

    func consume(_ lines: [String]) async {
        guard failure == nil else { return }
        do {
            var last: String?
            for line in lines {
                try Task.checkCancellation()
                let change = try FileChange(line[...])
                let name = change.name
                if let allowed, name != ".", !allowed.contains(name) {
                    throw UserError("Recovery stopped because rsync included an unexpected path, “\(change.displayPath)”.")
                }
                if let selected, name != ".", !selected.contains(name.firstComponent) {
                    throw UserError("The preview included an unselected path, “\(change.displayPath)”. Refresh the folder.")
                }
                if change.kind == .delete, !deleted.insert(change.path).inserted { continue }
                try names.insert(name)
                last = change.displayPath
                if change.isSpecial { result.specials.append(name) }
                if change.unchanged {
                    result.summary.note(change)
                    continue
                }
                if change.kind == .add, change.isDirectory { result.newDirectories.insert(name) }
                result.changes.append(change)
            }
            if var current = meter {
                await current.add(lines.count, last: last)
                meter = current
            }
        } catch { failure = error }
    }

    func finish() async throws -> Result {
        if let failure { throw failure }
        if var current = meter { await current.add(0, last: nil, final: true) }
        return result
    }
}
