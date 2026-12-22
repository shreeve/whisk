#!/usr/bin/env swift

import AppKit
import Foundation

struct IconError: LocalizedError {
    let errorDescription: String?
    init(_ message: String) { errorDescription = message }
}

/// Allocate the exact pixel count requested, independent of the current screen.
@MainActor
func renderIcon(_ artwork: NSImage, pixels: Int) throws -> Data {
    guard let bitmap = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels,
                                        bitsPerSample: 8, samplesPerPixel: 4, hasAlpha: true, isPlanar: false,
                                        colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0),
          let context = NSGraphicsContext(bitmapImageRep: bitmap) else {
        throw IconError("Can't prepare the \(pixels)-pixel artwork.")
    }
    NSGraphicsContext.saveGraphicsState()
    defer { NSGraphicsContext.restoreGraphicsState() }
    NSGraphicsContext.current = context
    context.imageInterpolation = .high
    artwork.draw(in: NSRect(x: 0, y: 0, width: pixels, height: pixels))
    guard let png = bitmap.representation(using: .png, properties: [:]) else {
        throw IconError("Can't encode the \(pixels)-pixel icon.")
    }
    return png
}

@MainActor
func buildIcon() throws {
    let fm = FileManager.default
    let resources = URL(fileURLWithPath: #filePath).deletingLastPathComponent()
        .deletingLastPathComponent().appendingPathComponent("Resources")
    // The Dock, the app bundle and the README share the same Relay artwork.
    guard let artwork = NSImage(contentsOf: resources.appendingPathComponent("icon.svg")), artwork.isValid else {
        throw IconError("Can't load Resources/icon.svg.")
    }
    let stage = fm.temporaryDirectory.appendingPathComponent("PairSync-icon-\(UUID())")
    let iconset = stage.appendingPathComponent("AppIcon.iconset")
    let generated = stage.appendingPathComponent("AppIcon.icns")
    try fm.createDirectory(at: iconset, withIntermediateDirectories: true)
    defer { try? fm.removeItem(at: stage) }

    for points in [16, 32, 128, 256, 512] {
        for scale in [1, 2] {
            let name = "icon_\(points)x\(points)\(scale == 2 ? "@2x" : "").png"
            try renderIcon(artwork, pixels: points * scale).write(to: iconset.appendingPathComponent(name))
        }
    }

    let tool = Process()
    tool.executableURL = URL(fileURLWithPath: "/usr/bin/iconutil")
    tool.arguments = ["-c", "icns", iconset.path, "-o", generated.path]
    try tool.run()
    tool.waitUntilExit()
    guard tool.terminationStatus == 0 else { throw IconError("iconutil failed with exit \(tool.terminationStatus).") }
    let output = resources.appendingPathComponent("AppIcon.icns")
    try Data(contentsOf: generated).write(to: output, options: .atomic)
    print("Created \(output.path)")
}

do {
    try MainActor.assumeIsolated { try buildIcon() }
} catch {
    FileHandle.standardError.write(Data("Icon generation failed. \(error.localizedDescription)\n".utf8))
    exit(1)
}
