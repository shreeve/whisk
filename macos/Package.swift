// swift-tools-version: 6.0
import PackageDescription
import Foundation

let whisk = URL(fileURLWithPath: "..",
                relativeTo: URL(fileURLWithPath: #filePath).deletingLastPathComponent()).standardizedFileURL
let headers: [SwiftSetting] = [.unsafeFlags(["-Xcc", "-I" + whisk.appending(path: "include").path,
                                            "-Xcc", "-I" + whisk.appending(path: "target/release").path])]

let package = Package(
    name: "WhiskApp",
    platforms: [
        .macOS("27.0")
    ],
    dependencies: [
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.11.0")
    ],
    targets: [
        .systemLibrary(name: "CWhisk", path: "CWhisk"),
        .executableTarget(
            name: "WhiskApp",
            dependencies: ["CWhisk", .product(name: "Sparkle", package: "Sparkle")],
            path: "Sources",
            swiftSettings: headers,
            linkerSettings: [.unsafeFlags([whisk.appending(path: "target/release/libwhisk.a").path])]
        ),
        .testTarget(
            name: "WhiskAppTests",
            dependencies: ["WhiskApp"],
            path: "Tests",
            swiftSettings: headers
        )
    ]
)
