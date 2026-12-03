// swift-tools-version: 5.9
import PackageDescription

let package = Package(
    name: "W2wCoreKit",
    platforms: [
        .iOS(.v16),
        .macOS(.v13),
    ],
    products: [
        .library(
            name: "W2wCoreKit",
            targets: ["W2wCoreKit"]
        ),
    ],
    targets: [
        .target(
            name: "W2wCoreKit",
            path: "Sources/W2wCoreKit"
        ),
        .testTarget(
            name: "W2wCoreKitTests",
            dependencies: ["W2wCoreKit"],
            path: "Tests/W2wCoreKitTests"
        ),
    ]
)
