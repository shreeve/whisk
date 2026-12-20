import Foundation

/// A selection has no implicit siblings. Only new regular files and folders can
/// bypass planning. The ordinary preview owns every other selected name.
struct QuickCopy: Sendable {
    enum Event: Sendable {
        case copying(WhiskTransfer.Sample)
        case checking
        case progress(ScanProgress)
        case applying(Int64, Int64)
        case rsync(RsyncProgress?, Int64?, String?)
        case fallback(String)
    }

    let files: Int
    let bytes: Int64
    let usedRsync: Bool
    let skippedItems: [SkippedItem]

    var engines: String { usedRsync ? "Whisk + rsync" : "Whisk" }

    private static let eligible = #"""
    fields.each_with_index do |name, i|
      s = File.lstat(name)
      puts i if s.directory? || (s.file? && s.nlink == 1 && s.mode & 07000 == 0 && s.blocks * 512 >= s.size)
    end
    """#

    static func run(_ plan: SyncPlan, store: RecoveryStore, whisk: String?, copyOnly: Bool = false, deep: Bool = false,
                    willPublish: @Sendable () async throws -> Void,
                    report: @escaping @Sendable (Event) async -> Void) async throws -> QuickCopy? {
        guard case .selection(let names) = plan.scope,
              let host = plan.source.host ?? plan.destination.host else { return nil }
        if let reason = host.accelerationBlocker {
            await report(.fallback(reason))
            return nil
        }
        guard let engine = await WhiskTransfer.available(whisk, host: host, notice: {
            await report(.fallback($0))
        }) else { return nil }
        try requireRsync()
        try store.checkPlacement(plan)
        let folders = try await plan.validateFolders()
        let stage = ParallelStage(plan: plan, folders: folders, journal: store.journal(for: plan.destination))
        let occupied = try await plan.destination.existingPaths(names)
        let missing = names.filter { !occupied.contains($0) }
        guard !missing.isEmpty, !copyOnly || occupied.isEmpty else {
            await report(.fallback("Selected names already exist at the destination."))
            return nil
        }
        let indices = try await stage.command(plan.source, eligible, missing).run().output()
        let roots = try indices.split(separator: "\n").map { value -> String in
            guard let i = Int(value), missing.indices.contains(i) else { throw RecoveryStore.invalid }
            return missing[i]
        }
        guard !roots.isEmpty, !copyOnly || roots.count == names.count else {
            await report(.fallback("Selection includes sparse, linked, or special files."))
            return nil
        }
        let selected = Set(roots)
        var namesCheck = DestinationNames(directory: plan.destination)
        for name in names { try namesCheck.insert(name) }
        let remaining = names.filter { !selected.contains($0) }
        let other = remaining.isEmpty ? nil : try SyncPlan(from: plan.source, to: plan.destination, mode: plan.mode,
            scope: .selection(remaining), direction: plan.direction, checksum: plan.checksum, sparseFiles: plan.sparseFiles)
        let lock = try store.lockForTransfer(plan)
        defer { withExtendedLifetime(lock) {} }
        try await stage.retireInterruptedCopy()
        let token = "tree-" + UUID().uuidString
        let staged = SyncEndpoint(host: plan.destination.host, dir: stage.root + "/" + token)
        let sourceIDs = try await FileVersions(roots, at: plan.source)
        try stage.record()
        var canFallBack = true
        do {
            let parent = try await stage.command(plan.destination, ParallelStage.create, [token, "0", "whisk"]).run().output()
            async let comparison = other?.preview()
            await report(.copying(.init(bytes: 0)))
            let receipt = try await engine.copySelection(roots, source: plan.source, target: staged) {
                await report(.copying($0))
            }
            await report(.checking)
            let rest = try await comparison
            if let rest {
                guard rest.folders == folders else { throw RecoveryStore.invalid }
                if rest.hasDestructiveChanges {
                    try await stage.discard()
                    await report(.fallback("Review required for existing items."))
                    return nil
                }
            }
            let summary = try await stage.summarize(token, parent: parent, roots: roots, receipt: receipt) {
                await report(.progress($0))
            }
            canFallBack = false
            if deep {
                try await verify(plan, roots: roots, staged: staged, receipt: receipt, repeatedBytes: summary.seal.repeatedBytes,
                                 meter: ScanMeter("Comparing checksums", total: receipt.entries - 1 + receipt.skipped.count) {
                    await report(.progress($0))
                })
            }
            let paths = RecoveryPaths(additions: selected, alongside: rest?.paths)
            var saved = try await store.capture(plan, folders: folders, paths: paths, preview: rest)
            saved.copiedTrees = summary.trees
            try await store.verifyArchive(saved)
            let command: Command?
            if let rest, !rest.changes.isEmpty { command = try await rest.verifiedCommand() }
            else { command = nil }
            guard try await plan.validateFolders() == folders else {
                throw UserError("A selected folder changed. Preview again.")
            }
            let current = try await FileVersions(roots, at: plan.source)
            try sourceIDs.requireMatch(current, paths: roots, side: "Source", at: plan.source)
            try await plan.destination.requireVacant(roots)
            try Task.checkCancellation()
            try await willPublish()
            let batch = ParallelStage.StagedBatch(names: roots, token: token, seal: summary.seal.digest, named: true)
            await report(.checking)
            let publishing = ScanMeter("Publishing items", total: receipt.entries - 1, report: { await report(.progress($0)) })
            try await stage.publish([], directories: [], batch: batch, meter: publishing) {
                try folders.checkLocalFolders(of: plan)
                try store.begin(undoing: nil)
            }
            try await stage.discard()
            if let command, let rest {
                let sum = receipt.bytes.addingReportingOverflow(rest.transferBytes)
                let total = sum.overflow ? Int64.max : sum.partialValue
                await report(.applying(receipt.bytes, total))
                _ = try await command.readRows { lines in
                    let sample = lines.reversed().lazy.compactMap(RsyncProgress.init).first
                    let item = lines.reversed().first(where: { $0.hasPrefix("PS|") }).flatMap {
                        try? FileChange($0[...]).displayPath
                    }
                    let bytes = sample.map { receipt.bytes + min($0.bytes, total - receipt.bytes) }
                    await report(.rsync(sample, bytes, item))
                }.output()
                await report(.checking)
            }
            let stamp = try await store.fingerprint(paths.after, at: plan.destination)
            if let rest, !rest.changes.isEmpty {
                let check = try SyncPlan(from: plan.source, to: plan.destination, mode: .mirror,
                                         scope: .recovery(rest.paths.all), checksum: deep, sparseFiles: plan.sparseFiles)
                let result = try await check.preview(meter: ScanMeter(deep ? "Comparing checksums" : "Checking metadata",
                                                                    total: rest.paths.after.count) { await report(.progress($0)) })
                guard result.folders == folders, result.changes.allSatisfy({ $0.name == "." }),
                      try await store.fingerprint(paths.after, at: plan.destination) == stamp else {
                    throw UserError("Destination changed during verification.")
                }
            }
            try await store.complete(saved, stamp: stamp)
            return QuickCopy(files: summary.files + (rest?.transferFiles ?? 0),
                             bytes: receipt.bytes + (rest?.transferBytes ?? 0), usedRsync: command != nil,
                             skippedItems: (receipt.skipped + (rest?.skippedItems ?? [])).sorted { $0.path < $1.path })
        } catch {
            if stage.recorded { try await stage.discard() }
            try Task.checkCancellation()
            guard canFallBack, try await plan.destination.existingPaths(roots).isEmpty else { throw error }
            await report(.fallback(error.localizedDescription))
            return nil
        }
    }

    // Optional independent content comparison before publication.
    private static func verify(_ plan: SyncPlan, roots: [String], staged: SyncEndpoint,
                               receipt: WhiskTransfer.Receipt, repeatedBytes: Int64, meter: ScanMeter) async throws {
        let check = try SyncPlan(from: plan.source, to: staged, mode: .mirror, scope: .selection(roots),
                                 checksum: true, sparseFiles: plan.sparseFiles)
        let folders = try await check.validateFolders()
        let output = try await check.command(dryRun: true, folders: folders).captured(meter: meter).output()
        let allowed = Set(roots)
        var paths = Set<String>()
        var missingSpecials = [String]()
        var names = DestinationNames(directory: plan.destination)
        var bytes: Int64 = 0
        for line in output.split(separator: "\n") {
            try Task.checkCancellation()
            let entry = try FileChange(line)
            if entry.isSpecial, entry.kind == .add, allowed.contains(entry.name.firstComponent) {
                missingSpecials.append(entry.name)
                continue
            }
            guard entry.unchanged, allowed.contains(entry.name.firstComponent), paths.insert(entry.name).inserted else {
                throw UserError("Staged copy differs at \(entry.displayPath) (\(entry.flags)).")
            }
            try names.insert(entry.name)
            if !entry.isLink && !entry.isDirectory {
                bytes += entry.size
            }
        }
        // rsync lists every name. Whisk sends the contents of linked files once.
        // Only a confirmed special entry may be missing from the private copy.
        let skipped = try await plan.source.specialItems(missingSpecials)
        guard skipped == receipt.skipped, allowed.isSubset(of: paths),
              paths.count + 1 == receipt.entries, bytes - repeatedBytes == receipt.bytes else {
            throw UserError("Whisk and rsync reported different contents.")
        }
    }
}

extension ParallelStage {
    struct Summary {
        let seal: TreeSeal
        let trees: CopiedTrees
        let files: Int
    }

    func summarize(_ token: String, parent: String, roots: [String], receipt: WhiskTransfer.Receipt,
                   progress: @escaping ScanProgress.Report) async throws -> Summary {
        let program = Self.treeChecks + "\n" + Self.summarizeTree
        let meter = ScanMeter("Checking staged items", total: receipt.entries - 1, report: progress)
        let output = try await command(target, program, [token, parent] + roots).captured(meter: meter)
        let result = try output.treeOutput(at: target)
        let invalid = UserError("Whisk’s receipt does not match the staged items.")
        guard let last = result.split(separator: "\n").last else { throw invalid }
        let fields = last.split(separator: ":")
        guard fields.count == 6, fields[2].count == 64, fields[2].allSatisfy(\.isHexDigit),
              let count = Int(fields[3]), count == receipt.entries - 1, count >= roots.count,
              let files = Int(fields[4]), (0...count).contains(files),
              let bytes = Int64(fields[5]), bytes >= 0 else { throw invalid }
        let seal = try TreeSeal(fields[0] + ":" + fields[1])
        let allowed = Set(roots)
        guard bytes - seal.repeatedBytes == receipt.bytes,
              receipt.skipped.allSatisfy({ allowed.contains($0.path.firstComponent) }) else { throw invalid }
        return Summary(seal: seal, trees: CopiedTrees(roots: roots, digest: String(fields[2])), files: files)
    }
}
