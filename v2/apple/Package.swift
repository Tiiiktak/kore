// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "KoreProtocol",
    products: [
        // KoreTerminalCore ships inside the KoreProtocol product so the app,
        // which links only this product, can import it without project edits.
        .library(name: "KoreProtocol", targets: ["KoreProtocol", "KoreTerminalCore"])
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
