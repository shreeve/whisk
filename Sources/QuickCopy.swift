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

    // The sender reads a live tree. Adding/removing a child changes the
    // directory's size and times without changing the selected folder.
    private static let eligible = #"""
    fields.each do |name|
      s = File.lstat(name)
      if s.directory?
        puts [identity(s), s.mode, s.uid, s.gid].join(":")
      elsif s.file? && s.nlink == 1 && s.mode & 07000 == 0 && s.blocks * 512 >= s.size
        puts stamp(s)
      else
        puts "-"
      end
    end
    """#

    private static func stamps(_ names: [String], stage: ParallelStage) async throws -> [Substring] {
        let rows = try await stage.command(stage.source, eligible, names).run().output().split(separator: "\n")
        guard rows.count == names.count else { throw RecoveryStore.invalid }
        return rows
    }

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
        let before = try await stamps(missing, stage: stage)
        let candidates = zip(missing, before).filter { $1 != "-" }
        let roots = candidates.map(\.0)
        func checkSource() async throws {
            let current = try await stamps(roots, stage: stage)
            for (i, candidate) in candidates.enumerated() where current[i] != candidate.1 {
                throw UserError("Source item changed: \(candidate.0.displayPath) (\(plan.source.machine.displayPath)). Preview again.")
            }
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
            guard let seal = receipt.seal, seal.utf8.count == 64, seal.allSatisfy(\.isHexDigit),
                  receipt.entries > roots.count,
                  receipt.skipped.allSatisfy({ selected.contains($0.path.firstComponent) }) else {
                throw UserError("Invalid Whisk staging receipt.")
            }
            canFallBack = false
            var logicalBytes: Int64?
            if deep {
                logicalBytes = try await verify(plan, roots: roots, staged: staged, receipt: receipt,
                    meter: ScanMeter("Comparing checksums", total: receipt.entries - 1 + receipt.skipped.count) {
                        await report(.progress($0))
                    })
            }
            let paths = RecoveryPaths(additions: selected, alongside: rest?.paths)
            var saved = try await store.capture(plan, folders: folders, paths: paths, preview: rest)
            try await store.verifyArchive(saved)
            if let rest, !rest.changes.isEmpty { try await rest.validateApprovedPaths() }
            guard try await plan.validateFolders() == folders else {
                throw UserError("A selected folder changed. Preview again.")
            }
            try await checkSource()
            try await plan.destination.requireVacant(roots)
            try Task.checkCancellation()
            try await willPublish()
            let check = ParallelStage.ReceiverCheck(parent: parent, helper: plan.destination.host == nil ? engine.executable : "",
                                                    entries: receipt.entries, bytes: receipt.bytes, logicalBytes: logicalBytes)
            let batch = ParallelStage.StagedBatch(names: roots, token: token, seal: seal, named: true, receiver: check)
            await report(.checking)
            let publishing = ScanMeter("Checking staged items", total: receipt.entries - 1, report: { await report(.progress($0)) })
            let output = try await stage.publish([], directories: [], batch: batch, meter: publishing) {
                try folders.checkLocalFolders(of: plan)
                try store.begin(undoing: nil)
            }
            let summary = output.split(separator: "\n").last?.split(separator: ":")
            guard let summary, summary.count == 3, let files = Int(summary[0]), (0..<receipt.entries).contains(files),
                  summary[1].count == 64, summary[1].allSatisfy(\.isHexDigit) else { throw RecoveryStore.invalid }
            saved.copiedTrees = CopiedTrees(roots: roots, digest: String(summary[1]))
            try await stage.discard()
            if let rest, !rest.changes.isEmpty {
                let sum = receipt.bytes.addingReportingOverflow(rest.transferBytes)
                let total = sum.overflow ? Int64.max : sum.partialValue
                await report(.applying(receipt.bytes, total))
                // An existing sibling may have changed while the receiver
                // checked the new trees. Validate again just before writing.
                let command = try await rest.verifiedCommand()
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
            // The final fingerprint must not adopt edits made after the
            // exclusive moves, particularly during a long companion rsync.
            _ = try await stage.command(plan.destination, ParallelStage.checkPublishedRoots,
                                        [String(summary[2])] + roots).run().output()
            try await store.complete(saved, stamp: stamp)
            return QuickCopy(files: files + (rest?.transferFiles ?? 0),
                             bytes: receipt.bytes + (rest?.transferBytes ?? 0), usedRsync: rest?.changes.isEmpty == false,
                             skippedItems: (receipt.skipped + (rest?.skippedItems ?? [])).sorted { $0.path < $1.path })
        } catch {
            if stage.recorded { try await stage.discard() }
            try Task.checkCancellation()
            guard canFallBack, try await plan.destination.existingPaths(roots).isEmpty else { throw error }
            try await checkSource()
            await report(.fallback(error.localizedDescription))
            return nil
        }
    }

    // Optional independent content comparison before publication.
    private static func verify(_ plan: SyncPlan, roots: [String], staged: SyncEndpoint,
                               receipt: WhiskTransfer.Receipt, meter: ScanMeter) async throws -> Int64 {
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
              paths.count + 1 == receipt.entries else {
            throw UserError("Whisk and rsync reported different contents.")
        }
        // Publication checks this total against every name, including aliases.
        return bytes
    }
}
