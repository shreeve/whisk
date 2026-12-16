import Sparkle
import SwiftUI

@main
struct WhiskApp: App {
    @NSApplicationDelegateAdaptor(AppDelegate.self) private var delegate

    var body: some Scene {
        Window("Whisk", id: "whisk") {
            TransferWindow(model: delegate.model, updates: delegate.updates.updater)
        }
        .windowResizability(.contentSize)
        .windowStyle(.hiddenTitleBar)
        .commands {
            CommandGroup(after: .appInfo) {
                Button("Check for Updates…") { delegate.check() }
            }
        }
    }
}

@MainActor
final class AppDelegate: NSObject, NSApplicationDelegate, SPUUpdaterDelegate {
    let model = TransferModel()
    lazy var updates = SPUStandardUpdaterController(
        startingUpdater: false, updaterDelegate: self, userDriverDelegate: nil
    )
    func applicationDidFinishLaunching(_ notification: Notification) {
        updates.startUpdater()
    }
    func check() {
        if !model.running { updates.updater.checkForUpdates() }
    }
    func updater(_ updater: SPUUpdater, shouldPostponeRelaunchForUpdate item: SUAppcastItem,
                 untilInvokingBlock installHandler: @escaping () -> Void) -> Bool {
        guard model.running else { return false }
        model.afterTransfer = installHandler
        return true
    }
    func applicationShouldTerminate(_ sender: NSApplication) -> NSApplication.TerminateReply {
        guard model.running else { return .terminateNow }
        model.afterTransfer = { sender.reply(toApplicationShouldTerminate: true) }
        model.stop()
        return .terminateLater
    }
    func applicationShouldTerminateAfterLastWindowClosed(_ sender: NSApplication) -> Bool { true }
}
