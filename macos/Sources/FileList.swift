import SwiftUI
import UniformTypeIdentifiers

/// Each pane is one keyboard stop. The cursor moves independently of the
/// selected transfer scope, including when opening or leaving a folder.
struct FileList: View {
    @Environment(Workspace.self) private var workspace
    let pane: FileBrowserViewModel
    let side: Side
    let focus: WorkspaceFocusBinding
    @State private var cursor = 0
    @State private var clickedRevision: UUID?
    private var size: BrowserSize { workspace.browserSize }

    private var focused: Bool { focus.wrappedValue == .files(side) }
    private var current: FileItem? {
        pane.visibleItems.indices.contains(cursor) ? pane.visibleItems[cursor] : nil
    }

    var body: some View {
        ScrollViewReader { scroller in
            GeometryReader { bounds in
                let compact = bounds.size.width < 530
                VStack(spacing: 0) {
                    columns(compact: compact)
                    Hairline().padding(.horizontal, 20)
                    rows(compact: compact)
                        // Start each folder at the top in a new scroll view. Reusing one
                        // that was scrolled down can leave a shorter folder blank.
                        .id(pane.displayedEndpoint.label)
                        .overlay { emptyState }
                        .contentShape(Rectangle())
                        .contextMenu { newFolder }
                        .onChange(of: pane.shown) { bringIntoView(pane.shown, scroller: scroller) }
                        .transaction { $0.animation = nil }
                }
            }
            .frame(maxWidth: .infinity, maxHeight: .infinity)
            .focusable()
            .focused(focus, equals: .files(side))
            .focusEffectDisabled()
            .accessibilityElement(children: .contain)
            .accessibilityIdentifier(side.identifier("files"))
            .accessibilityLabel("\(side.rawValue) files, \(workspace.source === pane ? "source" : "destination")")
            .accessibilityValue(current?.spokenName ?? "")
            .accessibilityHint("Use arrows to move, Shift and arrows to select a range, Space to toggle, Return to preview a file or open a folder, and Command Up to go back.")
            .onKeyPress(keys: [.upArrow, .downArrow, .home, .end], phases: [.down, .repeat]) { press in
                navigate(press, scroller: scroller)
            }
            .onKeyPress(keys: [.space, .return, "a", "y"], action: select)
            .onChange(of: pane.displayedEndpoint) {
                cursor = 0
            }
            .onChange(of: pane.visibleItems.count) { cursor = min(cursor, max(0, pane.visibleItems.count - 1)) }
            .onChange(of: focused) {
                if focused, let current { scroller.scrollTo(current.id) }
            }
            .onChange(of: size) {
                if focused, let current { scroller.scrollTo(current.id) }
            }
        }
    }

    private func bringIntoView(_ path: String?, scroller: ScrollViewProxy) {
        guard let path, let index = pane.visibleItems.firstIndex(where: { $0.id == path }) else { return }
        cursor = index
        scroller.scrollTo(path)
    }

    private var newFolder: some View {
        Button("New Folder…", systemImage: "folder.badge.plus") { workspace.requestNewFolder(on: side) }
            .disabled(!pane.isReady)
    }

    private func rows(compact: Bool) -> some View {
        ScrollView {
            LazyVStack(spacing: 1) {
                ForEach(pane.visibleItems.enumerated(), id: \.element.id) { index, item in
                    row(item, at: index, compact: compact)
                }
            }
            .padding(.horizontal, 12)
            .padding(.vertical, size.points(3, 4, 5))
        }
    }

    private func navigate(_ press: KeyPress, scroller: ScrollViewProxy) -> KeyPress.Result {
        guard !workspace.locked, pane.isReady else { return .ignored }
        // AppKit adds function/numeric-pad flags to navigation keys.
        let modifiers = press.modifiers.intersection([.command, .option, .shift, .control])
        if press.key == .upArrow && modifiers == .command {
            if pane.path != "/" { pane.goUp() }
            return .handled
        }
        guard modifiers.isEmpty || modifiers == .shift || modifiers == [.command, .shift],
              !pane.visibleItems.isEmpty else { return .ignored }
        let previous = cursor
        let last = pane.visibleItems.count - 1
        switch press.key {
        case .upArrow: cursor = max(0, cursor - 1)
        case .downArrow: cursor = min(last, cursor + 1)
        case .home: cursor = 0
        default: cursor = last
        }
        if let current {
            scroller.scrollTo(current.id)
            if modifiers.contains(.shift) {
                extendSelection(to: cursor, from: previous, adding: modifiers.contains(.command))
            } else {
                pane.resetRange(at: cursor)
                announce(current.spokenName + (pane.selection.contains(current.id) ? ", selected" : ""))
            }
        }
        return .handled
    }

