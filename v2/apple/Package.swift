// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "KoreProtocol",
    defaultLocalization: "en",
    // Rex's minimums. Without them SwiftPM targets macOS 10.13, where the
    // renderer's CoreText/AppKit/Metal calls are unavailable.
    platforms: [.macOS(.v15), .iOS(.v26)],
    products: [
        .library(name: "KoreProtocol", targets: ["KoreProtocol"]),
        // Separate product so protocol-only consumers do not fetch or link
        // the libghostty-vt xcframework.
        .library(name: "KoreTerminalCore", targets: ["KoreTerminalCore"]),
        // Liquid Glass design system with a Classic fallback (docs/LIQUID_GLASS_DESIGN.md).
        .library(name: "KoreDesign", targets: ["KoreDesign"]),
        // Rex-compatible action registry, keymap resolver and key router. Foundation only.
        .library(name: "KoreWorkbench", targets: ["KoreWorkbench"])
    ],
    targets: [
        .target(name: "KoreProtocol", linkerSettings: [.linkedLibrary("z")]),
        // Official prebuilt libghostty-vt 1.1.0, fetched and checksum-verified by SwiftPM.
        .binaryTarget(
            name: "GhosttyVt",
            url: "https://release.files.ghostty.org/libghostty-vt/1.1.0/ghostty-vt-1.1.0.xcframework.zip",
            checksum: "b5f38b438b152a9814ecb17b97b8303e61a56533613034f4486af4395def236a"
        ),
        .target(name: "KoreTerminalCore", dependencies: ["KoreProtocol", "GhosttyVt"]),
        .testTarget(name: "KoreProtocolTests", dependencies: ["KoreProtocol"], linkerSettings: [.linkedLibrary("z")]),
        .testTarget(name: "KoreTerminalCoreTests", dependencies: ["KoreTerminalCore", "KoreProtocol"]),
        .target(name: "KoreDesign", resources: [.process("Resources")]),
        .testTarget(name: "KoreDesignTests", dependencies: ["KoreDesign"]),
        .target(name: "KoreWorkbench"),
        .testTarget(name: "KoreWorkbenchTests", dependencies: ["KoreWorkbench"])
    ],
    swiftLanguageModes: [.v5]
)
