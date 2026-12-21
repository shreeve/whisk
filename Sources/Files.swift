import Foundation

extension String {
    /// Keep each filename on one line and make direction overrides visible.
    /// Escaped text is for display only. All filesystem operations use raw names.
    var displayPath: String {
        // The common printable ASCII case is already unambiguous.
        if utf8.allSatisfy({ (32...126).contains($0) && $0 != 92 }) { return self }
        var result = ""
        for scalar in unicodeScalars {
            switch scalar {
            case "\\": result += "\\\\"
            case "\n": result += "\\n"
            case "\r": result += "\\r"
            case "\t": result += "\\t"
            default:
                if scalar.properties.isBidiControl || scalar.properties.generalCategory == .control
                    || scalar == "\u{2028}" || scalar == "\u{2029}" {
                    result += "\\u{\(String(scalar.value, radix: 16))}"
                } else {
                    result.unicodeScalars.append(scalar)
                }
            }
        }
        return result
    }
}

/// Compact decimal sizes and rates throughout PairSync. Round before
/// changing prefixes, and retain one more digit for live speeds.
enum Units {
    static let prefixes = ["", "k", "M", "G", "T", "P", "E"]

    static func scale(_ value: Double, unit: String = "B") -> String {
        guard value >= 0, value.isFinite else { return "—" }
        var slot = 0
        var divisor = 1.0
        while value / divisor >= 999.5 && slot + 1 < prefixes.count {
            slot += 1
            divisor *= 1000
        }
        let shown = value / divisor
        guard shown < 999.5 else { return "—" }
        let tenths = Int((value / (divisor / 10)).rounded())
        let digits = slot > 0 && tenths < (unit == "B/s" ? 1000 : 100)
            ? "\(tenths / 10).\(tenths % 10)" : String(Int(shown.rounded()))
        return digits + prefixes[slot] + unit
    }
}

extension Int64 {
    var formattedFileSize: String { Units.scale(Double(self)) }
    var exactFileSize: String { self == 1 ? "1 byte" : "\(formatted()) bytes" }
}

// MARK: - FileItem

/// An entry in a local or remote directory. `path` is absolute on the machine it lives on.
struct FileItem: Identifiable, Hashable, Sendable {
    let path: String
    let name: String
    /// Only local browsing follows symlinks to folders.
    let isDirectory: Bool
    /// Dot files, plus local files flagged hidden (like ~/Library).
    let isHidden: Bool
    let size: Int64
    let modified: Date?
    /// The exact Whisk listing version. Remote links and special files have no preview.
    var remoteVersion: String?

    var id: String { path }

    /// Folders first, then by name as Finder sorts them.
    static func displayOrder(_ a: FileItem, _ b: FileItem) -> Bool {
        if a.isDirectory != b.isDirectory { return a.isDirectory }
        return a.name.localizedStandardCompare(b.name) == .orderedAscending
    }
}

// MARK: - Local files

/// Lists a local directory, hidden entries included. Symlinks to folders count as folders.
func listLocal(_ dir: String) async throws -> [FileItem] {
    let keys: Set<URLResourceKey> = [.isDirectoryKey, .isSymbolicLinkKey, .isHiddenKey, .fileSizeKey, .contentModificationDateKey]
    let urls = try FileManager.default.contentsOfDirectory(at: URL(fileURLWithPath: dir, isDirectory: true),
                                                           includingPropertiesForKeys: Array(keys))
    return try urls.map { url in
        try Task.checkCancellation()
        let values = try url.resourceValues(forKeys: keys)
        let isDirectory = values.isSymbolicLink == true
            ? (try? url.resolvingSymlinksInPath().resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true
            : values.isDirectory == true
        return FileItem(path: dir.withSlash + url.lastPathComponent, name: url.lastPathComponent, isDirectory: isDirectory,
                        isHidden: values.isHidden == true, size: Int64(values.fileSize ?? 0),
                        modified: values.contentModificationDate)
    }.sorted(by: FileItem.displayOrder)
}
