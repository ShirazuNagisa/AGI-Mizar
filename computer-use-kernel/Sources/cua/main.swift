import Foundation
import AppKit
import CUACore

// 命令行入口：调试内核用（AGI Mizar / DSH 走 cua-mcp 的 stdio 协议）。
// 所有子命令都直接调 CUAService，和 MCP 工具是同一套语义。
_ = NSApplication.shared

func usage() -> String {
    """
    cua <command> [args]

      doctor                          权限与会话状态
      apps [--running]                列出应用
      windows <app>                   列出窗口
      state <app> [--query q] [--no-shot] [--json] [--full]
                                      读取应用状态（AX 树 + 可选截图）
      shot <app> | --screen           截图到 /tmp
      click <app> --element N | --x X --y Y [--count 2] [--button right]
      type <app> <text>               输入文本
      key <app> <key>                 按键（Return / super+c / Up）
      scroll <app> --element N --direction down [--pages 1]
      set <app> --element N --value V 设值
      select <app> --element N --text T [--mode text|cursor_before|cursor_after]
      paste <app> --text T [--format text|markdown|html]
      activate <app> [--title T]      激活窗口
      launch <name>                   启动应用
      clipboard --read | --write T [--format text]
      schema                          导出 MCP 工具 schema（JSON）
      mcp                             以 stdio MCP 服务运行
    """
}

func summarize(_ state: AppStateResult) -> String {
    var lines: [String] = []
    lines.append("app: \(state.appName) pid=\(state.pid)")
    if let title = state.windowTitle { lines.append("window: \"\(title)\"") }
    if let w = state.screenshotWidth, let h = state.screenshotHeight {
        lines.append("screenshot: \(w)x\(h)px scale=\(state.scale)")
    }
    lines.append("elements: \(state.elementCount) changed: \(state.changedCount)")
    for note in state.notes { lines.append("note: \(note)") }
    lines.append("")
    lines.append(state.text)
    return lines.joined(separator: "\n")
}

var argv = Array(CommandLine.arguments.dropFirst())

// 全局参数：--policy <file>
var policy = CUAPolicy.default
if let index = argv.firstIndex(of: "--policy"), index + 1 < argv.count {
    let path = argv[index + 1]
    argv.removeSubrange(index...(index + 1))
    do { policy = try CUAPolicy.load(from: path) } catch {
        FileHandle.standardError.write(Data("策略加载失败：\(error.localizedDescription)\n".utf8))
        exit(2)
    }
}

guard let command = argv.first else {
    print(usage())
    exit(0)
}
argv.removeFirst()

func takeOption(_ name: String) -> String? {
    guard let index = argv.firstIndex(of: name), index + 1 < argv.count else { return nil }
    let value = argv[index + 1]
    argv.removeSubrange(index...(index + 1))
    return value
}

func hasFlag(_ name: String) -> Bool {
    guard let index = argv.firstIndex(of: name) else { return false }
    argv.remove(at: index)
    return true
}

func positional() -> [String] { argv.filter { !$0.hasPrefix("--") } }

/// CLI 是「一次性进程」，没有 MCP 那样的常驻会话；为了让 `cua click/type/...` 能直接调试，
/// 默认在遇到 STATE_REQUIRED 时自动读一次状态再重试（`--strict-state` 可关掉）。
let strictState = { CommandLine.arguments.contains("--strict-state") }()

func withState<T>(_ app: String, _ body: () throws -> T) throws -> T {
    do {
        return try body()
    } catch let error as CUAError where error.code == "STATE_REQUIRED" && !strictState {
        _ = try kernel.getAppState(app: app, includeScreenshot: false)
        return try body()
    }
}

let kernel = CUAService(policy: policy, saveScreenshotsToDisk: false, log: { message in
    FileHandle.standardError.write(Data("[cua] \(message)\n".utf8))
})

