import SwiftUI

/// Renders the website screenshots from the app's own views.
/// Usage: capture STUDIO ARCHIVE SCRATCH WHISK.APP OUTPUT
@main struct Capture {
    @MainActor static func main() async throws {
        let args = CommandLine.arguments
        let output = URL(fileURLWithPath: args[5])
        _ = NSApplication.shared
        NSApp.applicationIconImage = NSWorkspace.shared.icon(forFile: args[4])
        let suite = "com.github.shreeve.whisk.capture"
        let defaults = UserDefaults(suiteName: suite)!
        defaults.removePersistentDomain(forName: suite)
        defer { defaults.removePersistentDomain(forName: suite) }
        let workspace = Workspace(leftPath: args[1], rightPath: args[2], defaults: defaults,
                                  recovery: RecoveryStore(root: URL(fileURLWithPath: args[3])))
        defer { workspace.stop() }
        try await wait { workspace.canPreview }

        func select(_ names: Set<String>) throws {
            workspace.source.deselectAll()
            let items = workspace.source.items.filter { names.contains($0.name) }
            guard items.count == names.count else { throw UserError("Missing fixture") }
            for item in items { workspace.source.toggle(item) }
        }
        func shoot(_ name: String, _ size: CGSize, _ view: some View) async throws {
            for theme in [AppTheme.light, .dark] {
                theme.apply()
                let rect = CGRect(origin: .zero, size: size)
                let window = NSWindow(contentRect: rect, styleMask: [.titled], backing: .buffered, defer: false)
                window.isReleasedWhenClosed = false
                let host = NSHostingView(rootView: view.environment(workspace).frame(width: size.width, height: size.height))
                window.contentView = host
                host.frame = rect
                window.makeFirstResponder(nil)
                try await Task.sleep(for: .milliseconds(600))
                host.layoutSubtreeIfNeeded()
                window.displayIfNeeded()
                let image = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(size.width) * 2, pixelsHigh: Int(size.height) * 2,
                                             bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                             colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
                image.size = size
                host.cacheDisplay(in: rect, to: image)
                let file = output.appending(path: "\(name)-\(theme.rawValue.lowercased()).png")
                try image.representation(using: .png, properties: [:])!.write(to: file)
                window.contentView = nil
                window.close()
            }
        }
        func review(_ name: String, extras: Bool) async throws {
            workspace.preview(direction: .leftToRight)
            try await wait { !workspace.isWorking }
            if extras, let kept = workspace.review {
                workspace.reviewExtras(kept, deleting: true)
                try await wait { !workspace.isWorking }
            }
            guard let review = workspace.review else { throw UserError(workspace.error ?? "No review") }
            print(name, review.summary.counts, review.summary.changes)
            try await shoot(name, CGSize(width: 844, height: 725), WhiskReviewSheet(review: review))
            workspace.dismissSheet(id: review.id)
            try await wait { workspace.canPreview }
        }

        let browser = CGSize(width: 1224, height: 760)
        try select(["Lake.png", "Music", "Shot list.txt"])
        try await shoot("copy", browser, ContentView())
        try select(["Artwork", "Layouts", "Field notes.md", "Lake.png"])
        try await shoot("sync", browser, ContentView())
        try await review("preview", extras: false)
        try await review("delete-extras", extras: true)
    }

    @MainActor static func wait(_ ready: () -> Bool) async throws {
        let deadline = ContinuousClock.now + .seconds(30)
        while !ready() {
            guard ContinuousClock.now < deadline else { throw UserError("Timed out") }
            try await Task.sleep(for: .milliseconds(20))
        }
    }
}
