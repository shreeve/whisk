import Quartz
import SwiftUI

/// Quick Look only gets a regular file. Never open an app, follow a link
/// supplied by a peer, or start a sync to inspect a single item.
struct FilePreview: Identifiable, Sendable {
    let id = UUID()
    let item: FileItem
    let side: Side
    let endpoint: SyncEndpoint

    var needsConsent: Bool { endpoint.host != nil && item.size > 25_000_000 }

    func load(allowLargeDownload: Bool = false) async throws -> PreviewFile {
        try Task.checkCancellation()
        guard !item.isDirectory, item.name.isItemName, item.size >= 0, endpoint.dir.isAbsoluteFolder,
              item.path.utf8.elementsEqual((endpoint.dir.withSlash + item.name).utf8) else {
            throw UserError("Select a file in the current folder.")
        }
        guard let host = endpoint.host else {
            let url = URL(fileURLWithPath: item.path, isDirectory: false)
            guard Self.regularFile(url), FileManager.default.isReadableFile(atPath: item.path) else {
                throw UserError("Quick Look needs a readable file. Refresh the folder and try again.")
            }
            return PreviewFile(url: url)
        }
        guard !needsConsent || allowLargeDownload else {
            throw UserError("Confirm the download before previewing this file.")
        }
        guard let version = item.remoteVersion else {
            throw UserError("Quick Look needs a regular file. Refresh the folder and try again.")
        }
        let temp = FileManager.default.temporaryDirectory
        if let free = try temp.resourceValues(forKeys: [.volumeAvailableCapacityForImportantUsageKey])
            .volumeAvailableCapacityForImportantUsage, item.size > free {
            throw UserError("There isn’t enough free space on this Mac to preview this file.")
        }
        let dir = temp.appendingPathComponent("Whisk-Preview-\(UUID())", isDirectory: true)
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: false,
                                                attributes: [.posixPermissions: 0o700])
        let file = PreviewFile(url: dir.appendingPathComponent(item.name, isDirectory: false), temporaryFolder: dir)
        do {
            try await host.preview(item, version: version, in: endpoint.dir, output: dir.path,
                                   allowLarge: allowLargeDownload)
            var info = stat()
            guard lstat(file.url.path, &info) == 0, info.st_mode == S_IFREG | 0o400,
                  info.st_nlink == 1, info.st_size == item.size else {
                throw UserError("The preview file changed. Refresh the folder and try again.")
            }
            try Task.checkCancellation()
            return file
        } catch {
            file.discardTemporaryCopy()
            throw error
        }
    }

    private static func regularFile(_ url: URL) -> Bool {
        var info = stat()
        return lstat(url.path, &info) == 0 && (info.st_mode & S_IFMT) == S_IFREG
    }
}

/// SwiftUI may keep a dismissed sheet alive. Remove the download on close,
/// with deinit as a fallback for cancellation and failed loads.
final class PreviewFile: Sendable {
    let url: URL
    private let temporaryFolder: URL?

    fileprivate init(url: URL, temporaryFolder: URL? = nil) {
        self.url = url
        self.temporaryFolder = temporaryFolder
    }

    func discardTemporaryCopy() {
        if let temporaryFolder { try? FileManager.default.removeItem(at: temporaryFolder) }
    }

    deinit { discardTemporaryCopy() }
}

struct FilePreviewSheet: View {
    @Environment(\.dismiss) private var dismiss
    let request: FilePreview
    @State private var confirmed = false
    @State private var file: PreviewFile?
    @State private var failure: String?

    private var asking: Bool { request.needsConsent && !confirmed }

    private var info: String {
        "\(request.item.size.formattedFileSize)  ·  \(request.endpoint.host?.name.displayPath ?? "This Mac")"
    }

    var body: some View {
        Group {
            if asking {
                downloadPrompt
            } else {
                preview
            }
        }
        .foregroundStyle(Ink.text)
        .background(Ink.canvas)
        .onExitCommand(perform: close)
        .task(id: confirmed) {
            guard !asking else { return }
            do {
                let result = try await request.load(allowLargeDownload: confirmed)
                try Task.checkCancellation()
                file = result
            } catch is CancellationError {
                return
            } catch {
                failure = error.localizedDescription
            }
        }
        .onDisappear { file?.discardTemporaryCopy() }
    }

