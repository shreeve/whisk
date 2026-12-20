import SwiftUI
import Sparkle
import UniformTypeIdentifiers

struct TransferWindow: View {
    @ObservedObject var model: TransferModel
    let updates: SPUUpdater?
    @StateObject private var focusInput = FocusInput()
    @State private var copy = false
    @State private var settings = false

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 12) {
                WhiskBadge(size: 32)
                Text("Whisk").font(.system(size: 17, weight: .semibold))
                Spacer()
                Picker("Workspace", selection: $copy) {
                    Text("Folders").tag(false)
                    Text("Copy & SSH").tag(true)
                }
                .pickerStyle(.segmented).labelsHidden().fixedSize()
                Button { settings.toggle() } label: { Image(systemName: "gearshape").font(.title3) }
                    .accessibilityLabel("Settings").keyboardShortcut(",")
                    .popover(isPresented: $settings) {
                        UpdateSettings(updates: updates).modifier(KeyboardFocus())
                    }
            }
            .overlay {
                if copy {
                    Button {
                        if let text = model.request.command {
                            NSPasteboard.general.clearContents()
                            NSPasteboard.general.setString(text, forType: .string)
                        }
                    } label: { Label("Copy Command", systemImage: "terminal") }
                    .disabled(model.request.arguments == nil)
                } else {
                    HStack(spacing: 10) {
                        direction(reversed: true)
                        Button("Preview Sync…") { model.preview(.sync) }
                            .buttonStyle(.borderedProminent).controlSize(.large)
                            .keyboardShortcut(.return, modifiers: .command)
                            .help("Review changes to the entire destination folder. Keep extra items.")
                            .disabled(model.pair.job(.sync) == nil)
                        direction(reversed: false)
                    }.environment(\.layoutDirection, .leftToRight)
                }
            }
            .disabled(model.running || model.review != nil)
            .padding(.horizontal, 22).frame(height: 62).background(.bar)
            Divider()
            if copy {
                CopyWorkspace(model: model)
            } else {
                FolderWorkspace(model: model)
            }
        }
        .frame(minWidth: 820, idealWidth: 1000, minHeight: 540, idealHeight: 650)
        .onChange(of: copy) { _ in model.clearResult() }
        .modifier(KeyboardFocus())
        .environmentObject(focusInput)
    }

    private func direction(reversed: Bool) -> some View {
        let selected = model.pair.reversed == reversed
        let label = reversed ? "From right to left" : "From left to right"
        return Button { model.pair.reversed = reversed } label: {
            Image(systemName: reversed ? "arrow.left" : "arrow.right")
                .font(.system(size: 16, weight: .semibold))
                .frame(width: 34, height: 34)
                .foregroundStyle(selected ? Color.accentColor : Color.secondary)
                .background(selected ? Color.accentColor.opacity(0.14) : Color.clear, in: Circle())
                .overlay(Circle().stroke(.quaternary))
        }
        .buttonStyle(.plain).accessibilityLabel(label).help(label)
        .accessibilityAddTraits(selected ? .isSelected : [])
        .keyboardShortcut(reversed ? .leftArrow : .rightArrow, modifiers: [.command, .option])
    }
}

