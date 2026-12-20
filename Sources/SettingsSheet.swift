import SwiftUI

enum SettingsSection: String, CaseIterable {
    case general = "General", sync = "Sync", updates = "Updates", shortcuts = "Shortcuts", about = "About"

    var symbol: String {
        switch self {
        case .general: "gearshape"
        case .sync: "arrow.triangle.2.circlepath"
        case .updates: "square.and.arrow.down"
        case .shortcuts: "keyboard"
        case .about: "info.circle"
        }
    }
}

struct SettingsSheet: View {
    @Environment(Workspace.self) private var workspace
    @AppStorage("appTheme") private var theme: AppTheme = .system
    @Environment(\.dismiss) private var dismiss
    @AppStorage("showKeyboardFocus") private var showKeyboardFocus = false
    @State var section: SettingsSection = .general
    var onRequestCheck: () -> Void = {}

    private var version: String {
        Bundle.main.infoDictionary?["CFBundleShortVersionString"] as? String ?? "Development build"
    }

    var body: some View {
        VStack(spacing: 0) {
            header
            ScrollView {
                VStack(alignment: .leading, spacing: 16) {
                    switch section {
                    case .general: general
                    case .sync: sync
                    case .updates: updates
                    case .shortcuts: shortcuts
                    case .about: about
                    }
                }
                .frame(maxWidth: .infinity, alignment: .leading)
                .padding(.horizontal, 26)
                .padding(.vertical, 22)
            }
            .id(section)
        }
        .font(.system(size: 13))
        .foregroundStyle(Ink.text)
        .background(Ink.surface)
        .frame(width: 610, height: 564)
        .onExitCommand { dismiss() }
    }

    private var header: some View {
        VStack(spacing: 8) {
            Text("PairSync Settings")
                .font(.system(size: 15, weight: .semibold))
                .accessibilityAddTraits(.isHeader)
                .frame(maxWidth: .infinity, minHeight: 36)
                .overlay(alignment: .trailing) {
                    Button { dismiss() } label: { Text("Done").padding(.horizontal, 10) }
                        .keyboardShortcut(.defaultAction)
                        .buttonStyle(ToolStyle(tint: Ink.link))
                        .fontWeight(.semibold)
                        .accessibilityIdentifier("settings.done")
                }
            HStack(spacing: 10) {
                ForEach(SettingsSection.allCases, id: \.self) { tab in
                    let selected = section == tab
                    Button { section = tab } label: {
                        VStack(spacing: 6) {
                            Image(systemName: tab.symbol).font(.system(size: 18)).frame(height: 21)
                            Text(tab.rawValue).font(.system(size: 12, weight: selected ? .semibold : .regular))
                        }
                        .frame(maxWidth: .infinity, minHeight: 53)
                        .foregroundStyle(selected ? Ink.link : Ink.secondary)
                        .background(selected ? Ink.selection : .clear, in: .rect(cornerRadius: 12))
                        .contentShape(Rectangle())
                    }
                    .buttonStyle(.plain)
                    .controlFocus(radius: 13)
                    .accessibilityLabel(tab.rawValue)
                    .accessibilityIdentifier("settings.tab.\(tab.rawValue)")
                    .accessibilityAddTraits(selected ? .isSelected : [])
                }
            }
            .padding(.horizontal, 28)
        }
        .padding(.horizontal, 24)
        .padding(.vertical, 10)
        .background(ChromeBar())
        .overlay(alignment: .bottom) { Hairline() }
    }

    private var general: some View {
        @Bindable var workspace = workspace
        return VStack(alignment: .leading, spacing: 14) {
            HStack {
                heading("Appearance")
                Spacer()
                Toggle("Show keyboard focus", isOn: $showKeyboardFocus)
                    .toggleStyle(.switch)
                    .controlSize(.small)
                    .controlFocus()
                    .accessibilityIdentifier("settings.showKeyboardFocus")
                    .help("Show outlines during keyboard navigation. Using the mouse hides them.")
            }
            card {
                HStack(spacing: 12) {
                    ForEach(AppTheme.allCases, id: \.self) { style in
                        ThemeSample(theme: style, selected: theme == style)
                            .onTapGesture { theme = style }
                            .accessibilityHidden(true)
                    }
                }
                Picker("Appearance", selection: $theme) {
                    ForEach(AppTheme.allCases, id: \.self) { Text($0.rawValue) }
                }
                .labelsHidden().pickerStyle(.segmented)
                .buttonSizing(.flexible)
                .controlFocus(radius: 10)
                .accessibilityIdentifier("settings.theme")
            }
            heading("Browser")
            card {
                HStack {
                    Text("View size").fontWeight(.semibold)
                    Spacer()
                    Picker("View size", selection: $workspace.browserSize) {
                        ForEach(BrowserSize.allCases, id: \.self) { Text($0.rawValue).tag($0) }
                    }
                    .labelsHidden().pickerStyle(.segmented)
                    .buttonSizing(.flexible)
                    .frame(width: 263)
                    .controlFocus(radius: 10)
                    .accessibilityIdentifier("settings.viewSize")
                }
                Hairline()
                option("Confirm before copying new items",
                       "Show selected names before copying. Existing items still get a sync preview.",
                       $workspace.confirmNewCopies, id: "confirmNewCopies")
                Hairline()
                option("Show hidden files", "⇧⌘. toggles both panes. Whole folders always include hidden items.",
                       $workspace.showHidden, id: "showHidden")
            }
            card {
                HStack {
                    Label("Recovery files", systemImage: "folder").fontWeight(.semibold)
                    Spacer()
                    Button("Show in Finder") { workspace.showRecoveryFiles() }
                        .buttonStyle(ActionStyle(.secondary, height: 30))
                        .accessibilityIdentifier("settings.recovery")
                }
            }
        }
    }

