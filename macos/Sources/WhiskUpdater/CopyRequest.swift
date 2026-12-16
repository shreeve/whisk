import Foundation

struct Location {
    var remote = false
    var host = ""
    var path = ""
    var operand: String? {
        guard !path.isEmpty else { return nil }
        if remote {
            guard !host.isEmpty, !host.hasPrefix("-"),
                  host.allSatisfy({ $0.isLetter || $0.isNumber || "._@+-".contains($0) })
            else { return nil }
            return host + ":" + path
        }
        let expanded = (path as NSString).expandingTildeInPath
        return expanded.hasPrefix("/") ? expanded : nil
    }
}

struct CopyRequest {
    var source = Location()
    var destination = Location()
    var exclusions: [String] = []
    var unsafeLinks = false
    var arguments: [String]? {
        guard !(source.remote && destination.remote), let from = source.operand,
              let to = destination.operand, from != to,
              exclusions.allSatisfy(Self.validName) else { return nil }
        return exclusions.flatMap { ["--exclude", $0] }
            + (unsafeLinks ? ["--unsafe-links"] : []) + ["--", from, to]
    }
    static func validName(_ value: String) -> Bool {
        !value.isEmpty && value != "." && value != ".." && !value.contains("/")
    }
    var command: String? {
        guard let arguments else { return nil }
        return (["whisk"] + arguments.map { s in
            if s.allSatisfy({ $0.isLetter || $0.isNumber || "/._@:+-".contains($0) }) { return s }
            return "'" + s.replacingOccurrences(of: "'", with: "'\\''") + "'"
        }).joined(separator: " ")
    }
    var target: String {
        let path = destination.path + (destination.path.hasSuffix("/") ? (source.path as NSString).lastPathComponent : "")
        return (destination.remote ? destination.host + ":" : "") + path
    }
}
