import SwiftUI

extension UInt64 {
    var fileSize: String {
        ByteCountFormatter.string(fromByteCount: Int64(clamping: self), countStyle: .file)
    }
}

extension String {
    // Keep embedded line breaks, direction overrides, and literal escapes distinct in review.
    var displayPath: String {
        var text = ""
        for scalar in unicodeScalars {
            if scalar == "\\" {
                text += "\\\\"
            } else if CharacterSet.controlCharacters.contains(scalar) || CharacterSet.newlines.contains(scalar) {
                text += "\\u{\(String(scalar.value, radix: 16))}"
            } else {
                text.unicodeScalars.append(scalar)
            }
        }
        return text
    }
}

/// Read just the visible level. The engine owns all recursive walks and comparisons.
struct FolderItem: Identifiable {
    let id: Int
    let name: String
    let folder: Bool
    let link: Bool
    let size: UInt64?
    let modified: Date

    static func list(_ url: URL) async throws -> [FolderItem] {
        let fd = open(url.path, O_RDONLY | O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
        guard let dir = fdopendir(fd) else {
            let error = errno
            close(fd)
            throw POSIXError(POSIXErrorCode(rawValue: error) ?? .EIO)
        }
        defer { closedir(dir) }
        var rows: [FolderItem] = []
        while true {
            try Task.checkCancellation()
            errno = 0
            guard let entry = readdir(dir) else {
                if errno != 0 { throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO) }
                break
            }
            let name = withUnsafeBytes(of: entry.pointee.d_name) {
                String(bytes: $0.prefix(Int(entry.pointee.d_namlen)), encoding: .utf8)
            }
            guard let name else { throw CocoaError(.fileReadInapplicableStringEncoding) }
            if name == "." || name == ".." { continue }
            var info = stat()
            guard fstatat(fd, name, &info, AT_SYMLINK_NOFOLLOW) == 0 else {
                throw POSIXError(POSIXErrorCode(rawValue: errno) ?? .EIO)
            }
            let type = info.st_mode & S_IFMT
            rows.append(FolderItem(id: rows.count, name: name, folder: type == S_IFDIR, link: type == S_IFLNK,
                                   size: type == S_IFREG ? UInt64(clamping: info.st_size) : nil,
                                   modified: Date(timeIntervalSince1970: TimeInterval(info.st_mtimespec.tv_sec))))
        }
        return rows.sorted {
            if $0.folder != $1.folder { return $0.folder }
            return $0.name.localizedStandardCompare($1.name) == .orderedAscending
        }
    }
}

struct FolderPane: View {
    @Binding var root: URL?
    let left: Bool
    let source: Bool
    let refreshID: UUID
    @Environment(\.isEnabled) private var enabled
    @State private var targeted = false
    @State private var reload = UUID()
    @State private var rows: [FolderItem]?
    @State private var error: String?
    @State private var selection: Int?

    private struct Listing: Equatable {
        let root: URL?
        let reload: UUID
        let refresh: UUID
    }

    private var side: String { left ? "Left" : "Right" }
    private var role: String { source ? "Source" : "Destination" }