    private var sync: some View {
        @Bindable var workspace = workspace
        return VStack(alignment: .leading, spacing: 15) {
            heading("File comparison")
            card {
                option("Compare file contents by checksum",
                       "Read both files to detect edits even when the size and modification time match.",
                       $workspace.checksum, id: "checksum")
                Hairline()
                option("Verify contents after transfer",
                       "Reread copied files on both sides to compare checksums. This can take time on large transfers.",
                       $workspace.verifyContents, id: "verifyContents")
            }
            heading("Transfers")
            card {
                option("Accelerate additions over SSH",
                       "Use parallel SFTP for eligible new files. Turn off to use rsync for every file.",
                       $workspace.parallelTransfers, id: "parallelTransfers")
                Hairline()
                option("Use Whisk on Thunderbolt",
                       "PairSync includes Whisk for fast copies over a verified cable. It can install a private helper in ~/.local/lib/pairsync on the other Mac.",
                       $workspace.useWhisk, id: "useWhisk")
                    .disabled(!workspace.parallelTransfers)
                Hairline()
                option("Use sparse files",
                       "Save disk space on long runs of zeros during sync, recovery, and undo. Turn off for files that need space reserved in advance.",
                       $workspace.sparseFiles, id: "sparseFiles")
                Hairline()
                option("Keep source items selected after a successful sync",
                       "Checks normally clear after a successful transfer. Interrupted transfers always keep them.",
                       $workspace.keepSelection, id: "keepSelection")
            }
            Label("PairSync saves affected destination items on this Mac, including those from SSH. Dated copies stay until you remove them. Manual deletions outside a sync aren’t saved.",
                  systemImage: "info.circle")
                .foregroundStyle(Ink.secondary).fixedSize(horizontal: false, vertical: true)
        }
    }

    private var updates: some View {
        @Bindable var updates = workspace.updates
        return VStack(alignment: .leading, spacing: 15) {
            heading("Software updates")
            card {
                if updates.available {
                    option("Check for updates automatically", "Check daily and ask before installing a new version.",
                           $updates.automaticChecks, id: "automaticChecks")
                    Hairline()
                }
                HStack {
                    Text("PairSync \(version)").fontWeight(.semibold)
                    Spacer()
                    if updates.available {
                        Button {
                            onRequestCheck()
                            dismiss()
                        } label: {
                            Label("Check for Updates…", systemImage: "arrow.clockwise")
                        }
                        .buttonStyle(ActionStyle(.secondary, height: 32))
                        .disabled(!updates.readyToCheck)
                        .accessibilityIdentifier("settings.check")
                    }
                }
                if !updates.available {
                    Text("Automatic updates are available in the signed distribution build.")
                        .foregroundStyle(Ink.secondary)
                }
            }
            if updates.available {
                Text("Installation waits for active previews, transfers, and restores to finish.")
                    .foregroundStyle(Ink.secondary)
            }
            Text("Update rsync separately through Homebrew or MacPorts.").foregroundStyle(Ink.secondary)
        }
    }

    private var shortcuts: some View {
        VStack(alignment: .leading, spacing: 15) {
            card {
                shortcut("Action", "Left / →", "Right / ←")
                    .fontWeight(.semibold)
                Hairline()
                shortcut("Preview Sync", "⇧⌘S", "⌥⌘S")
                shortcut("Focus pane", "⌘1", "⌘2")
                shortcut("Connect or disconnect SSH", "⇧⌘K", "⌥⌘K")
                shortcut("Select all visible", "⇧⌘A", "⌥⌘A")
                shortcut("Deselect all", "⇧⌘N", "⌥⌘N")
            }
            card {
                shortcut("Quick sync", "", "⌥-click Sync")
                shortcut("Smaller or larger view", "⌘−", "⌘+")
                shortcut("Toggle a check", "", "Space")
                shortcut("Open a folder or preview a file", "", "Return")
                shortcut("Go to the enclosing folder", "", "⌘↑")
                shortcut("Quick Look", "", "⌘Y")
                shortcut("Filter preview", "", "⌘F")
                shortcut("Undo last sync", "", "⌥⌘Z")
                shortcut("Cancel or dismiss", "", "Esc")
            }
            Text("Option-click skips review for ordinary copies. Matching files can be overwritten immediately. Deletions and type replacements still require approval.")
            Text("Shift-click or use ⇧↑ and ⇧↓ for a range. Hold ⌘ with Shift to add another range. ⌘A selects all visible items in the focused pane.")
        }
        .fixedSize(horizontal: false, vertical: true)
    }