private struct CopyWorkspace: View {
    @ObservedObject var model: TransferModel
    @State private var options = false
    @State private var exclude = ""
    @State private var details = false
    @State private var review: CopyReview?

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 0) {
                LocationPane(location: $model.request.source, isSource: true, allowSSH: !model.request.destination.remote)
                Divider()
                LocationPane(location: $model.request.destination, isSource: false, allowSSH: !model.request.source.remote)
            }
            .frame(minHeight: 242, maxHeight: .infinity)
            .overlay {
                Image(systemName: "arrow.right").font(.title2.weight(.semibold)).foregroundColor(.accentColor)
                    .frame(width: 42, height: 42).background(.regularMaterial, in: Circle())
                    .overlay(Circle().stroke(.quaternary)).shadow(color: .black.opacity(0.08), radius: 3)
            }
            .background(Color(nsColor: .textBackgroundColor))
            .disabled(model.running)
            Divider()
            if options && !model.running {
                VStack(alignment: .leading, spacing: 10) {
                    HStack {
                        TextField("Exclude an exact file or folder name", text: $exclude)
                            .onSubmit(addExclusion)
                        Button("Exclude", action: addExclusion).disabled(!CopyRequest.validName(exclude))
                    }
                    if !model.request.exclusions.isEmpty {
                        ScrollView(.horizontal) {
                            HStack {
                                ForEach(model.request.exclusions, id: \.self) { name in
                                    Button { model.request.exclusions.removeAll { $0 == name } }
                                    label: { Label(name, systemImage: "xmark.circle") }
                                    .help("Remove exclusion")
                                }
                            }
                        }
                    }
                }.padding(20)
                Divider()
            }
            HStack(spacing: 14) {
                if model.running {
                    ProgressView().controlSize(.small)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(model.status).fontWeight(.semibold)
                        Text(model.progress).foregroundStyle(.secondary).monospacedDigit()
                    }
                    Spacer()
                    Button("Stop", action: model.stop).keyboardShortcut(.cancelAction).disabled(model.stopping)
                } else {
                    Button { options.toggle() } label: {
                        Label("Options", systemImage: options ? "chevron.down" : "chevron.right")
                    }.buttonStyle(.plain).fontWeight(.semibold)
                    VStack(alignment: .leading, spacing: 3) {
                        Text(model.request.arguments == nil ? "Choose a source and destination" : "Creates " + model.request.target)
                            .lineLimit(1).truncationMode(.middle).help(model.request.target)
                        if !model.request.exclusions.isEmpty {
                            Text("Excluding " + model.request.exclusions.joined(separator: ", "))
                                .font(.caption).lineLimit(1)
                        }
                    }.foregroundStyle(.secondary)
                    Spacer()
                    Button { review = CopyReview(request: model.request) } label: {
                        HStack { Text("Review"); Image(systemName: "arrow.right") }
                    }
                    .buttonStyle(CopyButtonStyle())
                    .disabled(model.request.arguments == nil || !exclude.isEmpty)
                }
            }.padding(.horizontal, 22).frame(height: 70).background(.bar)
            if !model.running && !model.status.isEmpty {
                Divider()
                HStack {
                    Image(systemName: model.success ? "checkmark.circle" : "exclamationmark.triangle")
                        .foregroundStyle(model.success ? Color.green : Color.orange)
                    VStack(alignment: .leading, spacing: 4) {
                        Text(model.status).lineLimit(2).truncationMode(.middle).textSelection(.enabled)
                        if model.success {
                            Text(model.progress).font(.callout).foregroundStyle(.secondary).monospacedDigit()
                        }
                    }
                    Spacer()
                    if !model.log.isEmpty {
                        Button(model.success && model.skippedCount > 0 ? "\(model.skippedCount) skipped" : "Details") { details.toggle() }
                            .popover(isPresented: $details) {
                                ScrollView { Text(model.log).textSelection(.enabled).frame(maxWidth:.infinity, alignment:.leading) }
                                    .padding().frame(width: 520, height: 240).modifier(KeyboardFocus())
                            }
                    }
                }.padding(14)
            }
        }
        .sheet(item: $review) { snapshot in
            ReviewSheet(review: snapshot) {
                review = nil
                model.start(reviewed: snapshot.request)
            }.modifier(KeyboardFocus())
        }
        .onChange(of: options) { open in if !open { exclude = "" } }
    }
    func addExclusion() {
        guard CopyRequest.validName(exclude) else { return }
        if !model.request.exclusions.contains(exclude) { model.request.exclusions.append(exclude) }
        exclude = ""
    }
}

