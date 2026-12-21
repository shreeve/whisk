import SwiftUI

/// Respace the browser at native resolution. Keep review, confirmation and
/// accessibility text full size at every setting.
enum BrowserSize: String, CaseIterable {
    case small = "Small", medium = "Medium", large = "Large"

    var smaller: Self { self == .large ? .medium : .small }
    var larger: Self { self == .small ? .medium : .large }

    func points(_ small: CGFloat, _ medium: CGFloat, _ large: CGFloat) -> CGFloat {
        switch self {
        case .small: small
        case .medium: medium
        case .large: large
        }
    }

    var rowPitch: CGFloat { points(24, 29, 35) }
    var nameSize: CGFloat { points(12, 13, 14) }
    var detailSize: CGFloat { points(11, 12, 13) }
    var actionHeight: CGFloat { points(60, 68, 78) }
    var statusHeight: CGFloat { points(34, 40, 46) }
    var buttonHeight: CGFloat { points(34, 38, 42) }
}

enum AppTheme: String, CaseIterable {
    case system = "System"
    case light = "Light"
    case dark = "Dark"

    @MainActor
    func apply() {
        NSApp.appearance = switch self {
        case .system: nil
        case .light: NSAppearance(named: .aqua)
        case .dark: NSAppearance(named: .darkAqua)
        }
    }
}