    private var downloadPrompt: some View {
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 16) {
                    SheetIcon(symbol: "square.and.arrow.down", tone: .neutral)
                    VStack(alignment: .leading, spacing: 6) {
                        Text("Download for Quick Look?")
                            .font(.system(size: 20, weight: .semibold))
                            .accessibilityAddTraits(.isHeader)
                        Text("\(request.item.name.displayPath)  ·  \(info)")
                            .foregroundStyle(Ink.secondary)
                            .lineLimit(2).truncationMode(.middle)
                            .help(request.item.size.exactFileSize)
                            .accessibilityIdentifier("quicklook.name")
                    }
                }
                Hairline()
                Text("Download a temporary copy of this remote file? Whisk removes the copy when Quick Look closes.")
                    .font(.system(size: 14)).fixedSize(horizontal: false, vertical: true)
            }
            .padding(27)
            SheetFooter {
                Spacer()
                Button("Cancel", action: close)
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("quicklook.close")
                    .buttonStyle(ActionStyle(.secondary))
                Button("Download") { confirmed = true }
                    .accessibilityIdentifier("quicklook.download")
                    .buttonStyle(ActionStyle())
            }
        }
        .frame(width: 524)
    }

    private var preview: some View {
        VStack(spacing: 0) {
            HStack(spacing: 14) {
                FileIcon(fileName: request.item.name, size: 34)
                VStack(alignment: .leading, spacing: 4) {
                    Text(request.item.name.displayPath)
                        .font(.system(size: 15, weight: .semibold))
                        .lineLimit(1)
                        .truncationMode(.middle)
                        .help(request.item.path.displayPath)
                        .accessibilityIdentifier("quicklook.name")
                    Text(info).foregroundStyle(Ink.secondary).lineLimit(1).truncationMode(.middle)
                        .help(request.item.size.exactFileSize)
                }
                Spacer()
                Button(file != nil || failure != nil ? "Done" : "Cancel", action: close)
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier("quicklook.close")
                    .buttonStyle(ActionStyle(.secondary, height: 32))
            }
            .padding(.horizontal, 20)
            .frame(height: 68)
            .background(ChromeBar())
            Hairline()
            if let failure {
                ContentUnavailableView("Can’t preview this file", systemImage: "eye.slash",
                                       description: Text(failure))
            } else if let file {
                QuickLookView(url: file.url)
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                ProgressView(request.endpoint.host == nil ? "Opening preview…" : "Downloading a temporary copy…")
                    .frame(maxWidth: .infinity, maxHeight: .infinity)
            }
        }
        .frame(width: 760, height: 550)
    }

    private func close() {
        file?.discardTemporaryCopy()
        dismiss()
    }
}

private struct QuickLookView: NSViewRepresentable {
    let url: URL

    func makeNSView(context: Context) -> NSView {
        guard let preview = QLPreviewView(frame: .zero, style: .normal) else {
            return NSTextField(labelWithString: "Quick Look is unavailable.")
        }
        preview.shouldCloseWithWindow = false
        preview.autostarts = false
        preview.previewItem = url as NSURL
        preview.setAccessibilityIdentifier("quicklook.content")
        return preview
    }

    func updateNSView(_ view: NSView, context: Context) {}

    static func dismantleNSView(_ view: NSView, coordinator: ()) {
        (view as? QLPreviewView)?.close()
    }
}

// MARK: - Context menu changes

/// The item that a person picked, so that a change never reaches another one.
private enum ItemIdentity: Equatable {
    case local(folder: FileID, entry: FileVersion)
    case remote(String)

    static func read(_ item: FileItem, in endpoint: SyncEndpoint) async throws -> Self {
        guard item.name.isItemName, item.path == endpoint.dir.withSlash + item.name else {
            throw UserError("The item doesn't belong to this folder.")
        }
        if let host = endpoint.host {
            return .remote(try await host.versions([".", item.name], in: endpoint.dir))
        }
        guard let folder = try FileID.read(endpoint.dir, follow: true) else {
            throw UserError("The item no longer exists. Refresh the folder.")
        }
        return .local(folder: folder, entry: try FileVersion(item.path))
    }

