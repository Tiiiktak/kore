// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "KoreProtocol",
    products: [.library(name: "KoreProtocol", targets: ["KoreProtocol"])],
    targets: [
        .target(name: "KoreProtocol", linkerSettings: [.linkedLibrary("z")]),
        .testTarget(name: "KoreProtocolTests", dependencies: ["KoreProtocol"], linkerSettings: [.linkedLibrary("z")])
    ]
)
