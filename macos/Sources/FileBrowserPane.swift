import SwiftUI

extension Side {
    func identifier(_ name: String) -> String { "\(rawValue.lowercased()).\(name)" }
}

extension FileBrowserViewModel {
    func chooseFolder() {
        chooseFolder(startingAt: displayedEndpoint.dir)
    }

    func chooseFolder(startingAt path: String) {
        guard remote == nil, !editingConnection else { return }
        let panel = NSOpenPanel()
        panel.canChooseFiles = false
        panel.canChooseDirectories = true
        panel.canCreateDirectories = true
        panel.prompt = "Select"
        panel.directoryURL = URL(fileURLWithPath: path, isDirectory: true)
        if panel.runModal() == .OK, let url = panel.url { open(url.path) }
    }
}

struct FileBrowserPane: View {
    @Environment(Workspace.self) private var workspace
    let side: Side
    let focus: WorkspaceFocusBinding
    @State private var targeted = false
    @State private var drives = connectedDrives()

    private var pane: FileBrowserViewModel { workspace.browser(side) }
    private var endpoint: SyncEndpoint { pane.displayedEndpoint }
    private var size: BrowserSize { workspace.browserSize }
    private var isSource: Bool { workspace.source === pane }

    var body: some View {
        VStack(spacing: 0) {
            header
            breadcrumbs
            Hairline()
            FileList(pane: pane, side: side, focus: focus)
                .allowsHitTesting(!pane.isLoading && !pane.hasPreviousListing)
            footer
        }
        .frame(maxWidth: .infinity, maxHeight: .infinity)
        .background(Ink.canvas)
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didMountNotification)) { _ in drives = connectedDrives() }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didUnmountNotification)) { _ in drives = connectedDrives() }
        .onReceive(NSWorkspace.shared.notificationCenter.publisher(for: NSWorkspace.didRenameVolumeNotification)) { _ in drives = connectedDrives() }
        .overlay {
            if targeted, !workspace.locked, pane.remote == nil {
                Rectangle().fill(Ink.accent.opacity(0.08)).strokeBorder(Ink.accent, lineWidth: 2)
                    .allowsHitTesting(false)
            }
        }
        .dropDestination(for: URL.self) { urls, _ in
            guard workspace.drop(urls, on: side) else { return false }
            focus.wrappedValue = .files(side)
            return true
        } isTargeted: { targeted = $0 }
        .accessibilityElement(children: .contain)
        .accessibilityLabel("\(side.rawValue) pane, \(endpoint.machine.displayPath), \(isSource ? "source" : "destination")")
        .accessibilityIdentifier(side.identifier("pane"))
        .onChange(of: pane.editingConnection) {
            if !pane.editingConnection { focus.wrappedValue = .files(side) }
        }
        .onChange(of: pane.loadError?.id, initial: true) {
            guard let failure = pane.loadError else { return }
            workspace.log.append("\(side.rawValue) • \(failure.folder.label.displayPath): \(failure.detail.displayPath)", isError: true)
            announce("\(side.rawValue) pane. \(failure.message) \(failure.detail)")
            if pane.hasPreviousListing { pane.returnToListing() }
        }
    }

    private var header: some View {
        GeometryReader { bounds in
            HStack(spacing: 8) {
                Group {
                    if pane.showsLoadingIndicator {
                        ProgressView().controlSize(.small)
                            .accessibilityLabel("Opening \(pane.endpoint.folderName)")
                    } else {
                        FileIcon(size: size.points(32, 38, 44))
                    }
                }
                .frame(width: size.points(30, 34, 40))
                VStack(alignment: .leading, spacing: 2) {
                    Text(isSource ? endpoint.machine.displayPath : "To · \(endpoint.machine.displayPath)")
                        .font(.system(size: size.points(11, 11, 12), weight: .semibold))
                        .foregroundStyle(isSource ? Ink.secondary : Ink.link)
                        .lineLimit(1).truncationMode(.middle)
                        .help(endpoint.machine.displayPath)
                        .accessibilityIdentifier(side.identifier("machine"))
                    Menu {
                        ForEach(pane.breadcrumbs.reversed(), id: \.path) { crumb in
                            Button(crumb.path.displayPath) { pane.open(crumb.path) }
                        }
                        if pane.remote == nil && !drives.isEmpty {
                            Section("Drives") {
                                ForEach(drives, id: \.path) { drive in
                                    Button(drive.lastPathComponent.displayPath, systemImage: "externaldrive") { pane.open(drive.path) }
                                }
                            }
                        }
                    } label: {
                        HStack(spacing: 9) {
                            Text(pane.folderName)
                                .font(.system(size: size.points(17, 19, 21), weight: .semibold))
                                .foregroundStyle(Ink.text)
                                .lineLimit(1).truncationMode(.middle)
                            Image(systemName: "chevron.down")
                                .font(.system(size: 11, weight: .semibold)).foregroundStyle(Ink.secondary)
                        }
                        .contentShape(Rectangle())
                    }
                    .menuStyle(.button).buttonStyle(.plain).menuIndicator(.hidden)
                    .controlFocus()
                    .help(endpoint.label.displayPath)
                    .accessibilityLabel(endpoint.label.displayPath)
                    .accessibilityIdentifier(side.identifier("host"))
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                navigation(compact: bounds.size.width < 515)
            }
            .padding(.horizontal, 24)
            .frame(height: size.points(44, 52, 60))
            .padding(.top, size.points(6, 8, 11))
        }
        .frame(height: size.points(48, 58, 69))
    }

    private func navigation(compact: Bool) -> some View {
        HStack(spacing: 6) {
            icon("arrow.up", "Enclosing Folder", disabled: endpoint.dir == "/") {
                pane.open((endpoint.dir as NSString).deletingLastPathComponent)
            }
            if compact {
                Menu {
                    Button("Home", systemImage: "house", action: pane.goHome)
                    if pane.remote == nil {
                        Button("Choose Folder…", systemImage: "folder", action: pane.chooseFolder)
                    }
                } label: {
                    Image(systemName: "ellipsis.circle")
                }
                .menuStyle(.button).menuIndicator(.hidden)
                .accessibilityLabel("More folders")
            } else {
                icon("house", "Home", action: pane.goHome)
                if pane.remote == nil { icon("folder", "Choose Folder…", action: pane.chooseFolder) }
            }
            icon("arrow.clockwise", "Refresh", action: pane.refresh)
            Ink.edge.frame(width: 1, height: 21).padding(.leading, 5).padding(.trailing, 12)
            Button {
                if pane.remote != nil { workspace.disconnect(side) } else { pane.beginConnection() }
            } label: {
                HStack(spacing: 8) {
                    Image(systemName: pane.remote == nil ? "terminal" : "lock")
                    Text(pane.remote == nil ? "SSH" : "Disconnect")
                }
                .font(.system(size: size.points(12, 12, 13)))
                .frame(width: pane.remote == nil ? 78 : 122)
            }
            .keyboardShortcut("k", modifiers: [.command, side == .left ? .shift : .option])
            .help(pane.remote == nil ? "Connect to a remote host" : "Return to the previous local folder")
            .accessibilityLabel("\(pane.remote == nil ? "SSH" : "Disconnect"), \(side.rawValue) pane")
            .accessibilityIdentifier(side.identifier("ssh"))
            .buttonStyle(ToolStyle(tint: Ink.text, raised: true))
        }
        .fixedSize()
        .font(.system(size: 15))
        .buttonStyle(ToolStyle())
    }

    private func icon(_ name: String, _ title: String, disabled: Bool = false, action: @escaping () -> Void) -> some View {
        Button(action: action) { Label(title, systemImage: name).labelStyle(.iconOnly) }
            .accessibilityIdentifier(side.identifier(name))
            .accessibilityLabel("\(title), \(side.rawValue) pane")
            .help(title).disabled(disabled)
    }

    private var breadcrumbs: some View {
        let components = endpoint.components
        let crumbs = components.count > 4 ? Array(pane.breadcrumbs.dropFirst()) : components
        return ViewThatFits(in: .horizontal) {
            HStack(spacing: 9) {
                host
                ForEach(crumbs, id: \.path) { crumb in
                    separator
                    breadcrumb(crumb)
                }
            }
            HStack(spacing: 9) {
                host
                if crumbs.count > 1 {
                    separator
                    Menu {
                        ForEach(components.dropLast(), id: \.path) { crumb in
                            Button(crumb.path.displayPath) { pane.open(crumb.path) }
                        }
                    } label: {
                        Image(systemName: "ellipsis")
                    }
                    .menuStyle(.button).menuIndicator(.hidden).buttonStyle(.plain)
                    .controlFocus()
                    .accessibilityLabel("Enclosing folders")
                }
                if let last = crumbs.last {
                    separator
                    breadcrumb(last)
                }
            }
        }
        .font(.system(size: size.points(12, 12, 13)))
        .foregroundStyle(Ink.secondary)
        .lineLimit(1).truncationMode(.middle)
        .padding(.horizontal, 25)
        .frame(maxWidth: .infinity, minHeight: size.points(29, 34, 40), maxHeight: size.points(29, 34, 40), alignment: .leading)
        .help(endpoint.label.displayPath)
        .buttonStyle(.plain)
    }

    private var separator: some View {
        Image(systemName: "chevron.right").font(.system(size: 9)).foregroundStyle(Ink.muted)
            .accessibilityHidden(true)
    }

    private var host: some View {
        Button { pane.open("/") } label: {
            HStack(spacing: 8) {
                Image(systemName: endpoint.host == nil ? "desktopcomputer" : "terminal")
                if let route = endpoint.host?.ssh.thunderbolt {
                    Label("Thunderbolt", systemImage: "bolt.fill")
                        .font(.system(size: size.points(10, 11, 12), weight: .medium))
                        .foregroundStyle(Ink.link)
                        .fixedSize()
                        .help("Thunderbolt Bridge  ·  \(route.local) → \(route.peer)")
                } else if endpoint.host?.isThisMac == true {
                    Label("This Mac", systemImage: "desktopcomputer")
                        .font(.system(size: size.points(10, 11, 12), weight: .medium))
                        .fixedSize()
                        .help("SSH is connected to this Mac. Disconnect to use a local folder.")
                }
            }
        }
        .controlFocus()
        .accessibilityLabel("Open the root folder on \(endpoint.machine.displayPath)")
        .help("Open the root folder on \(endpoint.machine.displayPath)")
    }

    private func breadcrumb(_ crumb: (name: String, path: String)) -> some View {
        let current = crumb.path == endpoint.dir
        return Button { pane.open(crumb.path) } label: {
            Text(crumb.name.displayPath).fontWeight(current ? .semibold : .regular)
                .foregroundStyle(current ? Ink.text : Ink.secondary)
        }
        .controlFocus()
        .help(crumb.path.displayPath)
        .accessibilityAddTraits(current ? .isSelected : [])
    }

    private var footer: some View {
        let count = pane.visibleItems.count
        let selected = pane.displayedSelection.count
        return HStack(spacing: 5) {
            Text(!pane.hasListing ? "—" : count == 1 ? "1 item" : "\(count.formatted()) items")
                .accessibilityIdentifier(side.identifier("count"))
            if pane.hiddenCount > 0 {
                Button("· \(pane.hiddenCount.formatted()) hidden") { workspace.showHidden = true }
                    .help("Show hidden files")
                    .disabled(!pane.isReady)
            }
            Spacer(minLength: 4)
            if selected > 0 {
                Text("\(selected.formatted()) selected")
                    .fontWeight(.semibold).foregroundStyle(Ink.link)
                    .accessibilityIdentifier(side.identifier("selected"))
            }
            Spacer(minLength: 4)
            Button("All", action: pane.selectAll)
                .foregroundStyle(count > 0 ? Ink.link : Ink.secondary)
                .accessibilityLabel("Select all, \(side.rawValue) pane")
                .disabled(!pane.isReady || count == 0)
            Button("None", action: pane.deselectAll)
                .foregroundStyle(selected > 0 ? Ink.link : Ink.secondary)
                .padding(.leading, 24)
                .accessibilityLabel("Deselect all, \(side.rawValue) pane")
                .disabled(!pane.isReady || selected == 0)
        }
        .font(.system(size: size.points(12, 12, 13)))
        .foregroundStyle(Ink.secondary)
        .buttonStyle(TotalStyle())
        .lineLimit(1)
        .padding(.horizontal, 25)
        .frame(height: size.statusHeight)
        .overlay(alignment: .top) { Hairline().padding(.horizontal, 17) }
    }
}

