// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "KoreProtocol",
    // Rex's minimums. Tools 5.9 has no .v15/.v26 constants, hence strings.
    platforms: [.macOS("15.0"), .iOS("26.0")],
    products: [
        .library(name: "KoreProtocol", targets: ["KoreProtocol"]),
        // Separate product so protocol-only consumers do not fetch or link
        // the libghostty-vt xcframework.
        .library(name: "KoreTerminalCore", targets: ["KoreTerminalCore"])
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
        .testTarget(name: "KoreTerminalCoreTests", dependencies: ["KoreTerminalCore", "KoreProtocol"])
    ]
)