    private func select(_ press: KeyPress) -> KeyPress.Result {
        guard !workspace.locked, pane.isReady, let current else { return .ignored }
        if press.key == "a" {
            guard press.modifiers == .command else { return .ignored }
            pane.selectAll()
        } else if press.key == "y" {
            guard press.modifiers == .command, current.canPreview else { return .ignored }
            workspace.previewFile(current, on: side)
        } else if press.key == .space && press.modifiers == .shift {
            extendSelection(to: cursor, from: cursor, adding: false)
        } else {
            guard press.modifiers.isDisjoint(with: [.command, .option, .shift, .control]) else { return .ignored }
            if press.key == .return {
                if current.isDirectory { pane.open(current.path) }
                else if current.canPreview { workspace.previewFile(current, on: side) }
            } else {
                toggle(current, at: cursor)
            }
        }
        return .handled
    }

    @ViewBuilder private var emptyState: some View {
        if pane.visibleItems.isEmpty {
            if let error = pane.loadError, !pane.hasListing {
                ContentUnavailableView {
                    Label("Can’t open folder", systemImage: "exclamationmark.triangle")
                } description: {
                    Text(error.detail).textSelection(.enabled)
                } actions: {
                    Button("Try Again") { pane.refresh() }.controlFocus()
                }
            } else if pane.hasListing {
                if pane.hiddenCount > 0 {
                    ContentUnavailableView {
                        Label("No visible items", systemImage: "eye.slash")
                    } actions: {
                        Button("Show Hidden Files") { workspace.showHidden = true }
                            .controlFocus()
                            .disabled(!pane.isReady)
                    }
                } else {
                    ContentUnavailableView("Empty folder", systemImage: "folder")
                }
            }
        }
    }

    private func columns(compact: Bool) -> some View {
        HStack(spacing: 8) {
            column(.name)
            Spacer(minLength: 0)
            column(.size).frame(width: compact ? 66 : 82, alignment: .trailing)
            column(.modified).frame(width: compact ? 85 : 166, alignment: .trailing)
        }
        .padding(.leading, 62)
        .padding(.trailing, 25)
        .frame(height: size.points(25, 30, 35))
    }

    private func column(_ column: FileBrowserViewModel.Column) -> some View {
        let sorted = pane.sortColumn == column
        return Button {
            guard pane.isReady, !workspace.locked else { return }
            let id = current?.id
            pane.sort(by: column)
            cursor = pane.visibleItems.firstIndex { $0.id == id } ?? 0
        } label: {
            HStack(spacing: 7) {
                Text(column.rawValue)
                if sorted {
                    Image(systemName: pane.ascending ? "chevron.down" : "chevron.up")
                        .font(.system(size: 9, weight: .medium))
                }
            }
            .font(.system(size: size.points(11, 11, 12), weight: .semibold))
        }
        .buttonStyle(ToolStyle(height: 24))
        .help("Sort by \(column.rawValue.lowercased())")
        .accessibilityValue(sorted ? (pane.ascending ? "Ascending" : "Descending") : "")
    }

    private func openFolder(_ item: FileItem, at index: Int) {
        guard !workspace.locked, pane.isReady, item.isDirectory,
              pane.visibleItems.indices.contains(index), pane.visibleItems[index] == item else { return }
        pane.open(item.path)
    }