do {
    switch command {
    case "doctor":
        let perms = kernel.permissions()
        print("accessibility:   \(perms.accessibility ? "granted" : "MISSING")")
        print("screenRecording: \(perms.screenRecording ? "granted" : "MISSING")")
        print("os:              \(ProcessInfo.processInfo.operatingSystemVersionString)")
        print("version:         \(CUAKernel.version)")

    case "apps":
        let apps = kernel.listApps(includeInstalled: !hasFlag("--running"))
        for info in apps {
            let state = info.isRunning ? "运行中 windows=\(info.windowCount)" : "已安装"
            print("- \(info.name)\t\(info.bundleID ?? "-")\t\(state)")
        }

    case "windows":
        guard let app = positional().first else { print("需要 app"); exit(2) }
        for w in try kernel.listWindows(app: app) {
            print("id=\(w.id) \"\(w.title ?? "")\" @\(Int(w.frame.x)),\(Int(w.frame.y)) \(Int(w.frame.width))x\(Int(w.frame.height))")
        }

    case "state":
        guard let app = positional().first else { print("需要 app"); exit(2) }
        let query = takeOption("--query")
        let includeShot = !hasFlag("--no-shot")
        let full = hasFlag("--full")
        let json = hasFlag("--json")
        let state = try kernel.getAppState(app: app, query: query, includeScreenshot: includeShot, disableDiff: full)
        if json {
            var payload: [String: Any] = [
                "app": state.appName,
                "pid": Int(state.pid),
                "scale": state.scale,
                "elements": state.elementCount,
                "changed": state.changedCount,
                "text": state.text,
            ]
            if let w = state.screenshotWidth { payload["screenshotWidth"] = w }
            if let h = state.screenshotHeight { payload["screenshotHeight"] = h }
            if let path = state.screenshotPath { payload["screenshotPath"] = path }
            let data = try JSONSerialization.data(withJSONObject: payload, options: [.prettyPrinted, .sortedKeys])
            print(String(data: data, encoding: .utf8) ?? "{}")
        } else {
            print(summarize(state))
            if let path = state.screenshotPath { print("\nscreenshot saved: \(path)") }
        }

    case "shot":
        let fullScreen = hasFlag("--screen")
        let app = fullScreen ? nil : positional().first
        let shot = try kernel.capture(app: app, fullScreen: fullScreen)
        let path = takeOption("--out") ?? "/tmp/cua-\(fullScreen ? "screen" : (app ?? "app"))-\(Int(Date().timeIntervalSince1970)).png"
        try CUACapture.write(shot.pngData, to: path)
        print("\(shot.pixelWidth)x\(shot.pixelHeight)px scale=\(shot.scale) backend=\(shot.backend) -> \(path)")

    case "click":
        guard let app = positional().first else { print("需要 app"); exit(2) }
        let element = takeOption("--element")
        let x = takeOption("--x").flatMap(Double.init)
        let y = takeOption("--y").flatMap(Double.init)
        let count = takeOption("--count").flatMap(Int.init) ?? 1
        let button = takeOption("--button").flatMap(CUAButton.init(rawValue:)) ?? .left
        print(try withState(app) { try kernel.click(app: app, elementIndex: element, x: x, y: y, clickCount: count, button: button) })

    case "type":
        let parts = positional()
        guard parts.count >= 2 else { print("需要 app 和文本"); exit(2) }
        let app = parts[0]
        let text = parts.dropFirst().joined(separator: " ")
        print(try withState(app) { try kernel.typeText(app: app, text: text) })

    case "key":
        let parts = positional()
        guard parts.count >= 2 else { print("需要 app 和 key"); exit(2) }
        print(try withState(parts[0]) { try kernel.pressKey(app: parts[0], key: parts[1]) })

    case "scroll":
        guard let app = positional().first else { print("需要 app"); exit(2) }
        guard let element = takeOption("--element"), let direction = takeOption("--direction") else {
            print("需要 --element 和 --direction"); exit(2)
        }
        let pages = takeOption("--pages").flatMap(Double.init) ?? 1
        print(try withState(app) { try kernel.scroll(app: app, elementIndex: element, direction: direction, pages: pages) })

    case "set":
        guard let app = positional().first, let element = takeOption("--element"), let value = takeOption("--value") else {
            print("需要 app、--element、--value"); exit(2)
        }
        print(try withState(app) { try kernel.setValue(app: app, elementIndex: element, value: value) })

    case "select":
        guard let app = positional().first, let element = takeOption("--element"), let text = takeOption("--text") else {
            print("需要 app、--element、--text"); exit(2)
        }
        let mode = takeOption("--mode").flatMap(TextSelectionMode.init(rawValue:)) ?? .text
        print(try withState(app) { try kernel.selectText(app: app, elementIndex: element, text: text, selection: mode) })

    case "paste":
        guard let app = positional().first, let text = takeOption("--text") else {
            print("需要 app 和 --text"); exit(2)
        }
        let format = takeOption("--format").flatMap(PasteFormat.init(rawValue:)) ?? .text
        print(try withState(app) { try kernel.paste(app: app, text: text, format: format) })

    case "activate":
        guard let app = positional().first else { print("需要 app"); exit(2) }
        print(try kernel.activateWindow(app: app, title: takeOption("--title")))

    case "launch":
        guard let name = positional().first else { print("需要应用名"); exit(2) }
        let info = try kernel.launchApp(name)
        print("已启动 \(info.name) \(info.bundleID ?? "") pid=\(info.pid.map(String.init) ?? "-")")

    case "clipboard":
        if hasFlag("--read") {
            print(try kernel.clipboard(read: true))
        } else if let text = takeOption("--write") {
            let format = takeOption("--format").flatMap(PasteFormat.init(rawValue:)) ?? .text
            print(try kernel.clipboard(read: false, text: text, format: format))
        } else {
            print("需要 --read 或 --write <text>")
        }

    case "stop":
        print(try kernel.stop())

    case "schema":
        let tools = ToolRegistry.all().map { tool -> [String: Any] in
            ["name": tool.name, "description": tool.description]
        }
        let data = try JSONSerialization.data(withJSONObject: tools, options: [.prettyPrinted, .sortedKeys])
        print(String(data: data, encoding: .utf8) ?? "[]")

    case "mcp":
        let server = MCPServer(kernel: kernel)
        server.run()

    default:
        print(usage())
        exit(2)
    }
} catch let error as CUAError {
    FileHandle.standardError.write(Data("\(error.code): \(error.message)\n".utf8))
    exit(1)
} catch {
    FileHandle.standardError.write(Data("ERROR: \(error.localizedDescription)\n".utf8))
    exit(1)
}
