import Foundation
import AppKit
import Dispatch
import CUACore

func stderrLog(_ message: String) {
    FileHandle.standardError.write(Data("[cua-mcp] \(message)\n".utf8))
}

var policy = CUAPolicy.default
var saveShots = false
var requestPermissions = false
var brokerMode = false
var devMode = false
var eventSocketPath: String?
var eventInstanceId: String?
var sawPolicyOverride = false
var sawScreenshotPersistence = false
var args = CommandLine.arguments.dropFirst()
while let arg = args.first {
    switch arg {
    case "--policy":
        sawPolicyOverride = true
        args = args.dropFirst()
        guard let path = args.first else {
            stderrLog("--policy 需要文件路径")
            exit(2)
        }
        do {
            policy = try CUAPolicy.load(from: path)
            stderrLog("已加载策略 \(path)")
        } catch {
            stderrLog("策略加载失败：\(error.localizedDescription)")
            exit(2)
        }
        args = args.dropFirst()
    case "--save-screenshots":
        sawScreenshotPersistence = true
        saveShots = true
        args = args.dropFirst()
    case "--broker":
        brokerMode = true
        args = args.dropFirst()
    case "--dev":
        devMode = true
        args = args.dropFirst()
    case "--event-socket":
        args = args.dropFirst()
        guard let path = args.first, !path.isEmpty else {
            stderrLog("--event-socket 需要非空路径")
            exit(2)
        }
        eventSocketPath = path
        args = args.dropFirst()
    case "--event-instance":
        args = args.dropFirst()
        guard let instanceId = args.first, !instanceId.isEmpty else {
            stderrLog("--event-instance 需要非空 ID")
            exit(2)
        }
        eventInstanceId = instanceId
        args = args.dropFirst()
    case "--version":
        print(CUAKernel.version)
        exit(0)
    case "--request-permissions":
        // The host flipped the tool on and something is missing: show the
        // system prompts now, then report what is still outstanding. Without
        // this the operator has to find the two panes by hand.
        requestPermissions = true
        args = args.dropFirst()
    case "--doctor":
        // Used by hosts (AGI Mizar's toolbox) to check this tool's dependencies
        // without starting the MCP loop. `--json` makes it machine readable.
        let perms = CUAPermissions.current()
        if CommandLine.arguments.contains("--json") {
            let payload: [String: Any] = [
                "version": CUAKernel.version,
                "accessibility": perms.accessibility,
                "screenRecording": perms.screenRecording,
                "platform": "macos",
                "osVersion": ProcessInfo.processInfo.operatingSystemVersionString,
            ]
            let data = try! JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
            print(String(data: data, encoding: .utf8) ?? "{}")
        } else {
            print("version:         \(CUAKernel.version)")
            print("accessibility:   \(perms.accessibility ? "granted" : "MISSING")")
            print("screenRecording: \(perms.screenRecording ? "granted" : "MISSING")")
        }
        exit(0)
    default:
        args = args.dropFirst()
    }
}

if (eventSocketPath == nil) != (eventInstanceId == nil) {
    stderrLog("--event-socket 与 --event-instance 必须同时提供")
    exit(2)
}

if brokerMode {
    if devMode {
        stderrLog("--broker 与 --dev 不能同时使用")
        exit(2)
    }
    if sawPolicyOverride {
        stderrLog("--broker 禁止 --policy：生产策略只能由 broker 持有")
        exit(2)
    }
    if sawScreenshotPersistence {
        stderrLog("--broker 禁止 --save-screenshots：原始帧不得落盘")
        exit(2)
    }
}

// `--request-permissions` ran the system prompts; report what is still
// outstanding and leave without starting the MCP loop. Same payload as
// `--doctor`, so a host can parse both with one decoder.
if requestPermissions {
    let perms = CUAPermissions.current()
    if CommandLine.arguments.contains("--json") {
        let payload: [String: Any] = [
            "version": CUAKernel.version,
            "accessibility": perms.accessibility,
            "screenRecording": perms.screenRecording,
            "requestsShown": true,
            "platform": "macos",
            "osVersion": ProcessInfo.processInfo.operatingSystemVersionString,
        ]
        let data = try! JSONSerialization.data(withJSONObject: payload, options: [.sortedKeys])
        print(String(data: data, encoding: .utf8) ?? "{}")
    } else {
        print("version:         \(CUAKernel.version)")
        print("accessibility:   \(perms.accessibility ? "granted" : "MISSING")")
        print("screenRecording: \(perms.screenRecording ? "granted" : "MISSING")")
    }
    exit(0)
}