    private func row(_ item: FileItem, at index: Int, compact: Bool) -> some View {
        let selected = pane.displayedSelection.contains(item.id)
        return FileRow(item: item, selected: selected, alternate: !index.isMultiple(of: 2), compact: compact, size: size)
            .overlay {
                if focused && index == cursor {
                    FocusOutline(active: true, radius: 8, inset: 0)
                }
            }
            .gesture(RowClick { count, modifiers in
                guard !workspace.locked, !modifiers.contains(.control), pane.isReady, pane.visibleItems.indices.contains(index),
                      pane.visibleItems[index] == item else { return }
                focus.wrappedValue = .files(side)
                if modifiers.contains(.shift) {
                    extendSelection(to: index, from: cursor, adding: modifiers.contains(.command))
                } else if count == 2 && cursor == index && !modifiers.contains(.command) {
                    // Opening an item must not change the transfer selection,
                    // including when navigation fails or is cancelled.
                    if clickedRevision == pane.revision { pane.toggle(item, at: index) }
                    if item.isDirectory { pane.open(item.path) }
                    else if item.canPreview { workspace.previewFile(item, on: side) }
                } else {
                    toggle(item, at: index)
                    clickedRevision = count == 1 ? pane.revision : nil
                }
            })
            .disabled(!pane.isReady)
            .accessibilityElement(children: .ignore)
            .accessibilityLabel(item.spokenName)
            .accessibilityValue(item.details(selected: selected))
            .accessibilityIdentifier(side.identifier("item.\(item.name.displayPath)"))
            .accessibilityAddTraits(selected ? [.isSelected, .isButton] : .isButton)
            .accessibilityHint(selected ? "Deselect" : "Select")
            .accessibilityAction { toggle(item, at: index) }
            .accessibilityActions {
                if item.isDirectory {
                    Button("Open folder") { openFolder(item, at: index) }
                } else if item.canPreview {
                    Button("Quick Look") { workspace.previewFile(item, on: side) }
                }
                Button("Rename") { workspace.requestRename(item, on: side) }
            }
            .contextMenu {
                if item.isDirectory {
                    Button("Open", systemImage: "folder") { openFolder(item, at: index) }
                } else if item.canPreview {
                    Button("Quick Look", systemImage: "eye") { workspace.previewFile(item, on: side) }
                }
                Button(selected ? "Deselect" : "Select", systemImage: selected ? "circle" : "checkmark.circle") {
                    toggle(item, at: index)
                }
                Divider()
                Button("Rename…", systemImage: "pencil") { workspace.requestRename(item, on: side) }
                newFolder
                Divider()
                Button(pane.remote == nil ? "Move to Trash…" : "Delete Permanently…",
                       systemImage: "trash", role: .destructive) {
                    workspace.requestDeletion(item, on: side)
                }
            }
    }

    private func toggle(_ item: FileItem, at index: Int) {
        guard !workspace.locked, pane.isReady, pane.visibleItems.indices.contains(index), pane.visibleItems[index] == item else { return }
        cursor = index
        pane.toggle(item, at: index)
        announce(item.spokenName + (pane.selection.contains(item.id) ? ", selected" : ", deselected"))
    }

    private func extendSelection(to index: Int, from previous: Int, adding: Bool) {
        pane.selectRange(to: index, from: previous, adding: adding)
        cursor = index
        announce("\(pane.selection.count.formatted()) selected")
    }
}

/// A single recognizer fires immediately. A second click can open a folder
/// or preview a file without making selections wait for a double-click timer.
private struct RowClick: NSGestureRecognizerRepresentable {
    let action: (Int, NSEvent.ModifierFlags) -> Void

    final class Click: NSClickGestureRecognizer {
        private(set) var count = 1

        override func mouseDown(with event: NSEvent) {
            count = event.clickCount
            super.mouseDown(with: event)
        }
    }

    func makeNSGestureRecognizer(context: Context) -> Click { Click() }

    func handleNSGestureRecognizerAction(_ recognizer: Click, context: Context) {
        action(recognizer.count, recognizer.modifierFlags)
    }
}

private struct FileRow: View {
    let item: FileItem
    let selected: Bool
    let alternate: Bool
    let compact: Bool
    let size: BrowserSize
    @State private var hovered = false

