// swift-tools-version:5.9
import PackageDescription

let package = Package(
    name: "CUAKernel",
    platforms: [.macOS(.v14)],
    products: [
        .library(name: "CUACore", targets: ["CUACore"]),
        .executable(name: "cua", targets: ["cua"]),
        .executable(name: "cua-mcp", targets: ["cua-mcp"]),
    ],
    targets: [
        .target(name: "CUACore", path: "Sources/CUACore"),
        .executableTarget(name: "cua", dependencies: ["CUACore"], path: "Sources/cua"),
        .executableTarget(name: "cua-mcp", dependencies: ["CUACore"], path: "Sources/cua-mcp"),
        .testTarget(name: "CUACoreTests", dependencies: ["CUACore"], path: "Tests/CUACoreTests"),
    ]
)