    private func shortcut(_ label: String, _ left: String, _ right: String) -> some View {
        HStack {
            Text(label)
            Spacer()
            Text(left).foregroundStyle(Ink.secondary)
            Text(right).foregroundStyle(Ink.secondary).frame(width: 130, alignment: .trailing)
        }
    }

    private var about: some View {
        VStack(spacing: 12) {
            Image(nsImage: NSApp.applicationIconImage).resizable().frame(width: 110, height: 110)
                .accessibilityHidden(true)
            Text("PairSync").font(.system(size: 23, weight: .semibold))
            Text("Version \(version)").foregroundStyle(Ink.secondary)
            card {
                HStack {
                    Text("Installed rsync").fontWeight(.semibold)
                    Spacer()
                    Text(rsyncTool).foregroundStyle(Ink.secondary).textSelection(.enabled)
                }
                if rsyncTool == "/usr/bin/rsync" {
                    Text("Install rsync 3 with Homebrew or MacPorts.").foregroundStyle(Ink.caution)
                }
            }
            .padding(.top, 12)
            Text("For SSH, enter user@host or a config alias. Verify the host fingerprint in Terminal first. PairSync requires a login without password prompts.")
                .foregroundStyle(Ink.secondary).fixedSize(horizontal: false, vertical: true)
        }
        .frame(maxWidth: .infinity)
    }

    private func heading(_ title: String) -> some View {
        Text(title).font(.system(size: 14, weight: .semibold)).accessibilityAddTraits(.isHeader)
    }

    private func card<Content: View>(@ViewBuilder content: () -> Content) -> some View {
        VStack(alignment: .leading, spacing: 12, content: content)
            .padding(.horizontal, 17).padding(.vertical, 13)
            .frame(maxWidth: .infinity, alignment: .leading)
            .background(Ink.canvas, in: .rect(cornerRadius: 13))
            .overlay { RoundedRectangle(cornerRadius: 13).strokeBorder(Ink.line).allowsHitTesting(false) }
    }

    private func option(_ title: String, _ detail: String, _ binding: Binding<Bool>, id: String) -> some View {
        HStack(spacing: 14) {
            VStack(alignment: .leading, spacing: 5) {
                Text(title).fontWeight(.semibold)
                Text(detail).foregroundStyle(Ink.secondary).fixedSize(horizontal: false, vertical: true)
            }
            .accessibilityHidden(true)
            Spacer(minLength: 4)
            Toggle(title, isOn: binding)
                .labelsHidden().toggleStyle(.switch)
                .controlFocus(radius: 16)
                .accessibilityLabel(title)
                .accessibilityHint(detail)
                .accessibilityIdentifier("settings.\(id)")
        }
    }
}

private struct ThemeSample: View {
    let theme: AppTheme
    let selected: Bool

    var body: some View {
        HStack(spacing: 0) {
            ForEach([true, false], id: \.self) { left in
                let dark = theme == .dark || (theme == .system && !left)
                VStack(spacing: 4) {
                    Rectangle().fill(.primary.opacity(0.08)).frame(height: 11)
                    ForEach(0..<2, id: \.self) { index in
                        HStack(spacing: 4) {
                            Image(systemName: "folder.fill").foregroundStyle(.cyan).font(.system(size: 9))
                            Capsule().fill(.primary.opacity(0.26)).frame(height: 3)
                        }
                        .padding(.horizontal, 6).frame(height: 13)
                        .background(index == 0 && left ? Color.blue.opacity(0.2) : .clear)
                        .padding(.horizontal, 4)
                    }
                    Spacer(minLength: 0)
                }
                .background(dark ? Color(white: 0.18) : Color.white)
                .environment(\.colorScheme, dark ? .dark : .light)
            }
        }
        .frame(height: 54)
        .padding(6)
        .background(Color.blue.opacity(0.21), in: .rect(cornerRadius: 8))
        .overlay {
            RoundedRectangle(cornerRadius: 8)
                .strokeBorder(selected ? Ink.accent : Ink.line, lineWidth: selected ? 2 : 1)
        }
        .contentShape(Rectangle())
    }
}