    var body: some View {
        HStack(spacing: 8) {
            ZStack {
                if selected {
                    Circle().fill(Ink.accent)
                    Image(systemName: "checkmark")
                        .font(.system(size: size.points(9.5, 11, 11), weight: .bold))
                        .foregroundStyle(.white)
                } else {
                    Circle().strokeBorder(hovered ? Ink.link : Ink.edge, lineWidth: 1.35)
                }
            }
            .frame(width: size.points(14, 16, 18), height: size.points(14, 16, 18))
            .frame(width: 18)
            Group {
                if item.isDirectory || item.canPreview {
                    FileIcon(fileName: item.isDirectory ? nil : item.name, size: size.points(16, 19, 22))
                } else {
                    Image(systemName: item.isSymbolicLink ? "link" : "doc.badge.ellipsis")
                        .font(.system(size: size.points(14, 16, 18)))
                        .help(item.kindLabel)
                }
            }
            .frame(width: 26)
            Text(item.name.displayPath)
                .font(.system(size: size.nameSize))
                .foregroundStyle(Ink.text)
                .truncationMode(.middle)
                .help(item.name.displayPath)
            Spacer(minLength: 0)
            Text(item.formattedSize)
                .monospacedDigit()
                .help(item.isDirectory ? "Folder" : item.size.exactFileSize)
                .frame(width: compact ? 66 : 82, alignment: .trailing)
            Text(compact ? item.shortDate : item.formattedDate)
                .frame(width: compact ? 85 : 166, alignment: .trailing)
                .help(item.formattedDate)
        }
        .font(.system(size: size.detailSize))
        .foregroundStyle(Ink.secondary)
        .lineLimit(1)
        .frame(height: size.rowPitch - 1)
        .padding(.horizontal, 12)
        .background {
            RoundedRectangle(cornerRadius: 8)
                .fill(selected ? Ink.selection : alternate ? Ink.surface : Ink.canvas)
                .overlay {
                    if hovered { RoundedRectangle(cornerRadius: 8).fill(Ink.accent.opacity(0.045)) }
                }
        }
        .contentShape(Rectangle())
        .onHover { hovered = $0 }
    }
}

@MainActor private extension FileItem {
    var kindLabel: String {
        if isDirectory { return "folder" }
        if canPreview { return "file" }
        if isSymbolicLink { return "symbolic link" }
        return "special file"
    }

    var spokenName: String { "\(name.displayPath), \(kindLabel)" }

    func details(selected: Bool) -> String {
        var parts = [selected ? "Selected" : "Not selected"]
        if isHidden { parts.append("Hidden") }
        if !isDirectory { parts.append(size.exactFileSize) }
        if modified != nil { parts.append("Modified \(formattedDate)") }
        return parts.joined(separator: ", ")
    }

    var formattedSize: String { isDirectory ? "—" : size.formattedFileSize }

    var shortDate: String { modified?.formatted(date: .numeric, time: .omitted) ?? "—" }

    var formattedDate: String {
        guard let modified else { return "—" }
        let calendar = Calendar.current
        let date: String
        if calendar.isDateInToday(modified) || calendar.isDateInYesterday(modified) ||
            !calendar.isDate(modified, equalTo: .now, toGranularity: .year) {
            date = Self.date.string(from: modified)
        } else {
            date = modified.formatted(.dateTime.month(.abbreviated).day())
        }
        return "\(date), \(modified.formatted(date: .omitted, time: .shortened))"
    }

    @MainActor private static let date: DateFormatter = {
        let formatter = DateFormatter()
        formatter.dateStyle = .medium
        formatter.doesRelativeDateFormatting = true
        return formatter
    }()
}

/// Use Finder's file types without reading each item, resolving aliases,
/// downloading remote data or blocking scrolling on thumbnail generation.
struct FileIcon: View {
    var fileName: String?
    let size: CGFloat

    init(fileName: String? = nil, size: CGFloat = 40) {
        self.fileName = fileName
        self.size = size
    }

    var body: some View {
        Image(nsImage: Self.icon(for: fileName))
            .resizable()
            .interpolation(.high)
            .scaledToFit()
            .frame(width: size, height: size)
            .accessibilityHidden(true)
    }

    private static let folder = NSWorkspace.shared.icon(for: .folder)
    private static let cache: NSCache<NSString, NSImage> = {
        let cache = NSCache<NSString, NSImage>()
        cache.countLimit = 128
        return cache
    }()

    private static func icon(for fileName: String?) -> NSImage {
        guard let fileName else { return folder }
        let ext = (fileName as NSString).pathExtension.lowercased() as NSString
        if let image = cache.object(forKey: ext) { return image }
        let type = UTType(filenameExtension: ext as String) ?? .data
        let image = NSWorkspace.shared.icon(for: type)
        cache.setObject(image, forKey: ext)
        return image
    }
}