/// During a short load the old footer should remain pixel-identical even
/// though its buttons are already inactive for mouse, keyboard and VoiceOver.
private struct TotalStyle: ButtonStyle {
    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .fontWeight(.semibold)
            .opacity(configuration.isPressed ? 0.65 : 1)
            .overlay { FocusOutline() }
    }
}

private extension SyncEndpoint {
    var components: [(name: String, path: String)] {
        var prefix = ""
        return dir.split(separator: "/").map { name in
            prefix += "/" + name
            return (String(name), prefix)
        }
    }
}

// MARK: - SSH connection editor

struct ConnectionEditor: View {
    @Environment(Workspace.self) private var workspace
    let side: Side
    let focus: WorkspaceFocusBinding
    @AppStorage("preferThunderbolt") private var preferThunderbolt = true
    @State private var showDetails = false

    private var pane: FileBrowserViewModel { workspace.browser(side) }

    var body: some View {
        let issue = pane.connectError
        VStack(spacing: 0) {
            VStack(alignment: .leading, spacing: 18) {
                HStack(spacing: 16) {
                    Image(systemName: issue == nil ? "terminal" : "exclamationmark.triangle")
                        .font(.system(size: 22))
                        .foregroundStyle(issue == nil ? Ink.link : Ink.caution)
                        .frame(width: 50, height: 50)
                        .background(issue == nil ? Ink.selection : Ink.warningFill, in: .circle)
                        .accessibilityHidden(true)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(issue?.title ?? "Connect over SSH")
                            .font(.system(size: 21, weight: .semibold))
                            .lineLimit(2).truncationMode(.middle)
                            .accessibilityAddTraits(.isHeader)
                            .accessibilityIdentifier(side.identifier(issue == nil ? "title" : "issue"))
                        Text("\(side.rawValue) pane")
                            .foregroundStyle(Ink.secondary)
                    }
                }
                address
                Toggle("Prefer Thunderbolt when available", isOn: $preferThunderbolt)
                    .toggleStyle(.checkbox)
                    .controlFocus()
                    .accessibilityIdentifier(side.identifier("preferThunderbolt"))
                    .disabled(pane.isConnecting)
                    .help("Check for a direct Thunderbolt link when connecting by name. Enter an IP address to keep that route.")
                if let issue {
                    Text(issue.guidance)
                        .fixedSize(horizontal: false, vertical: true)
                    if !issue.detail.isEmpty {
                        DisclosureGroup("Details", isExpanded: $showDetails) {
                            ScrollView {
                                Text(issue.detail).font(.callout.monospaced()).textSelection(.enabled)
                                    .frame(maxWidth: .infinity, alignment: .leading)
                                    .padding(10)
                            }
                            .frame(height: 65)
                            .background(Ink.surface, in: .rect(cornerRadius: 8))
                        }
                        .controlFocus()
                        .accessibilityIdentifier(side.identifier("details"))
                    }
                } else {
                    Text("Use user@host or an alias from ~/.ssh/config.")
                    Label("Verify the host in Terminal first. Whisk uses your SSH keys and requires a connection without a password prompt.", systemImage: "lock")
                        .fixedSize(horizontal: false, vertical: true)
                }
            }
            .frame(maxWidth: .infinity, alignment: .leading)
            .padding(28)
            Hairline()
            HStack(spacing: 12) {
                if pane.isConnecting { ProgressView().controlSize(.small).accessibilityLabel("Connecting") }
                Spacer()
                Button("Cancel", action: pane.cancelConnect)
                    .buttonStyle(ActionStyle(.secondary))
                    .keyboardShortcut(.cancelAction)
                    .accessibilityIdentifier(side.identifier("cancel"))
                Button(issue == nil ? "Connect" : "Try Again") { pane.connect(preferThunderbolt: preferThunderbolt) }
                    .keyboardShortcut(.defaultAction)
                    .accessibilityIdentifier(side.identifier("connect"))
                    .buttonStyle(ActionStyle())
                    .disabled(pane.hostInput.isEmpty || pane.isConnecting)
            }
            .frame(height: 72)
            .padding(.horizontal, 28)
            .background(Ink.surface)
        }
        .font(.system(size: 14))
        .foregroundStyle(Ink.text)
        .frame(width: 574)
        .background(Ink.canvas)
        .clipShape(.rect(cornerRadius: 22))
        .overlay { RoundedRectangle(cornerRadius: 22).strokeBorder(Ink.edge.opacity(0.7)) }
        .shadow(color: .black.opacity(0.2), radius: 24, y: 12)
        .accessibilityElement(children: .contain)
        .accessibilityAddTraits(.isModal)
        .onChange(of: pane.connectError) {
            showDetails = false
            if let issue = pane.connectError {
                focus.wrappedValue = .address(side)
                announce(issue.localizedDescription)
            }
        }
    }

    private var address: some View {
        @Bindable var pane = pane
        return VStack(alignment: .leading, spacing: 10) {
            Text("SSH host or alias").font(.system(size: 13, weight: .semibold))
            HStack(spacing: 12) {
                Image(systemName: "terminal").foregroundStyle(Ink.link).accessibilityHidden(true)
                TextField("user@host or SSH alias", text: $pane.hostInput)
                    .font(.system(size: 15))
                    .textFieldStyle(.plain)
                    .focused(focus, equals: .address(side))
                    .accessibilityLabel("SSH address, \(side.rawValue) pane")
                    .accessibilityIdentifier(side.identifier("address"))
                    .task {
                        await Task.yield()
                        if !Task.isCancelled { focus.wrappedValue = .address(side) }
                    }
                    .onSubmit { if !pane.hostInput.isEmpty { pane.connect(preferThunderbolt: preferThunderbolt) } }
                    .disabled(pane.isConnecting)
            }
            .padding(.horizontal, 14)
            .frame(height: 42)
            .background(Ink.surface, in: .rect(cornerRadius: 10))
            .overlay {
                RoundedRectangle(cornerRadius: 10)
                    .strokeBorder(Ink.edge)
                    .allowsHitTesting(false)
                FocusOutline(active: focus.wrappedValue == .address(side), radius: 10, inset: 0)
            }
        }
    }
}
