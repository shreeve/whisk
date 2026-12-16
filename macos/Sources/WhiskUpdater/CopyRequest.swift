import Foundation

struct Location {
    var remote = false
    var host = ""
    var path = ""
    var absolute = false

    func pathIssue(isSource: Bool) -> String? {
        guard !path.isEmpty else { return nil }
        if path.unicodeScalars.contains(where: CharacterSet.controlCharacters.contains) {
            return "Choose a path without control characters."
        }
        let parts = path.split(separator: "/")
        if parts.contains("..") { return "Enter a path without .. components." }
        if isSource && (parts.isEmpty || parts.last == ".") {
            return "Choose a specific file or folder."
        }
        guard remote else { return nil }
        if isSource && remotePath == "./" { return "Choose a file or folder inside Home." }
        if absolute && !path.hasPrefix("/") { return "Start an absolute path with /." }
        if !absolute && path.hasPrefix("/") { return "Remove the leading / for Home, or choose Absolute." }
        if !absolute && path.hasPrefix("~") && path != "~" && !path.hasPrefix("~/") {
            return "Use ~/ for the SSH account’s home folder."
        }
        if absolute && parts.allSatisfy({ $0 == "." }) { return "Choose a path below the filesystem root." }
        return nil
    }

    // The SSH helper starts in the account's home. Never expand ~ on this Mac.
    var remotePath: String {
        guard !absolute, !path.isEmpty else { return path }
        if path == "~" { return "./" }
        let relative = path.hasPrefix("~/") ? String(path.dropFirst(2).drop(while: { $0 == "/" })) : path
        return relative.isEmpty || relative == "." ? "./" : relative
    }

    var localPath: String {
        let expanded = (path as NSString).expandingTildeInPath
        return path.hasSuffix("/") && !expanded.hasSuffix("/") ? expanded + "/" : expanded
    }

    var displayPath: String {
        guard remote else { return localPath }
        if absolute { return path }
        return remotePath == "./" ? "~/" : "~/" + remotePath
    }

    var operand: String? {
        guard !path.isEmpty, pathIssue(isSource: false) == nil else { return nil }
        if remote {
            guard !host.isEmpty, !host.hasPrefix("-"),
                  host.allSatisfy({ $0.isLetter || $0.isNumber || "._@+-".contains($0) })
            else { return nil }
            return host + ":" + remotePath
        }
        return localPath.hasPrefix("/") ? localPath : nil
    }
}

struct CopyRequest {
    var source = Location()
    var destination = Location()
    var exclusions: [String] = []
    var unsafeLinks = false
    var arguments: [String]? {
        guard source.pathIssue(isSource: true) == nil, !(source.remote && destination.remote),
              let from = source.operand,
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
    var targetPath: String {
        let base = destination.displayPath
        return base.hasSuffix("/") ? base + (source.displayPath as NSString).lastPathComponent : base
    }
    var target: String {
        (destination.remote ? destination.host + ":" : "") + targetPath
    }

    // Check only local paths at review time. The receiver rechecks before publishing.
    var localIssue: String? {
        let files = FileManager.default
        if !source.remote {
            var path = source.localPath
            while path.last == "/" { path.removeLast() }
            let attributes = try? files.attributesOfItem(atPath: path)
            let type = attributes?[.type] as? FileAttributeType
            if type != .typeDirectory && (type != .typeRegular || source.path.hasSuffix("/")) {
                return "Choose an existing file or folder on this Mac."
            }
        }
        if !destination.remote {
            let parent = (targetPath as NSString).deletingLastPathComponent
            var directory: ObjCBool = false
            guard files.fileExists(atPath: parent, isDirectory: &directory), directory.boolValue else {
                return "Choose an existing destination folder on this Mac."
            }
            if (try? files.attributesOfItem(atPath: targetPath)) != nil {
                return "This destination already exists. Choose a different name or folder."
            }
        }
        return nil
    }
}
