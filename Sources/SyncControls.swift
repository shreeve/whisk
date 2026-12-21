import SwiftUI

struct SyncControls: View {
    @Environment(Workspace.self) private var workspace
    @Environment(\.accessibilityReduceMotion) private var reduceMotion
    @Environment(\.appearsActive) private var active
    @State private var optionDown = false
    let focus: WorkspaceFocusBinding

    private var size: BrowserSize { workspace.browserSize }
    private var direction: SyncDirection { workspace.direction }
    private var destination: FileBrowserViewModel { workspace.destination }
    private var shortLoad: Bool {
        [workspace.left, workspace.right].contains { $0.isLoading } &&
        ![workspace.left, workspace.right].contains { $0.showsLoadingIndicator || $0.loadError != nil }
    }

    var body: some View {
        if workspace.left.displayedEndpoint == workspace.right.displayedEndpoint, destination.remote == nil {
            Button { destination.chooseFolder() } label: {
                Label("Choose Destination…", systemImage: "folder")
            }
            .buttonStyle(ActionStyle(height: min(38, size.buttonHeight)))
            .accessibilityIdentifier("chooseDestination")
            .help("Both panes show the same folder. Choose another folder to start.")
        } else {
            let selection = workspace.selectionSummary
            HStack(spacing: 10) {
                arrow(.rightToLeft)
                previewButton(intent: selection.intent, count: selection.count, quick: optionDown && workspace.canPreview)
                arrow(.leftToRight)
            }
            .environment(\.layoutDirection, .leftToRight)
            .onModifierKeysChanged(mask: .option) { _, modifiers in
                optionDown = active && modifiers.contains(.option)
            }
            .onChange(of: active) { if !active { optionDown = false } }
        }
    }

    private func arrow(_ choice: SyncDirection) -> some View {
        let selected = choice == direction
        let target = choice == .leftToRight ? workspace.right : workspace.left
        return Button { workspace.chooseDirection(choice) } label: {
            Image(systemName: choice.symbol)
                .font(.system(size: 16, weight: selected ? .bold : .medium))
                .frame(width: 36, height: 36)
                .background(selected ? Ink.selection : Color.clear, in: Circle())
        }
        .buttonStyle(ToolStyle(tint: selected ? Ink.link : Ink.secondary, height: 36, raised: true))
        .accessibilityIdentifier(choice.symbol)
        .accessibilityLabel("\(choice.label). To \(target.displayedEndpoint.label.displayPath)")
        .accessibilityAddTraits(selected ? .isSelected : [])
        .help("Set direction to \(target.displayedEndpoint.label.displayPath)")
    }

    private var quickHint: String {
        "Option-click to apply additions immediately. Changes to existing items require review."
    }

    private func previewButton(intent: SyncIntent, count: Int, quick: Bool) -> some View {
        let copy = intent == .copy
        let title = intent.actionTitle(count: count, quick: quick || (copy && !workspace.confirmNewCopies))
        let route = "To \(destination.displayedEndpoint.label.displayPath)"
        let hint = copy ? "Option-click skips confirmation. Existing items require review."
            : "Preview Sync \(direction.arrow) (\(direction.shortcut))\n\(quickHint)"
        func perform(quick: Bool) {
            if copy { workspace.copySelection(skippingConfirmation: quick) }
            else if quick { workspace.syncNow() }
            else { workspace.preview() }
        }
        return Button {
            // A stale modifier must never turn a normal click into an overwrite.
            let event = NSApp.currentEvent
            let mouse = event?.type == .leftMouseDown || event?.type == .leftMouseUp
            perform(quick: mouse && event?.modifierFlags.contains(.option) == true)
        } label: {
            Text(title).minimumScaleFactor(0.8).frame(width: 158)
        }
        .buttonStyle(ActionStyle(quick ? .quick : .primary, height: max(36, size.buttonHeight), preserveColorWhileLoading: shortLoad))
        .animation(reduceMotion ? nil : .easeInOut(duration: 0.1), value: optionDown)
        .accessibilityIdentifier("sync.preview")
        .accessibilityLabel("\(title). \(direction.label). \(route).")
        .accessibilityHint(hint)
        .accessibilityAction(named: copy ? "Copy Now" : "Sync Now") { perform(quick: true) }
        .help("\(route)\n\(hint)")
        .focused(focus, equals: .action)
        .disabled(!workspace.canPreview)
    }
}
