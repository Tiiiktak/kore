// swift-tools-version: 6.2
import PackageDescription

let package = Package(
    name: "KoreProtocol",
    // Rex's minimums. Without them SwiftPM targets macOS 10.13, where the
    // renderer's CoreText/AppKit/Metal calls are unavailable.
    platforms: [.macOS(.v15), .iOS(.v26)],
    products: [.library(name: "KoreProtocol", targets: ["KoreProtocol"])],
    targets: [
        .target(name: "KoreProtocol", linkerSettings: [.linkedLibrary("z")]),
        .testTarget(name: "KoreProtocolTests", dependencies: ["KoreProtocol"], linkerSettings: [.linkedLibrary("z")])
    ],
    swiftLanguageModes: [.v5]
)
