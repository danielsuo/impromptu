// swift-tools-version: 5.10
import PackageDescription

let package = Package(
    name: "ImpromptuIOS",
    platforms: [
        .iOS("17.5"),
        .macOS(.v14),
    ],
    products: [
        .library(
            name: "ImpromptuIOSCore",
            targets: ["ImpromptuIOSCore"]
        ),
    ],
    dependencies: [],
    targets: [
        .target(
            name: "ImpromptuIOSCore",
            dependencies: [],
            path: "Sources/ImpromptuIOSCore"
        ),
        .testTarget(
            name: "ImpromptuIOSCoreTests",
            dependencies: ["ImpromptuIOSCore"],
            path: "Tests/ImpromptuIOSCoreTests"
        ),
    ]
)
