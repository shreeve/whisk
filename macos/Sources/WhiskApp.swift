import Observation
import Sparkle
import SwiftUI

/// Quitting stops a transfer cleanly, and only after asking.
@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    static weak var workspace: Workspace?

    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard let workspace = Self.workspace, workspace.isWorking, !workspace.activity.isPreparing else { return .terminateNow }
        if workspace.activity == .transferring {
            let alert = NSAlert()
            let action = workspace.transfer?.intent == .copy ? "copying" : "syncing"
            alert.messageText = "Whisk is still \(action). Stop and quit?"
            alert.informativeText = "Finished files stay in place. Run it again later to copy the rest."
            alert.addButton(withTitle: "Keep Going")
            alert.addButton(withTitle: "Stop and Quit")
            guard alert.runModal() == .alertSecondButtonReturn else { return .terminateCancel }
            workspace.cancel()
        }
        // Wait for the engine to remove the file it was writing.
        Task {
            while workspace.isWorking { try? await Task.sleep(for: .milliseconds(50)) }
            sender.reply(toApplicationShouldTerminate: true)
        }
        return .terminateLater
    }
}

@main
struct WhiskMain: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate
    @State private var workspace: Workspace
    @AppStorage("appTheme") private var theme: AppTheme = .system

    init() {
        PairSyncImport.runIfNeeded()
        let workspace = Workspace()
        AppDelegate.workspace = workspace
        _workspace = State(initialValue: workspace)
    }

    var body: some Scene {
        Window("Whisk", id: "main") {
            ContentView()
                .environment(workspace)
                .modifier(KeyboardFocus())
                // Closing the only window quits. Leave that to Quit, which asks.
                .windowDismissBehavior([.transferring, .stopping].contains(workspace.activity) ? .disabled : .automatic)
                .onAppear { workspace.updates.start() }
                .onChange(of: theme, initial: true) { theme.apply() }
                .onReceive(NotificationCenter.default.publisher(for: NSApplication.willTerminateNotification)) { _ in
                    workspace.stop()
                }
        }
        .defaultSize(width: 1224, height: 760)
        .windowStyle(.hiddenTitleBar)
        .commands { WhiskCommands(workspace: workspace) }
    }
}

struct WhiskCommands: Commands {
    @Bindable var workspace: Workspace
    @FocusedValue(\.paneFocus) private var paneFocus

    var body: some Commands {
        CommandGroup(after: .appInfo) {
            if workspace.updates.available {
                Button("Check for Updates…") { workspace.updates.check() }
                    .disabled(!workspace.updates.canCheck)
                    .accessibilityIdentifier("checkForUpdates")
            }
        }
        CommandGroup(replacing: .appSettings) {
            Button("Settings…") { workspace.showingSettings = true }
                .keyboardShortcut(",")
                .disabled(workspace.locked)
        }
        CommandGroup(before: .toolbar) {
            Menu("View Size") {
                Picker("View Size", selection: $workspace.browserSize) {
                    ForEach(BrowserSize.allCases, id: \.self) { size in
                        Text(size.rawValue).tag(size)
                    }
                }
                .pickerStyle(.inline)
                .labelsHidden()
            }
            .disabled(workspace.locked)
            Button("Smaller") { workspace.browserSize = workspace.browserSize.smaller }
                .keyboardShortcut("-")
                .disabled(workspace.locked || workspace.browserSize == .small)
            Button("Larger") { workspace.browserSize = workspace.browserSize.larger }
                .keyboardShortcut("+")
                .disabled(workspace.locked || workspace.browserSize == .large)
            Divider()
            Toggle("Show Hidden Files", isOn: $workspace.showHidden)
                .keyboardShortcut(".", modifiers: [.command, .shift])
                .disabled(workspace.locked)
            Divider()
        }
        CommandMenu("Selection") {
            ForEach([Side.left, .right], id: \.self) { side in
                Button("Focus \(side.rawValue) Pane") {
                    paneFocus?.wrappedValue = workspace.browser(side).editingConnection ? .address(side) : .files(side)
                }
                    .keyboardShortcut(side == .left ? "1" : "2")
                    .disabled(workspace.locked || paneFocus == nil)
            }
            Divider()
            selection(.left, all: true)
            selection(.right, all: true)
            Divider()
            selection(.left, all: false)
            selection(.right, all: false)
        }
        CommandMenu("Sync") {
            sync(.leftToRight)
            sync(.rightToLeft)
            Divider()
            Button("Copy Command") {
                guard let command = workspace.command else { return }
                NSPasteboard.general.clearContents()
                NSPasteboard.general.setString(command, forType: .string)
            }
            .disabled(!workspace.canPreview)
            .help("Copy what to type in Terminal to do the same")
            if !workspace.olderJobs.isEmpty { olderJobs }
        }
    }

