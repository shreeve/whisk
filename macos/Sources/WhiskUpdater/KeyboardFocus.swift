import SwiftUI

/// One modality for a workspace and its presentations. A sheet inherits the
/// opening gesture and the parent retains the gesture that closed the sheet.
@MainActor
final class FocusInput: ObservableObject {
    @Published private var keyboard = false
    private let scopes = NSHashTable<NSView>.weakObjects()
    private var monitor: Any?

    func visible(enabled: Bool) -> Bool { enabled && keyboard }

    func receive(_ type: NSEvent.EventType, keyCode: UInt16 = 0,
                 modifiers: NSEvent.ModifierFlags = [], editing: Bool = false) {
        switch type {
        case .leftMouseDown, .rightMouseDown, .otherMouseDown:
            if keyboard { keyboard = false }
        case .keyDown:
            // Tab (including Shift-Tab), Escape, shortcuts, and control navigation.
            let navigation = [36, 49, 76, 115, 116, 119, 121, 123, 124, 125, 126].contains(keyCode)
            guard keyCode == 48 || keyCode == 53 || modifiers.contains(.command) || (!editing && navigation)
            else { return }
            if !keyboard { keyboard = true }
        default: break
        }
    }

    func register(_ view: NSView) {
        scopes.add(view)
        guard monitor == nil else { return }
        monitor = NSEvent.addLocalMonitorForEvents(matching: [
            .keyDown, .leftMouseDown, .rightMouseDown, .otherMouseDown
        ]) { [weak self] event in
            guard let self, let window = event.window ?? NSApp.keyWindow,
                  self.scopes.allObjects.contains(where: { $0.window === window }) else { return event }
            self.receive(event.type, keyCode: event.type == .keyDown ? event.keyCode : 0,
                         modifiers: event.modifierFlags, editing: window.firstResponder is NSText)
            return event
        }
    }

    deinit {
        if let monitor { NSEvent.removeMonitor(monitor) }
    }
}

private struct FocusScope: NSViewRepresentable {
    let input: FocusInput
    func makeNSView(context: Context) -> NSView {
        let view = NSView()
        input.register(view)
        return view
    }
    func updateNSView(_ view: NSView, context: Context) {}
}

struct KeyboardFocus: ViewModifier {
    @AppStorage("showKeyboardFocus") private var enabled = false
    @EnvironmentObject private var input: FocusInput

    func body(content: Content) -> some View {
        indicator(content).background(FocusScope(input: input).allowsHitTesting(false))
    }

    @ViewBuilder private func indicator(_ content: Content) -> some View {
        if #available(macOS 14, *) {
            content.focusEffectDisabled(!input.visible(enabled: enabled))
        } else {
            content.background(LegacyFocusRing(visible: input.visible(enabled: enabled)))
        }
    }
}

// Ventura lacks SwiftUI's focusEffectDisabled. Limit the AppKit fallback to
// controls in this hosting window, preserving each control's original style.
private struct LegacyFocusRing: NSViewRepresentable {
    let visible: Bool

    final class Marker: NSView {
        private let styles = NSMapTable<NSView, NSNumber>.weakToStrongObjects()

        func update(_ view: NSView, visible: Bool) {
            if view is NSControl || view is NSScrollView {
                if let original = styles.object(forKey: view) {
                    view.focusRingType = visible ? NSFocusRingType(rawValue: original.uintValue) ?? .default : .none
                } else if !visible {
                    styles.setObject(NSNumber(value: view.focusRingType.rawValue), forKey: view)
                    view.focusRingType = .none
                }
            }
            for child in view.subviews { update(child, visible: visible) }
        }
    }

    func makeNSView(context: Context) -> Marker { Marker() }
    func updateNSView(_ view: Marker, context: Context) {
        DispatchQueue.main.async {
            if let content = view.window?.contentView { view.update(content, visible: visible) }
        }
    }
}