private struct CopyReview: Identifiable {
    let id = UUID()
    let request: CopyRequest
    let issue: String?

    init(request: CopyRequest) {
        self.request = request
        issue = request.localIssue
    }
}

private struct ReviewSheet: View {
    @Environment(\.dismiss) private var dismiss
    let review: CopyReview
    let copy: () -> Void

    var body: some View {
        let request = review.request
        VStack(alignment: .leading, spacing: 16) {
            Text("Review copy").font(.title2.bold())
            ViewThatFits(in: .vertical) {
                summary(request)
                ScrollView { summary(request) }.frame(height: 310)
            }.frame(maxHeight: 310).fixedSize(horizontal: false, vertical: true)
            Divider()
            HStack {
                Spacer()
                Button("Cancel") { dismiss() }.keyboardShortcut(.cancelAction)
                Button(action: copy) {
                    HStack { Text("Copy"); Image(systemName: "arrow.right") }
                }.buttonStyle(CopyButtonStyle()).disabled(review.issue != nil)
            }
        }
        .padding(24).frame(width: 500)
    }

    private func summary(_ request: CopyRequest) -> some View {
        VStack(alignment: .leading, spacing: 14) {
            endpoint("From", request.source, request.source.displayPath)
            endpoint("Create on", request.destination, request.targetPath)
            if let issue = review.issue {
                Label(issue, systemImage: "exclamationmark.triangle").foregroundStyle(.orange)
            } else {
                Text("Whisk stops if the destination already exists.").foregroundStyle(.secondary)
            }
            if request.source.remote || request.destination.remote {
                Text("Whisk checks remote paths after you click Copy. It may install or update ~/.local/bin/whisk on the SSH host.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            if !request.exclusions.isEmpty {
                Text("Exclude " + request.exclusions.joined(separator: ", "))
            }
        }
        .frame(maxWidth: .infinity, alignment: .leading)
        .fixedSize(horizontal: false, vertical: true)
        .textSelection(.enabled)
    }

    private func endpoint(_ title: String, _ location: Location, _ path: String) -> some View {
        let machine = location.remote ? location.host + (location.absolute ? " · Absolute" : " · Home") : "This Mac"
        return VStack(alignment: .leading, spacing: 5) {
            Label(title + " " + machine, systemImage: location.remote ? "terminal" : "laptopcomputer")
                .font(.headline)
            Text(verbatim: path).font(.system(.body, design: .monospaced))
        }
    }
}

private struct CopyButtonStyle: ButtonStyle {
    @Environment(\.isEnabled) private var enabled

