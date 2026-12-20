import SwiftUI

/// Observe local input without changing the responder, selection, or event.
struct KeyboardFocus: ViewModifier {
    @AppStorage("showKeyboardFocus") private var enabled = false
    @State private var keyboard = false
    @State private var monitor: Any?

    func body(content: Content) -> some View {
        indicator(content)
            .onAppear {
                guard monitor == nil else { return }
                monitor = NSEvent.addLocalMonitorForEvents(matching: [
                    .keyDown, .leftMouseDown, .rightMouseDown, .otherMouseDown, .scrollWheel
                ]) { event in
                    let key = event.type == .keyDown
                    if key != keyboard { keyboard = key }
                    return event
                }
            }
            .onDisappear {
                if let monitor { NSEvent.removeMonitor(monitor) }
                monitor = nil
            }
    }

    @ViewBuilder private func indicator(_ content: Content) -> some View {
        if #available(macOS 14, *) {
            content.focusEffectDisabled(!enabled || !keyboard)
        } else {
            content.background(LegacyFocusRing(visible: enabled && keyboard))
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