    func check(_ item: FileItem, in endpoint: SyncEndpoint) async throws {
        guard try await Self.read(item, in: endpoint) == self else {
            throw UserError("The item changed after you selected it. Refresh the folder and try again.")
        }
        try Task.checkCancellation()
    }
}

/// Confirmation is bound to the original host, directory, and file identity.
struct Deletion: Identifiable, Sendable {
    let id = UUID()
    let item: FileItem
    let side: Side
    let endpoint: SyncEndpoint
    let revision: UUID
    private let identity: ItemIdentity

    init(item: FileItem, on side: Side, endpoint: SyncEndpoint, revision: UUID) async throws {
        self.item = item
        self.side = side
        self.endpoint = endpoint
        self.revision = revision
        identity = try await ItemIdentity.read(item, in: endpoint)
    }

    /// Returns the new location of a local item in the Trash.
    @discardableResult
    func perform(home: String = NSHomeDirectory()) async throws -> URL? {
        try Task.checkCancellation()
        if case .remote(let versions) = identity, let host = endpoint.host {
            try await host.remove(item.name, in: endpoint.dir, matching: versions)
            return nil
        } else {
            try await identity.check(item, in: endpoint)
            do {
                return try trash()
            } catch let error as CocoaError where error.code == .fileWriteNoPermission {
                guard let guarded = DeleteGuard(item.path), case .local(let folder, let entry) = identity,
                      guarded.id == entry.id else { throw error }
                // macOS sets this rule on the folders in a home folder. Leave those alone.
                let system = try [home, home.withSlash + "Library"].contains { try FileID.read($0, follow: true) == folder }
                guard !system else {
                    throw UserError("macOS protects “\(item.name.displayPath)” in your home folder, so Whisk left it alone.")
                }
                return try guarded.lifted(trash)
            }
        }
    }

    private func trash() throws -> URL? {
        var result: NSURL?
        try FileManager.default.trashItem(at: URL(fileURLWithPath: item.path), resultingItemURL: &result)
        return result as URL?
    }
}

/// macOS sets "everyone deny delete" on folders such as Documents, and a backup
/// keeps it. The rule also blocks a move to the Trash, even for the owner.
private final class DeleteGuard {
    let id: FileID
    private let file: Int32
    private let rule: acl_t

    /// Nil unless this is the only rule on the item.
    init?(_ path: String) {
        let file = open(path, O_RDONLY | O_NOFOLLOW | O_NONBLOCK | O_CLOEXEC)
        guard file >= 0 else { return nil }
        var info = stat()
        guard fstat(file, &info) == 0, let rule = acl_get_fd_np(file, ACL_TYPE_EXTENDED) else {
            close(file)
            return nil
        }
        let text = acl_to_text(rule, nil)
        defer { acl_free(text) }
        guard let text, String(cString: text) == "!#acl 1\ngroup:ABCDEFAB-CDEF-ABCD-EFAB-CDEF0000000C:everyone:12:deny:delete\n" else {
            acl_free(UnsafeMutableRawPointer(rule))
            close(file)
            return nil
        }
        id = FileID(device: info.st_dev, inode: info.st_ino)
        self.file = file
        self.rule = rule
    }

    deinit {
        acl_free(UnsafeMutableRawPointer(rule))
        close(file)
    }

    /// Run the operation without the rule, and put the rule back if it fails.
    func lifted<T>(_ operation: () throws -> T) throws -> T {
        guard let empty = acl_init(0) else { throw UserError("Not enough memory.") }
        defer { acl_free(UnsafeMutableRawPointer(empty)) }
        guard acl_set_fd_np(file, empty, ACL_TYPE_EXTENDED) == 0 else {
            throw UserError("macOS protects this item from being deleted, and Whisk couldn’t change that.")
        }
        do { return try operation() } catch {
            acl_set_fd_np(file, rule, ACL_TYPE_EXTENDED)
            throw error
        }
    }
}

struct DeleteSheet: View {
    @Environment(Workspace.self) private var workspace
    let request: Deletion

