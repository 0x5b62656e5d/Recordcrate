// swift-tools-version: 6.4

import PackageDescription

let settings: [SwiftSetting] = [
    .enableUpcomingFeature("ApproachableConcurrency"),
    .defaultIsolation(MainActor.self),
]

let package = Package(
    name: "RecordcrateKit",
    platforms: [.macOS("15.0")],
    products: [
        .library(name: "RecordcrateKit", targets: ["RecordcrateKit"]),
    ],
    targets: [
        .target(name: "RecordcrateKit", swiftSettings: settings),
        .testTarget(name: "RecordcrateKitTests", dependencies: ["RecordcrateKit"], swiftSettings: settings),
    ]
)