    /// Whisk 0.4 keeps their files, but can no longer resume them.
    @ViewBuilder private var olderJobs: some View {
        Divider()
        Menu("Unfinished Jobs from Older Versions") {
            ForEach(workspace.olderJobs) { job in
                Menu("\(job.host ?? "This Mac"):\(job.destination.displayPath)") {
                    Button("Show Files in Finder") { workspace.showFiles(of: job) }.disabled(job.host != nil)
                    Button("Remove from List") { workspace.forget(job) }
                }
            }
        }
        .disabled(workspace.locked)
    }

    private func selection(_ side: Side, all: Bool) -> some View {
        let pane = workspace.browser(side)
        return Button("\(all ? "Select" : "Deselect") All – \(side.rawValue) Pane") {
            if all { pane.selectAll() } else { pane.deselectAll() }
        }
        .keyboardShortcut(all ? "a" : "n", modifiers: [.command, side == .left ? .shift : .option])
        .disabled(workspace.locked || !pane.isReady || (all ? pane.visibleItems.isEmpty : pane.selection.isEmpty))
    }

    private func sync(_ direction: SyncDirection) -> some View {
        Button("Preview Sync \(direction.arrow)…") {
            workspace.preview(direction: direction)
        }
        .keyboardShortcut("s", modifiers: [.command, direction == .leftToRight ? .shift : .option])
        .disabled(!workspace.canPreview)
    }
}

// MARK: - App updates

/// One updater for the window's lifetime. Packaged apps carry the feed, including development builds.
@MainActor @Observable
final class AppUpdates: NSObject, SPUUpdaterDelegate {
    private weak var workspace: Workspace?
    @ObservationIgnored private var observation: NSKeyValueObservation?
    @ObservationIgnored private var pendingInstall: (() -> Void)?
    private var controller: SPUStandardUpdaterController?
    private var ready = false
    private(set) var installing = false

    var available: Bool { controller != nil }
    var readyToCheck: Bool { ready && !installing }
    var canCheck: Bool { readyToCheck && workspace?.locked == false }
    var automaticChecks = false {
        didSet { controller?.updater.automaticallyChecksForUpdates = automaticChecks }
    }

    init(workspace: Workspace) {
        self.workspace = workspace
    }

    func start() {
        guard controller == nil, Bundle.main.object(forInfoDictionaryKey: "SUFeedURL") != nil else { return }
        let controller = SPUStandardUpdaterController(
            startingUpdater: false, updaterDelegate: self, userDriverDelegate: nil)
        automaticChecks = controller.updater.automaticallyChecksForUpdates
        self.controller = controller
        observation = controller.updater.observe(\.canCheckForUpdates, options: [.initial, .new]) { [weak self] _, change in
            let value = change.newValue == true
            Task { @MainActor in self?.ready = value }
        }
        controller.startUpdater()
    }

    func check() {
        guard canCheck else { return }
        controller?.checkForUpdates(nil)
    }

    func updater(_ updater: SPUUpdater, mayPerform updateCheck: SPUUpdateCheck) throws {
        guard workspace?.locked == false else { throw UserError("Finish the current task before checking for updates.") }
    }

    // A transfer may have started after the update window opened. Hold Sparkle's
    // continuation until the operation and any resulting alert have finished.
    func updater(_ updater: SPUUpdater, shouldPostponeRelaunchForUpdate item: SUAppcastItem,
                 untilInvokingBlock installHandler: @escaping () -> Void) -> Bool {
        postponeIfBusy(installHandler)
    }

    func postponeIfBusy(_ installHandler: @escaping () -> Void) -> Bool {
        guard let workspace, workspace.locked else { return false }
        pendingInstall = installHandler
        resumeWhenIdle()
        return true
    }

    private func resumeWhenIdle() {
        guard let workspace, let install = pendingInstall else { return }
        let busy = withObservationTracking { workspace.locked } onChange: { [weak self] in
            Task { @MainActor in self?.resumeWhenIdle() }
        }
        if !busy {
            pendingInstall = nil
            install()
        }
    }

    func updaterWillRelaunchApplication(_ updater: SPUUpdater) {
        installing = true
    }

    func updater(_ updater: SPUUpdater, didFinishUpdateCycleFor updateCheck: SPUUpdateCheck, error: Error?) {
        pendingInstall = nil
        if error != nil { installing = false }
    }
}
