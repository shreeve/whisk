// swift-tools-version: 6.0
import PackageDescription
import Foundation

let whisk = URL(fileURLWithPath: ProcessInfo.processInfo.environment["WHISK_SOURCE"] ?? "../whisk",
                relativeTo: URL(fileURLWithPath: #filePath).deletingLastPathComponent()).standardizedFileURL
let headers: [SwiftSetting] = [.unsafeFlags(["-Xcc", "-I" + whisk.appending(path: "include").path,
                                            "-Xcc", "-I" + whisk.appending(path: "target/release").path])]

let package = Package(
    name: "PairSync",
    platforms: [
        .macOS("27.0")
    ],
    dependencies: [
        .package(url: "https://github.com/sparkle-project/Sparkle", exact: "2.11.0")
    ],
    targets: [
        .systemLibrary(name: "CWhisk", path: "CWhisk"),
        .executableTarget(
            name: "PairSync",
            dependencies: ["CWhisk", .product(name: "Sparkle", package: "Sparkle")],
            path: "Sources",
            swiftSettings: headers,
            linkerSettings: [.unsafeFlags([whisk.appending(path: "target/release/libwhisk.a").path])]
        ),
        .testTarget(
            name: "PairSyncTests",
            dependencies: ["PairSync"],
            path: "Tests",
            swiftSettings: headers
        )
    ]
)
