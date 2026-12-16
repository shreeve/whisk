import Sparkle
import SwiftUI

@main
struct WhiskApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        Window("Whisk", id: "whisk") {
            UpdateView(updates: delegate.updates.updater)
        }
        .windowResizability(.contentSize)
        .windowStyle(.hiddenTitleBar)
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") { delegate.updates.updater.checkForUpdates() }
            }
        }
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate {
    let updates = SPUStandardUpdaterController(
        startingUpdater: false, updaterDelegate: nil, userDriverDelegate: nil
    )

    func applicationDidFinishLaunching(_ notification: Notification) {
        updates.startUpdater()
    }

    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}

struct UpdateView: View {
    let updates: SPUUpdater
    @State private var automatic = true
    @State private var available = false
    private let version = Bundle.main.object(forInfoDictionaryKey: "CFBundleShortVersionString") as? String ?? ""

    var body: some View {
        VStack(spacing: 14) {
            Image(nsImage: NSApp.applicationIconImage)
                .resizable().frame(width: 94, height: 94)
            Text("Whisk").font(.system(size: 30, weight: .semibold))
            Text("Version \(version)").foregroundStyle(.secondary).padding(.top, -10)
            Text("To get started, run **`whisk --help`** in Terminal.")
            Link("View the guide", destination: URL(string: "https://github.com/shreeve/whisk#readme")!)
            Divider().padding(.vertical, 4)
            Toggle("Automatically check for updates", isOn: $automatic)
                .onChange(of: automatic) { updates.automaticallyChecksForUpdates = $0 }
            Button("Check for Updates…") { updates.checkForUpdates() }
                .disabled(!available).keyboardShortcut(.defaultAction)
        }
        .frame(width: 328)
        .padding(28)
        .onReceive(updates.publisher(for: \.canCheckForUpdates)) { available = $0 }
        .onReceive(updates.publisher(for: \.automaticallyChecksForUpdates)) { automatic = $0 }
    }
}
