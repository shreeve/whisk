import SwiftUI
import Sparkle
import UniformTypeIdentifiers

struct TransferWindow: View {
    @ObservedObject var model: TransferModel
    let updates: SPUUpdater
    @State private var options = false
    @State private var settings = false
    @State private var exclude = ""
    @State private var details = false

    var body: some View {
        VStack(spacing: 0) {
            HStack(spacing: 10) {
                WhiskBadge(size: 32)
                Text("Whisk").font(.system(size: 17, weight: .semibold))
                Spacer()
                Button {
                    if let text = model.request.command {
                        NSPasteboard.general.clearContents()
                        NSPasteboard.general.setString(text, forType: .string)
                    }
                } label: { Label("Copy Command", systemImage: "terminal") }
                .disabled(model.request.arguments == nil)
                Button { settings.toggle() } label: { Image(systemName: "gearshape").font(.title3) }
                    .accessibilityLabel("Settings").popover(isPresented: $settings) {
                        UpdateSettings(updates: updates).disabled(model.running)
                    }
            }.padding(.leading, 22).padding(.trailing, 20).frame(height: 58).background(.bar)
            Divider()
            HStack(spacing: 0) {
                LocationPane(location: $model.request.source, isSource: true, allowSSH: !model.request.destination.remote)
                Divider()
                LocationPane(location: $model.request.destination, isSource: false, allowSSH: !model.request.source.remote)
            }
            .frame(height: 242)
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
                    Toggle("Preserve unsafe symlinks", isOn: $model.request.unsafeLinks)
                    Text("Use only with trusted sources. These links may point outside the copy.")
                        .foregroundStyle(.secondary).font(.callout)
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
                        if !model.request.exclusions.isEmpty || model.request.unsafeLinks {
                            Text([model.request.exclusions.isEmpty ? "" : "Excluding " + model.request.exclusions.joined(separator: ", "),
                                  model.request.unsafeLinks ? "Unsafe links enabled" : ""].filter { !$0.isEmpty }.joined(separator: " · "))
                                .font(.caption).lineLimit(1)
                        }
                    }.foregroundStyle(.secondary)
                    Spacer()
                    Button(action: model.start) {
                        HStack { Text("Copy"); Image(systemName: "arrow.right") }
                    }
                    .buttonStyle(CopyButtonStyle())
                    .keyboardShortcut(.defaultAction)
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
                        Button(model.success ? "Warnings" : "Details") { details.toggle() }
                            .popover(isPresented: $details) {
                                ScrollView { Text(model.log).textSelection(.enabled).frame(maxWidth:.infinity, alignment:.leading) }
                                    .padding().frame(width: 520, height: 240)
                            }
                    }
                }.padding(14)
            }
        }.frame(width: 680).fixedSize(horizontal: false, vertical: true)
        .onChange(of: options) { open in if !open { exclude = "" } }
    }
    func addExclusion() {
        guard CopyRequest.validName(exclude) else { return }
        if !model.request.exclusions.contains(exclude) { model.request.exclusions.append(exclude) }
        exclude = ""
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
                TextField("Remote path", text: $location.path).accessibilityLabel(title + " path")
                Text(isSource ? "Relative paths start in the remote home folder." : "End with / to copy into an existing folder.")
                    .font(.callout).foregroundStyle(.secondary)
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
    let updates: SPUUpdater
    @State private var automatic = true
    @State private var available = false
    var body: some View {
        VStack(spacing: 14) {
            WhiskBadge(size: 94)
            Text("Whisk " + (Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""))
                .font(.headline)
            Toggle("Automatically check for updates", isOn: $automatic)
                .onChange(of: automatic) { updates.automaticallyChecksForUpdates = $0 }
            Button("Check for Updates…") { updates.checkForUpdates() }.disabled(!available)
            Link("View the guide", destination: URL(string: "https://github.com/shreeve/whisk#readme")!)
        }.padding(22)
        .onReceive(updates.publisher(for: \.canCheckForUpdates)) { available = $0 }
        .onReceive(updates.publisher(for: \.automaticallyChecksForUpdates)) { automatic = $0 }
    }
}
