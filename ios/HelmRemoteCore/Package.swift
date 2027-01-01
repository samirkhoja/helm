// swift-tools-version: 6.2
// The phone's Rust core as a Swift package. `helm.swift` and the framework
// are built from crates/helm-remote-client by ios/build-core.sh.

import PackageDescription

let package = Package(
    name: "HelmRemoteCore",
    platforms: [.iOS(.v26)],
    products: [
        .library(name: "HelmRemoteCore", targets: ["HelmRemoteCore"])
    ],
    targets: [
        .binaryTarget(name: "HelmRemoteFFI", path: "HelmRemoteFFI.xcframework"),
        .target(
            name: "HelmRemoteCore",
            dependencies: ["HelmRemoteFFI"],
            // The generated half is written for Swift 5.
            swiftSettings: [.swiftLanguageMode(.v5)],
            linkerSettings: [
                // What the network code uses of iOS.
                .linkedFramework("Network"),
                .linkedFramework("Security"),
                .linkedFramework("SystemConfiguration"),
                .linkedLibrary("resolv"),
            ]
        ),
    ]
)