    func makeBody(configuration: Configuration) -> some View {
        configuration.label
            .fontWeight(.medium)
            .foregroundStyle(.white)
            .frame(width: 110, height: 28)
            .background(Color.blue.gradient, in: RoundedRectangle(cornerRadius: 7, style: .continuous))
            .contentShape(Rectangle())
            .brightness(configuration.isPressed ? -0.1 : 0)
            .compositingGroup()
            .opacity(enabled ? 1 : 0.55)
    }
}

struct LocationPane: View {
    @Environment(\.isEnabled) private var enabled
    @Binding var location: Location
    let isSource: Bool
    let allowSSH: Bool
    @State private var targeted = false
    var title: String { isSource ? "Source" : "Destination" }
    var body: some View {
        VStack(spacing: 9) {
            HStack {
                Text(title).fontWeight(.semibold).foregroundStyle(.secondary)
                Spacer()
                Menu {
                    Button("This Mac") { if location.remote { location = Location() } }
                    Button("SSH") { if !location.remote { location = Location(remote:true) } }.disabled(!allowSSH)
                } label: {
                    Label(location.remote ? "SSH" : "This Mac", systemImage: location.remote ? "terminal" : "laptopcomputer")
                }.fixedSize().accessibilityLabel(title + " location")
            }
            Spacer(minLength: 0)
            if location.remote {
                TextField("SSH host or user@host", text: $location.host).accessibilityLabel(title + " SSH host")
                Picker("Remote path", selection: $location.absolute) {
                    Text("Home (~/)").tag(false)
                    Text("Absolute (/)").tag(true)
                }.labelsHidden().pickerStyle(.segmented).accessibilityLabel(title + " path base")
                TextField(location.absolute ? "/path/to/folder" : "Path in remote home", text: $location.path)
                    .accessibilityLabel(title + " path")
                if let issue = location.pathIssue(isSource: isSource) {
                    Text(issue).font(.callout).foregroundStyle(.orange)
                } else {
                    Text(isSource ? (location.absolute ? "Starts at the remote filesystem root." : "Starts in the SSH account’s home folder.") :
                            "End with / to copy into an existing folder.")
                        .font(.callout).foregroundStyle(.secondary)
                }
            } else {
                Image(nsImage: location.path.isEmpty ? NSWorkspace.shared.icon(for: .folder) :
                        NSWorkspace.shared.icon(forFile: (location.path as NSString).expandingTildeInPath))
                    .resizable().frame(width: 56, height: 56)
                Text(location.path.isEmpty ? (isSource ? "Drop a file or folder" : "Drop a folder") : (location.path as NSString).lastPathComponent)
                    .font(.system(size: 18, weight: .semibold)).lineLimit(1).truncationMode(.middle)
                TextField(isSource ? "Local path" : "Folder or new path", text: $location.path)
                    .accessibilityLabel(title + " path").textFieldStyle(.plain).multilineTextAlignment(.center)
                    .foregroundStyle(.secondary)
                Button(isSource ? "Choose file or folder…" : "Choose folder…", action: choose).buttonStyle(.link)
            }
            Spacer(minLength: 0)
        }
        .padding(.horizontal, 30).padding(.vertical, 16).frame(maxWidth: .infinity)
        .contentShape(Rectangle())
        .background(targeted ? Color.accentColor.opacity(0.12) : Color.clear)
        .dropDestination(for: URL.self) { urls, _ in
            guard enabled, urls.count == 1, let url = urls.first else { return false }
            return select(url)
        } isTargeted: { targeted = $0 }
    }
    func select(_ url: URL) -> Bool {
        guard url.isFileURL, isSource || (try? url.resourceValues(forKeys: [.isDirectoryKey]).isDirectory) == true else { return false }
        let path = url.path
        location = Location(path: path + (isSource || path.hasSuffix("/") ? "" : "/"))
        return true
    }
    func choose() {
        let panel = NSOpenPanel()
        panel.canChooseDirectories = true
        panel.canChooseFiles = isSource
        panel.allowsMultipleSelection = false
        if panel.runModal() == .OK, let url = panel.url { _ = select(url) }
    }
}

struct UpdateSettings: View {
    let updates: SPUUpdater?
    @AppStorage("showKeyboardFocus") private var showKeyboardFocus = false
    @State private var automatic = true
    @State private var available = false
    var body: some View {
        VStack(spacing: 14) {
            WhiskBadge(size: 94)
            Text("Whisk " + (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""))
                .font(.headline)
            Toggle("Show keyboard focus", isOn: $showKeyboardFocus)
            if let updates {
                Group {
                    Toggle("Automatically check for updates", isOn: $automatic)
                        .onChange(of: automatic) { updates.automaticallyChecksForUpdates = $0 }
                    Button("Check for Updates…") { updates.checkForUpdates() }.disabled(!available)
                }
                .onReceive(updates.publisher(for: \.canCheckForUpdates)) { available = $0 }
                .onReceive(updates.publisher(for: \.automaticallyChecksForUpdates)) { automatic = $0 }
            } else {
                Text("Updates are disabled in preview builds.")
                    .font(.callout).foregroundStyle(.secondary)
            }
            Link("View the guide", destination: URL(string: "https://shreeve.github.io/whisk/")!)
        }.padding(22)
    }
}
