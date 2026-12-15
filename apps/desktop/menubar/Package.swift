// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "HackMenuBar",
    platforms: [
        .macOS(.v15),
    ],
    products: [
        .library(name: "HackMenuBarCore", targets: ["HackMenuBarCore"]),
        .executable(name: "hack-menubar", targets: ["HackMenuBar"]),
    ],
    targets: [
        .target(
            name: "HackMenuBarCore",
            path: "Sources/HackMenuBarCore"
        ),
        .executableTarget(
            name: "HackMenuBar",
            dependencies: ["HackMenuBarCore"],
            path: "Sources/HackMenuBar"
        ),
        .testTarget(
            name: "HackMenuBarCoreTests",
            dependencies: ["HackMenuBarCore", "HackMenuBar"],
            path: "Tests/HackMenuBarCoreTests"
        ),
    ]
)