let executablePath = CommandLine.arguments.first ?? ""
let looksPackagedResource = executablePath.contains("/Contents/Resources/")
let packagedLayout: CUAPackagedSidecarLayout?
do {
    packagedLayout = try CUABrokerParentIdentity.packagedLayout(for: executablePath)
} catch {
    stderrLog("拒绝启动：包内 cua-mcp 布局不安全：\(error)")
    exit(2)
}
if looksPackagedResource && packagedLayout == nil {
    stderrLog("拒绝启动：包内 cua-mcp 必须是 <App>.app/Contents/Resources/cua-mcp")
    exit(2)
}
if packagedLayout != nil && !brokerMode {
    stderrLog("拒绝启动：Contents/Resources 内的 cua-mcp 只允许 --broker")
    exit(2)
}
if !brokerMode && !devMode {
    stderrLog("拒绝启动：生产 broker 必须传 --broker；本机开发必须显式传 --dev")
    exit(2)
}

var parentGuard: CUABrokerParentGuard?
if brokerMode, let packagedLayout {
    do {
        let verified = try CUABrokerParentIdentity.verifyParent(layout: packagedLayout)
        parentGuard = verified
        stderrLog("已验证包内父进程 Team \(verified.teamID)")
    } catch {
        stderrLog("拒绝启动：包内父进程身份验证失败：\(error)")
        exit(2)
    }
}

// ScreenCaptureKit / NSWorkspace need AppKit initialization only once the
// sidecar is actually about to enter the MCP loop. Doctor/identity rejection
// paths must remain non-GUI.
_ = NSApplication.shared

// 状态截图落到缓存目录而不是 /tmp：screenshot.url 要能在会话里被反复引用，
// 而 /tmp 会被系统清理。目录内只保留最近 20 张（CUAService.pruneShots）。
let shotDirectory = (FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first?
    .appendingPathComponent("agi-mizar/cu/shots").path)
    ?? (NSTemporaryDirectory() + "cua-shots")
try? FileManager.default.createDirectory(atPath: shotDirectory, withIntermediateDirectories: true)

let kernel = CUAService(
    policy: policy,
    brokerMode: brokerMode,
    installCancelSignal: brokerMode,
    screenshotDirectory: shotDirectory,
    saveScreenshotsToDisk: true,
    log: stderrLog
)
var parentExitMonitor: DispatchSourceProcess?
if let parentGuard {
    let monitor = DispatchSource.makeProcessSource(
        identifier: parentGuard.parentPID,
        eventMask: .exit,
        queue: .global(qos: .userInitiated)
    )
    monitor.setEventHandler {
        kernel.cancellation.request()
    }
    monitor.resume()
    // Keep the source alive for the entire stdio MCP lifetime.
    parentExitMonitor = monitor
    if getppid() != parentGuard.parentPID {
        kernel.cancellation.request()
    }
}
let eventWriter: SidecarEventWriter?
if let eventSocketPath, let eventInstanceId {
    eventWriter = SidecarEventWriter(socketPath: eventSocketPath, instanceId: eventInstanceId)
} else {
    eventWriter = nil
}
let server = MCPServer(kernel: kernel, log: stderrLog, eventWriter: eventWriter)
stderrLog("cua-kernel \(CUAKernel.version) 已启动（stdio MCP，\(brokerMode ? "broker" : "dev")）")
server.run()
if let parentGuard {
    if getppid() != parentGuard.parentPID {
        stderrLog("父进程已退出；清理 session 和残留输入")
    }
    _ = try? kernel.stop()
}
parentExitMonitor?.cancel()