    var body: some View {
        VStack(spacing: 0) {
            header
            Divider()
            Group {
                if let error {
                    VStack(spacing: 12) {
                        Label(error, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
                        Button("Retry") { reload = UUID() }
                    }.padding()
                } else if root == nil {
                    VStack(spacing: 12) {
                        Image(nsImage: NSWorkspace.shared.icon(for: .folder)).resizable()
                            .frame(width: 72, height: 72).accessibilityHidden(true)
                        Text("Drop a folder here").font(.title3.weight(.medium))
                        Button("Choose Folder…", action: choose)
                            .accessibilityLabel("Choose \(side.lowercased()) folder")
                            .keyboardShortcut(left ? "1" : "2")
                    }
                } else if let rows {
                    if rows.isEmpty {
                        Text("Empty folder").foregroundStyle(.secondary)
                    } else {
                        table(rows)
                    }
                } else {
                    ProgressView("Reading folder…")
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            Divider()
            HStack {
                Text(rows.map { $0.count == 1 ? "1 item" : "\($0.count.formatted()) items" } ?? "—")
                Spacer()
                if let rows, !rows.isEmpty { Text("Includes hidden items") }
            }
            .font(.callout).foregroundStyle(.secondary).padding(.horizontal, 18).frame(height: 34)
        }
        .background(Color(nsColor: .textBackgroundColor))
        .overlay { if targeted && enabled { Rectangle().strokeBorder(Color.accentColor, lineWidth: 3) } }
        .accessibilityElement(children: .contain).accessibilityLabel("\(side) pane, \(role)")
        .dropDestination(for: URL.self) { urls, _ in
            guard enabled, urls.count == 1, let url = urls.first, url.isFileURL,
                  (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { return false }
            root = url
            return true
        } isTargeted: { targeted = $0 }
        .task(id: Listing(root: root, reload: reload, refresh: refreshID)) {
            error = nil
            selection = nil
            rows = nil
            guard let root else { return }
            do {
                let result = try await FolderItem.list(root)
                if !Task.isCancelled { rows = result }
            } catch {
                if !Task.isCancelled { self.error = error.localizedDescription }
            }
        }
    }

    private var header: some View {
        VStack(alignment: .leading, spacing: 10) {
            HStack(spacing: 10) {
                Image(nsImage: NSWorkspace.shared.icon(for: .folder)).resizable()
                    .frame(width: 38, height: 38).accessibilityHidden(true)
                VStack(alignment: .leading, spacing: 2) {
                    Text(source ? "From · This Mac" : "To · This Mac")
                        .font(.caption.weight(.semibold)).foregroundStyle(source ? Color.secondary : Color.accentColor)
                    Text(verbatim: root?.lastPathComponent.displayPath ?? role)
                        .font(.title2.weight(.semibold)).lineLimit(1).truncationMode(.middle)
                }
                Spacer()
                if let root {
                    Button { self.root = root.deletingLastPathComponent() } label: { Image(systemName: "arrow.up") }
                        .disabled(root.path == "/").help("Enclosing folder").accessibilityLabel("Enclosing folder")
                    Button(action: choose) { Image(systemName: "folder") }
                        .help("Choose folder…").accessibilityLabel("Choose \(side.lowercased()) folder")
                        .keyboardShortcut(left ? "1" : "2")
                    Button { reload = UUID() } label: { Image(systemName: "arrow.clockwise") }
                        .help("Refresh").accessibilityLabel("Refresh \(side.lowercased()) folder")
                }
            }
            HStack(spacing: 6) {
                Image(systemName: "desktopcomputer")
                Text(verbatim: root?.path.displayPath ?? "Choose a local folder")
                    .lineLimit(1).truncationMode(.middle).help(root?.path.displayPath ?? "")
            }.font(.callout).foregroundStyle(.secondary)
        }
        .padding(.horizontal, 18).frame(height: 90)
    }

    private func table(_ items: [FolderItem]) -> some View {
        Table(items, selection: $selection) {
            TableColumn("Name") { item in
                HStack {
                    Image(systemName: item.folder ? "folder.fill" : (item.link ? "link" : "doc"))
                        .foregroundStyle(item.folder ? Color.cyan : Color.secondary).frame(width: 18)
                    Text(verbatim: item.name.displayPath).lineLimit(1).truncationMode(.middle)
                }.help(item.name.displayPath)
            }
            TableColumn("Size") { item in
                Text(item.size?.fileSize ?? "—").foregroundStyle(.secondary)
            }.width(72)
            TableColumn("Modified") { item in
                Text(item.modified, format: .dateTime.month(.abbreviated).day().year()).foregroundStyle(.secondary)
            }.width(102)
        }
        .contextMenu(forSelectionType: Int.self) { ids in
            if let item = items.first(where: { ids.contains($0.id) }), item.folder {
                Button("Open Folder") { root = root?.appendingPathComponent(item.name, isDirectory: true) }
            }
        } primaryAction: { ids in
            if enabled, let item = items.first(where: { ids.contains($0.id) }), item.folder {
                root = root?.appendingPathComponent(item.name, isDirectory: true)
            }
        }
        .accessibilityLabel("\(side) folder contents")
        .accessibilityHint("Open a folder to navigate. Sync always includes the entire folder.")
    }

    private func choose() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = false
        panel.canCreateDirectories = true
        panel.directoryURL = root
        panel.prompt = "Choose \(role)"
        if panel.runModal() == .OK, let url = panel.url { root = url }
    }
}