    var body: some View {
        let permanent = request.endpoint.host != nil
        let name = request.item.name.displayPath
        let folder = request.item.isDirectory
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 16) {
                    SheetIcon(symbol: "trash", tone: permanent ? .danger : .warning)
                    VStack(alignment: .leading, spacing: 6) {
                        Text(permanent ? "Delete “\(name)” permanently?" : "Move “\(name)” to Trash?")
                            .font(.system(size: 20, weight: .semibold))
                            .lineLimit(3).truncationMode(.middle)
                            .accessibilityAddTraits(.isHeader)
                        Text(request.endpoint.label.displayPath)
                            .lineLimit(3).truncationMode(.middle).foregroundStyle(Ink.secondary)
                    }
                    .textSelection(.enabled)
                    .help(request.item.path.displayPath)
                }
                Hairline()
                if permanent {
                    VStack(alignment: .leading, spacing: 6) {
                        Text(folder ? "This removes the folder and all of its contents." : "This permanently removes the file.")
                            .fontWeight(.semibold).foregroundStyle(Ink.danger)
                        Text("This deletes it right away, without using the Trash. You can’t undo it.")
                    }
                } else {
                    Text(folder ? "The folder and its contents will move to the Trash. You can restore them in Finder."
                                : "Only this local file will move to the Trash. You can restore it in Finder.")
                }
            }
            .fixedSize(horizontal: false, vertical: true)
            .padding(26)
            SheetFooter {
                Spacer()
                Button("Cancel") { workspace.dismissSheet(id: request.id) }
                    .keyboardShortcut(.defaultAction)
                    .buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("delete.cancel")
                Button(permanent ? "Delete Permanently" : "Move to Trash", role: .destructive) {
                    workspace.remove(request)
                }
                .buttonStyle(ActionStyle(.destructive))
                .accessibilityIdentifier("delete.confirm")
                .accessibilityHint(permanent ? "This action cannot be undone." : "Restore the item from the Trash in Finder.")
            }
        }
        .font(.system(size: 14))
        .foregroundStyle(Ink.text)
        .frame(width: 544)
        .background(Ink.canvas)
        .onExitCommand { workspace.dismissSheet(id: request.id) }
    }
}

// MARK: - New folders and names

/// Make a folder, or give an item another name. Neither replaces anything.
struct Naming: Identifiable, Sendable {
    let id = UUID()
    /// Nil for a new folder.
    let item: FileItem?
    let side: Side
    let endpoint: SyncEndpoint
    let revision: UUID
    /// The names in the folder when the person asked.
    private let taken: Set<String>
    private let identity: ItemIdentity?

    /// Pass an item to rename it.
    init(_ item: FileItem? = nil, on side: Side, endpoint: SyncEndpoint, revision: UUID, taken: Set<String>) async throws {
        self.item = item
        self.side = side
        self.endpoint = endpoint
        self.revision = revision
        self.taken = taken
        identity = if let item { try await ItemIdentity.read(item, in: endpoint) } else { nil }
    }

    /// Why this name can't be used, if there is something to explain.
    func problem(with name: String) -> String? {
        if name == item?.name { return nil }
        if name.utf8.contains(47) { return "A name can’t contain a slash." }
        if name == "." || name == ".." { return "This name is reserved." }
        if name.utf8.count > 255 { return "This name is too long." }
        if taken.contains(name) { return "This name is already taken." }
        return nil
    }

    func accepts(_ name: String) -> Bool {
        name.isItemName && name != item?.name && !name.allSatisfy(\.isWhitespace) && problem(with: name) == nil
    }

    /// Returns the path of the new or renamed item.
    func perform(_ name: String) async throws -> String {
        guard accepts(name) else { throw UserError(problem(with: name) ?? "Choose another name.") }
        let path = endpoint.dir.withSlash + name
        switch (item, identity) {
        case (nil, _):
            if let host = endpoint.host {
                try await host.makeFolder(name, in: endpoint.dir)
            } else if mkdir(path, 0o777) != 0 {
                throw Self.failure("Couldn’t make the folder.")
            }
        case (let item?, .remote(let versions)?):
            guard let host = endpoint.host else { throw UserError("Reconnect and try again.") }
            try await host.rename(item.name, to: name, in: endpoint.dir, matching: versions)
        case (let item?, let identity):
            try await identity?.check(item, in: endpoint)
            try Self.move(item.path, to: path)
        }
        return path
    }

    /// Only the spelling differs, so on many disks both names mean one item.
    static func respells(_ old: String, _ new: String) -> Bool {
        old.compare(new, options: .caseInsensitive) == .orderedSame
    }

