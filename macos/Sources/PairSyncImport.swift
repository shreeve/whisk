import Foundation

/// Whisk's Mac app began as PairSync, under a different bundle identifier.
/// Bring its settings and unresolved jobs across once. Only read from
/// PairSync's preferences, so an installed copy keeps working unchanged.
enum PairSyncImport {
    static let domain = "com.pairsync.app"
    static let marker = "importedPairSync"
    // Leave out confirmNewCopies, because Whisk copies new items without asking,
    // and lastWhiskJob, which only remembers the most recent job to inspect.
    static let settings = ["appTheme", "browserSize", "checksum", "keepSelection", "preferThunderbolt", "showHidden",
                           "showKeyboardFocus", "showLog", "useWhisk", "verifyContents"]
    static let jobs = "outstandingWhiskJobs"

    /// Test bundles use their own identifiers and must not see real settings.
    static func runIfNeeded() {
        guard Bundle.main.bundleIdentifier == "com.github.shreeve.whisk" else { return }
        run(from: UserDefaults.standard.persistentDomain(forName: domain) ?? [:], into: .standard)
    }

    static func run(from old: [String: Any], into defaults: UserDefaults) {
        guard !defaults.bool(forKey: marker) else { return }
        for key in settings where defaults.object(forKey: key) == nil {
            if let value = old[key] { defaults.set(value, forKey: key) }
        }
        let current = records(defaults.array(forKey: jobs))
        let added = records(old[jobs]).filter { job in !current.contains { $0.id == job.id } }
        if !added.isEmpty { defaults.set((current + added).map(\.saved), forKey: jobs) }
        defaults.set(true, forKey: marker)
    }

    private static func records(_ value: Any?) -> [WhiskRecord] {
        (value as? [Any] ?? []).compactMap { ($0 as? [String: String]).flatMap(WhiskRecord.init(saved:)) }
    }
}
