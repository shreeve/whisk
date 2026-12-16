import SwiftUI

/// Use the white icon face in the window, independent of Dock tint settings.
struct WhiskBadge: View {
    let size: CGFloat

    private static let face: NSImage? = {
        guard let icon = Bundle.main.image(forResource: "Whisk"),
              let rep = icon.representations.max(by: { $0.pixelsWide < $1.pixelsWide }) else { return nil }
        let image = NSImage(size: rep.size)
        image.addRepresentation(rep)
        return image
    }()

    var body: some View {
        Image(nsImage: Self.face ?? NSApp.applicationIconImage)
            .resizable()
            .interpolation(.high)
            .frame(width: size, height: size)
            .shadow(color: Color(red: 0.34, green: 0.43, blue: 0.59).opacity(0.31),
                    radius: size * 0.05, x: size * 0.045, y: size * 0.035)
            .accessibilityHidden(true)
    }
}