    private static func move(_ old: String, to new: String) throws {
        if renamex_np(old, new, UInt32(RENAME_EXCL)) == 0 { return }
        switch errno {
        case EEXIST:
            guard respells(old, new), try FileID.read(old) == FileID.read(new) else { throw taken }
        case ENOTSUP: // Such as exFAT.
            guard try FileID.read(new) == nil || (respells(old, new) && FileID.read(old) == FileID.read(new)) else { throw taken }
        default:
            throw failure("Couldn’t rename the item.")
        }
        guard rename(old, new) == 0 else { throw failure("Couldn’t rename the item.") }
    }

    private static let taken = UserError("This name is already taken.")

    private static func failure(_ what: String) -> UserError {
        errno == EEXIST ? taken : UserError("\(what) \(String(cString: strerror(errno))).")
    }
}

struct NameSheet: View {
    @Environment(Workspace.self) private var workspace
    let request: Naming
    @State private var name: String
    @State private var selection: TextSelection?
    @FocusState private var editing: Bool

    init(request: Naming) {
        self.request = request
        _name = State(initialValue: request.item?.name ?? "")
    }

    private func submit() {
        if request.accepts(name) { workspace.apply(request, name: name) }
    }

    var body: some View {
        let problem = request.problem(with: name)
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 16) {
                    SheetIcon(symbol: request.item == nil ? "folder.badge.plus" : "pencil", tone: .neutral)
                    VStack(alignment: .leading, spacing: 6) {
                        Text(request.item.map { "Rename “\($0.name.displayPath)”" } ?? "New folder")
                            .font(.system(size: 20, weight: .semibold))
                            .lineLimit(2).truncationMode(.middle)
                            .accessibilityAddTraits(.isHeader)
                        Text(request.endpoint.label.displayPath)
                            .lineLimit(2).truncationMode(.middle).foregroundStyle(Ink.secondary)
                    }
                    .help(request.endpoint.label.displayPath)
                }
                VStack(alignment: .leading, spacing: 8) {
                    TextField(request.item == nil ? "Folder name" : "New name", text: $name, selection: $selection)
                        .font(.system(size: 15))
                        .textFieldStyle(.plain)
                        .focused($editing)
                        .onSubmit(submit)
                        .accessibilityIdentifier("name.field")
                        .padding(.horizontal, 14)
                        .frame(height: 42)
                        .background(Ink.surface, in: .rect(cornerRadius: 10))
                        .overlay {
                            RoundedRectangle(cornerRadius: 10)
                                .strokeBorder(problem == nil ? Ink.edge : Ink.danger)
                                .allowsHitTesting(false)
                            FocusOutline(active: editing, radius: 10, inset: 0)
                        }
                    Text(problem ?? " ")
                        .font(.system(size: 13)).foregroundStyle(Ink.danger)
                        .accessibilityHidden(problem == nil)
                        .accessibilityIdentifier("name.problem")
                }
            }
            .padding(.init(top: 26, leading: 26, bottom: 14, trailing: 26))
            SheetFooter {
                Spacer()
                Button("Cancel") { workspace.dismissSheet(id: request.id) }
                    .keyboardShortcut(.cancelAction)
                    .buttonStyle(ActionStyle(.secondary))
                    .accessibilityIdentifier("name.cancel")
                Button(request.item == nil ? "Create" : "Rename", action: submit)
                    .buttonStyle(ActionStyle())
                    .disabled(!request.accepts(name))
                    .accessibilityIdentifier("name.confirm")
            }
        }
        .font(.system(size: 14))
        .foregroundStyle(Ink.text)
        .frame(width: 500)
        .background(Ink.canvas)
        .onExitCommand { workspace.dismissSheet(id: request.id) }
        .task {
            editing = true
            // As in Finder, start with the part before the extension.
            guard let item = request.item, !item.isDirectory else { return }
            try? await Task.sleep(for: .milliseconds(50))
            let stem = (item.name as NSString).deletingPathExtension
            if !Task.isCancelled, name == item.name, !stem.isEmpty, stem != name, let end = name.range(of: stem)?.upperBound {
                selection = TextSelection(range: name.startIndex..<end)
            }
        }
    }
}
