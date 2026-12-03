import Foundation

/// 工具描述 + 处理函数。工具名/参数与 ChatGPT 的 computer-use 保持一一对应（前 11 个），
/// 后面 `cua_*` 是它的 macOS 面缺、但通用工具箱需要的扩展（桌面截图、窗口管理、剪贴板、按住键、中断）。
public struct ToolDefinition {
    public let name: String
    public let description: String
    public let inputSchema: JSONValue
    public let handler: (CUAService, [String: JSONValue]) throws -> ToolResult

    public init(name: String, description: String, inputSchema: JSONValue,
                handler: @escaping (CUAService, [String: JSONValue]) throws -> ToolResult) {
        self.name = name
        self.description = description
        self.inputSchema = inputSchema
        self.handler = handler
    }
}

public enum ToolRegistry {

    // MARK: - schema 小工具

    private static func prop(_ type: String, _ description: String, values: [String]? = nil,
                             defaultValue: JSONValue? = nil) -> JSONValue {
        var o: [String: JSONValue] = ["type": .string(type), "description": .string(description)]
        if let values { o["enum"] = .array(values.map { .string($0) }) }
        if let defaultValue { o["default"] = defaultValue }
        return .object(o)
    }

    private static func schema(_ properties: [String: JSONValue], required: [String]) -> JSONValue {
        .object([
            "type": .string("object"),
            "properties": .object(properties),
            "required": .array(required.map { .string($0) }),
            "additionalProperties": .bool(false),
        ])
    }

    // MARK: - 参数读取

    private static func app(_ args: [String: JSONValue]) throws -> String {
        guard let v = args["app"]?.stringValue, !v.trimmingCharacters(in: .whitespaces).isEmpty else {
            throw CUAError.invalidArgument("缺少 app 参数（应用名 / bundle id / 路径）")
        }
        return v
    }

    private static func str(_ args: [String: JSONValue], _ key: String, required: Bool = false) throws -> String? {
        guard let v = args[key]?.stringValue else {
            if required { throw CUAError.invalidArgument("缺少参数 \(key)") }
            return nil
        }
        return v
    }

    private static func int(_ args: [String: JSONValue], _ key: String, default def: Int? = nil) throws -> Int? {
        guard args[key] != nil else { return def }
        guard let n = args[key]?.intValue else { throw CUAError.invalidArgument("参数 \(key) 必须是整数") }
        return n
    }

    private static func dbl(_ args: [String: JSONValue], _ key: String) throws -> Double? {
        guard args[key] != nil else { return nil }
        guard let n = args[key]?.numberValue else { throw CUAError.invalidArgument("参数 \(key) 必须是数字") }
        return n
    }

    private static func bool(_ args: [String: JSONValue], _ key: String, default def: Bool) -> Bool {
        args[key]?.boolValue ?? def
    }

    /// Windows `list_apps` spells out per app, and how long a title may be.
    /// The text is what a model reads; a chatty app must not bury the others.
    static let maxWindowsPerApp = 5
    static let maxTitleLength = 48

    static func shortTitle(_ title: String) -> String {
        title.count <= maxTitleLength ? title :String(title.prefix(maxTitleLength)) + "…"
    }

    private static func strictInt(_ args: [String: JSONValue], _ key: String) throws -> Int? {
        guard let value = args[key] else { return nil }
        guard case .number(let number) = value,
              number.isFinite,
              number.rounded() == number,
              number >= Double(Int.min),
              number <= Double(Int.max) else {
            throw CUAError.protocolViolation("参数 \(key) 必须是整数")
        }
        return Int(number)
    }

    private static func brokerContext(_ args: [String: JSONValue]) throws -> (Int?, Int?, String?) {
        let windowId = try strictInt(args, "window_id")
        let stateEpoch = try strictInt(args, "state_epoch")
        let snapshotId: String?
        if let value = args["snapshot_id"] {
            guard let string = value.stringValue else {
                throw CUAError.protocolViolation("参数 snapshot_id 必须是字符串")
            }
            snapshotId = string
        } else {
            snapshotId = nil
        }
        return (windowId, stateEpoch, snapshotId)
    }

    static func structuredState(_ state: AppStateResult) -> [String: JSONValue] {
        let frame = state.windowFrame ?? CUARect(x: 0, y: 0, width: 0, height: 0)
        let screenshotScale: JSONValue = state.screenshotWidth == nil ? .null : .number(state.scale)
        return [
            "app": .object([
                "bundleId": .string(state.bundleID ?? ""),
                "name": .string(state.appName),
                "pid": .number(Double(state.pid)),
            ]),
            "window": .object([
                "id": state.windowID.map { .number(Double($0)) } ?? .null,
                "pid": .number(Double(state.pid)),
                "title": state.windowTitle.map(JSONValue.string) ?? .null,
                "frame": .object([
                    "x": .number(frame.x),
                    "y": .number(frame.y),
                    "width": .number(frame.width),
                    "height": .number(frame.height),
                ]),
                "scale": .number(state.scale),
                "isOnScreen": .bool(state.windowID != nil),
            ]),
            "stateEpoch": .number(Double(state.stateEpoch)),
            "snapshotId": .string(state.snapshotId),
            // 契约 §3.2：截图除了 present 还要给出 file:// 地址，模型与宿主都能直接拿到落盘文件，
            // 不必把整张 base64 塞进上下文。
            "screenshot": .object([
                "present": .bool(state.screenshotPNG != nil),
                "url": state.screenshotPath.map { .string(URL(fileURLWithPath: $0).absoluteString) } ?? .null,
                "width": state.screenshotWidth.map { .number(Double($0)) } ?? .null,
                "height": state.screenshotHeight.map { .number(Double($0)) } ?? .null,
                "scale": screenshotScale,
            ]),
            "elements": .object([
                "count": .number(Double(state.elementCount)),
                "changed": .number(Double(state.changedCount)),
            ]),
            // 契约 §3.2：AX 文本与模式必须出现在结构化状态里。broker 转发工具结果时
            // 只保证 structuredContent 存活，content 里的同一段文本会丢，模型因此看不到界面树。
            "axText": .string(state.text),
            "axMode": .string((state.text.contains("diff from the previous accessibility tree") || state.text.hasPrefix("There has been no change")) ? "diff" : "full"),
        ]
    }

    static func structuredApps(_ apps: [AppInfo]) -> [String: JSONValue] {
        let values = apps.map { app in
            JSONValue.object([
                "name": .string(app.name),
                "bundleId": app.bundleID.map { .string($0) } ?? .null,
                "path": app.path.map { .string($0) } ?? .null,
                "pid": app.pid.map { .number(Double($0)) } ?? .null,
                "isRunning": .bool(app.isRunning),
                "windows": .array(app.windows.map { window in
                    .object([
                        "id": .number(Double(window.id)),
                        "pid": .number(Double(window.ownerPID)),
                        "title": window.title.map { .string($0) } ?? .null,
                        "frame": .object([
                            "x": .number(window.frame.x),
                            "y": .number(window.frame.y),
                            "width": .number(window.frame.width),
                            "height": .number(window.frame.height),
                        ]),
                        "isOnScreen": .bool(window.isOnScreen),
                    ])
                }),
            ])
        }
        return ["apps": .array(values)]
    }

    // MARK: - 注册表

    public static func all() -> [ToolDefinition] {
        parityTools() + extraTools()
    }

    // MARK: - ChatGPT 兼容的 11 个

    private static func parityTools() -> [ToolDefinition] {
        [
            ToolDefinition(
                name: "list_apps",
                description: "List the apps on this computer. Returns currently running apps with their windows, plus installed apps, so an app can be referenced by name, bundle id or path.",
                inputSchema: schema([
                    "include_installed": prop("boolean", "Also list installed (not running) apps. Defaults to true"),
                ], required: [])
            ) { kernel, args in
                let includeInstalled = bool(args, "include_installed", default: true)
                let apps = kernel.listApps(includeInstalled: includeInstalled)
                var lines: [String] = []
                lines.append("\(apps.count) 个应用（运行中优先）")
                for info in apps {
                    var line = "- \(info.name)"
                    if let bid = info.bundleID { line += " [\(bid)]" }
                    line += info.isRunning ? " 运行中 windows=\(info.windowCount)" : " 已安装"
                    if let path = info.path, info.isRunning == false { line += " \(path)" }
                    lines.append(line)
                    // `get_app_state` is keyed by window id, and the id only
                    // existed in `structuredContent`: a model reading just this
                    // text had no way to name a window. Cap the list so a
                    // browser with thirty tabs cannot bury every other app.
                    for window in info.windows.prefix(Self.maxWindowsPerApp) {
                        var row = "    window \(window.id)"
                        if let title = window.title, !title.isEmpty {
                            row += " \"\(Self.shortTitle(title))\""
                        }
                        row += " \(Int(window.frame.width))x\(Int(window.frame.height))"
                        if !window.isOnScreen { row += "（不在当前桌面）" }
                        lines.append(row)
                    }
                    if info.windows.count > Self.maxWindowsPerApp {
                        lines.append("    … 另有 \(info.windows.count - Self.maxWindowsPerApp) 个窗口")
                    }
                }
                return ToolResult(text: lines.joined(separator: "\n"),
                                  structured: structuredApps(apps))
            },

            ToolDefinition(
                name: "get_app_state",
                description: "Start an app use session if needed, then get the state of the app's key window and return a screenshot and accessibility tree. This must be called once per assistant turn before interacting with the app. A full tree of a busy page can be tens of thousands of tokens: when you already know what you are looking for, pass `query` to keep only matching nodes, or `maxNodes` (default 3000) / `maxDepth` (default 40) to bound it.",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "query": prop("string", "Optional: only keep accessibility nodes matching this text"),
                    "include_screenshot": prop("boolean", "Include the window screenshot. Defaults to true"),
                    "disable_diff": prop("boolean", "Return the full tree instead of only changed nodes. Defaults to false"),
                    "max_depth": prop("integer", "Accessibility tree depth limit. Defaults to 40"),
                    "max_nodes": prop("integer", "Accessibility node budget. Defaults to 3000"),
                ], required: ["app"])
            ) { kernel, args in
                let appQuery = try app(args)
                let wantsScreenshot = bool(args, "include_screenshot", default: true)
                let state: AppStateResult
                if kernel.brokerMode {
                    guard let windowId = try strictInt(args, "window_id"), windowId > 0 else {
                        throw CUAError.protocolViolation("broker get_app_state 需要正整数 window_id")
                    }
                    state = try kernel.getAppState(
                        appBundleId: appQuery,
                        windowId: windowId,
                        query: try str(args, "query"),
                        includeScreenshot: wantsScreenshot,
                        disableDiff: bool(args, "disable_diff", default: false),
                        maxDepth: try int(args, "max_depth", default: 40) ?? 40,
                        maxNodes: try int(args, "max_nodes", default: 3000) ?? 3000
                    )
                } else {
                    state = try kernel.getAppState(
                        app: appQuery,
                        query: try str(args, "query"),
                        includeScreenshot: wantsScreenshot,
                        disableDiff: bool(args, "disable_diff", default: false),
                        maxDepth: try int(args, "max_depth", default: 40) ?? 40,
                        maxNodes: try int(args, "max_nodes", default: 3000) ?? 3000
                    )
                }
                var lines: [String] = []
                lines.append("app: \(state.appName)" + (state.bundleID.map { " [\($0)]" } ?? "") + " pid=\(state.pid)")
                if let windowId = state.windowID {
                    lines.append("windowId: \(windowId)")
                }
                lines.append("state: epoch=\(state.stateEpoch) snapshot=\(state.snapshotId)")
                if let title = state.windowTitle {
                    lines.append("window: \"\(title)\"" + (state.windowFrame.map { " @\(Int($0.x)),\(Int($0.y)) \(Int($0.width))x\(Int($0.height))pt" } ?? ""))
                }
                if let w = state.screenshotWidth, let h = state.screenshotHeight {
                    lines.append("screenshot: \(w)x\(h)px  scale=\(state.scale)  （click 的 x/y 用这套像素坐标）")
                } else if !wantsScreenshot {
                    lines.append("screenshot: 已跳过（include_screenshot=false）")
                } else {
                    lines.append("screenshot: 不可用（屏幕录制权限？）")
                }
                lines.append("elements: \(state.elementCount)  changed: \(state.changedCount)")
                for note in state.notes { lines.append("note: \(note)") }
                lines.append("")
                lines.append(state.text)
                return ToolResult(
                    text: lines.joined(separator: "\n"),
                    imagePNG: state.screenshotPNG,
                    structured: structuredState(state)
                )
            },

            ToolDefinition(
                name: "click",
                description: "Click an element by index or pixel coordinates from screenshot",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "element_index": prop("string", "Element index to click"),
                    "x": prop("number", "X coordinate in screenshot pixel coordinates"),
                    "y": prop("number", "Y coordinate in screenshot pixel coordinates"),
                    "click_count": prop("integer", "Number of clicks. Defaults to 1"),
                    "mouse_button": prop("string", "Mouse button to click. Defaults to left.", values: ["left", "right", "middle"]),
                    "key": prop("string", "Optional key chord held during the click, e.g. shift or cmd+alt"),
                ], required: ["app"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.click(
                    app: app(args),
                    elementIndex: try str(args, "element_index"),
                    x: try dbl(args, "x"),
                    y: try dbl(args, "y"),
                    clickCount: try int(args, "click_count", default: 1) ?? 1,
                    button: CUAButton(rawValue: (try str(args, "mouse_button") ?? "left").lowercased()) ?? .left,
                    key: try str(args, "key"),
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "perform_secondary_action",
                description: "Invoke a secondary accessibility action exposed by an element",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "element_index": prop("string", "Element identifier"),
                    "action": prop("string", "Secondary accessibility action name"),
                ], required: ["app", "element_index", "action"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.performSecondaryAction(
                    app: app(args),
                    elementIndex: try str(args, "element_index", required: true)!,
                    action: try str(args, "action", required: true)!,
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "set_value",
                description: "Set the value of a settable accessibility element",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "element_index": prop("string", "Element identifier"),
                    "value": prop("string", "New value"),
                ], required: ["app", "element_index", "value"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.setValue(
                    app: app(args),
                    elementIndex: try str(args, "element_index", required: true)!,
                    value: try str(args, "value", required: true)!,
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "select_text",
                description: "Select text inside a text element, or place the text cursor before or after it. Provide text exactly as it appears in the accessibility tree, including any Markdown formatting. If the text is not unique, provide surrounding prefix or suffix text to disambiguate it.",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "element_index": prop("string", "Element identifier"),
                    "text": prop("string", "Text to select, exactly as it appears in the accessibility tree"),
                    "prefix": prop("string", "Text immediately before the target, to disambiguate"),
                    "suffix": prop("string", "Text immediately after the target, to disambiguate"),
                    "selection": prop("string", "text | cursor_before | cursor_after. Defaults to text", values: ["text", "cursor_before", "cursor_after"]),
                ], required: ["app", "element_index", "text"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.selectText(
                    app: app(args),
                    elementIndex: try str(args, "element_index", required: true)!,
                    text: try str(args, "text", required: true)!,
                    prefix: try str(args, "prefix"),
                    suffix: try str(args, "suffix"),
                    selection: TextSelectionMode(rawValue: try str(args, "selection") ?? "text") ?? .text,
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "scroll",
                description: "Scroll an element in a direction by a number of pages",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "element_index": prop("string", "Element to scroll over"),
                    "direction": prop("string", "up | down | left | right", values: ["up", "down", "left", "right"]),
                    "pages": prop("number", "Number of pages. Defaults to 1"),
                ], required: ["app", "element_index", "direction"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.scroll(
                    app: app(args),
                    elementIndex: try str(args, "element_index", required: true)!,
                    direction: try str(args, "direction", required: true)!,
                    pages: try dbl(args, "pages") ?? 1,
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "drag",
                description: "Drag from one point to another using pixel coordinates",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "from_x": prop("number", "Start X in screenshot pixel coordinates"),
                    "from_y": prop("number", "Start Y in screenshot pixel coordinates"),
                    "to_x": prop("number", "End X in screenshot pixel coordinates"),
                    "to_y": prop("number", "End Y in screenshot pixel coordinates"),
                    "key": prop("string", "Optional key chord held during the drag"),
                ], required: ["app", "from_x", "from_y", "to_x", "to_y"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.drag(
                    app: app(args),
                    fromX: try dbl(args, "from_x") ?? 0,
                    fromY: try dbl(args, "from_y") ?? 0,
                    toX: try dbl(args, "to_x") ?? 0,
                    toY: try dbl(args, "to_y") ?? 0,
                    key: try str(args, "key"),
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "press_key",
                description: "Press a key or key-combination on the keyboard, including modifier and navigation keys.\n  - This supports xdotool's `key` syntax.\n  - Examples: \"a\", \"Return\", \"Tab\", \"super+c\", \"Up\", \"KP_0\" (for the numpad 0 key).",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "key": prop("string", "Key or key chord, e.g. Return, Tab, super+c, shift+Up"),
                ], required: ["app", "key"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.pressKey(
                    app: app(args),
                    key: try str(args, "key", required: true)!,
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "type_text",
                description: "Type literal text using keyboard input",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "text": prop("string", "Text to type"),
                ], required: ["app", "text"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.typeText(
                    app: app(args),
                    text: try str(args, "text", required: true)!,
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "paste",
                description: "Paste text (plain, Markdown or HTML) into the app's focused element. More reliable than type_text for long or rich text.",
                inputSchema: schema([
                    "app": prop("string", "App name, full app path, or unambiguous bundle identifier"),
                    "text": prop("string", "Text to paste"),
                    "format": prop("string", "text | markdown | html. Defaults to text", values: ["text", "markdown", "html"]),
                    "element_index": prop("string", "Optional element to focus before pasting"),
                    "restore_clipboard": prop("boolean", "Restore the previous clipboard afterwards. Defaults to true"),
                ], required: ["app", "text"])
            ) { kernel, args in
                let context = try brokerContext(args)
                let message = try kernel.paste(
                    app: app(args),
                    text: try str(args, "text", required: true)!,
                    format: PasteFormat(rawValue: try str(args, "format") ?? "text") ?? .text,
                    elementIndex: try str(args, "element_index"),
                    restoreClipboard: bool(args, "restore_clipboard", default: true),
                    windowId: context.0,
                    stateEpoch: context.1,
                    snapshotId: context.2
                )
                return ToolResult(text: message)
            },
        ]
    }

    // MARK: - 扩展面

    private static func extraTools() -> [ToolDefinition] {
        [
            ToolDefinition(
                name: "start_audio_recording",
                description: "Start recording the computer's audio (system audio when available, otherwise the default microphone) to a WAV file. Stops automatically at maxDurationMs.",
                inputSchema: schema([
                    "max_duration_ms": prop("integer", "Maximum recording duration in milliseconds. Defaults to 60000; at most 300000"),
                ], required: [])
            ) { kernel, args in
                let maxDurationMs = try int(args, "max_duration_ms", default: CUAService.defaultAudioMaxDurationMs)
                    ?? CUAService.defaultAudioMaxDurationMs
                let started = try kernel.startAudioRecording(maxDurationMs: maxDurationMs)
                return ToolResult(
                    text: "音频录制已开始（最多 \(started.maxDurationMs)ms，来源 \(started.source.rawValue)）",
                    structured: [
                        "started": .bool(true),
                        "maxDurationMs": .number(Double(started.maxDurationMs)),
                        "source": .string(started.source.rawValue),
                    ]
                )
            },

            ToolDefinition(
                name: "stop_audio_recording",
                description: "Stop the audio recording and return the WAV file that was written, including its duration, sample rate and channel count.",
                inputSchema: schema([:], required: [])
            ) { kernel, _ in
                let result = try kernel.stopAudioRecording()
                return ToolResult(
                    text: "音频已保存：\(result.fileURLString)（\(result.durationMs)ms，\(result.sampleRate)Hz，\(result.channels) 声道）",
                    structured: [
                        "present": .bool(result.present),
                        "fileUrl": .string(result.fileURLString),
                        "durationMs": .number(Double(result.durationMs)),
                        "sampleRate": .number(Double(result.sampleRate)),
                        "channels": .number(Double(result.channels)),
                        "source": .string(result.source.rawValue),
                    ]
                )
            },

            ToolDefinition(
                name: "cua_get_screenshot",
                description: "Capture a window screenshot or the whole screen, independent of get_app_state.",
                inputSchema: schema([
                    "app": prop("string", "Optional app; omit for full screen"),
                    "full_screen": prop("boolean", "Capture the whole display. Defaults to false"),
                ], required: [])
            ) { kernel, args in
                let shot = try kernel.capture(app: try str(args, "app"), fullScreen: bool(args, "full_screen", default: false))
                return ToolResult(text: "截图 \(shot.pixelWidth)x\(shot.pixelHeight)px scale=\(shot.scale) backend=\(shot.backend)",
                                  imagePNG: shot.pngData,
                                  structured: ["width": .number(Double(shot.pixelWidth)),
                                               "height": .number(Double(shot.pixelHeight)),
                                               "scale": .number(shot.scale)])
            },

            ToolDefinition(
                name: "cua_list_windows",
                description: "List the on-screen windows of an app (id, title, frame).",
                inputSchema: schema(["app": prop("string", "App name, path or bundle id")], required: ["app"])
            ) { kernel, args in
                let windows = try kernel.listWindows(app: try app(args))
                let lines = windows.map { w in
                    "- id=\(w.id) layer=\(w.layer) \"\(w.title ?? "")\" @\(Int(w.frame.x)),\(Int(w.frame.y)) \(Int(w.frame.width))x\(Int(w.frame.height))"
                }
                return ToolResult(text: lines.isEmpty ? "（没有可见窗口）" : lines.joined(separator: "\n"))
            },

            ToolDefinition(
                name: "cua_activate_window",
                description: "Raise an app window and give it keyboard focus.",
                inputSchema: schema([
                    "app": prop("string", "App name, path or bundle id"),
                    "title": prop("string", "Optional window title substring"),
                ], required: ["app"])
            ) { kernel, args in
                let message = try kernel.activateWindow(app: try app(args), title: try str(args, "title"))
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "cua_launch_app",
                description: "Launch an app by name / bundle id / path without going through a shell.",
                inputSchema: schema([
                    "name": prop("string", "App name, bundle id or path"),
                    "wait_for_window": prop("boolean", "Wait until it has a window. Defaults to true"),
                ], required: ["name"])
            ) { kernel, args in
                let info = try kernel.launchApp(try str(args, "name", required: true)!,
                                                waitForWindow: bool(args, "wait_for_window", default: true))
                return ToolResult(text: "已启动 \(info.name)" + (info.bundleID.map { " [\($0)]" } ?? "")
                                  + (info.pid.map { " pid=\($0)" } ?? ""))
            },

            ToolDefinition(
                name: "cua_clipboard",
                description: "Read or write the system clipboard.",
                inputSchema: schema([
                    "op": prop("string", "read | write", values: ["read", "write"]),
                    "text": prop("string", "Text to write (op=write)"),
                    "format": prop("string", "text | markdown | html. Defaults to text", values: ["text", "markdown", "html"]),
                ], required: ["op"])
            ) { kernel, args in
                let op = (try str(args, "op", required: true) ?? "read").lowercased()
                let message = try kernel.clipboard(read: op == "read", text: try str(args, "text"),
                                                   format: PasteFormat(rawValue: try str(args, "format") ?? "text") ?? .text)
                return ToolResult(text: message)
            },

            ToolDefinition(
                name: "cua_key_hold",
                description: "Hold or release a key across subsequent actions (drag-select, chords).",
                inputSchema: schema([
                    "key": prop("string", "Key or chord, e.g. shift or cmd"),
                    "action": prop("string", "down | up", values: ["down", "up"]),
                ], required: ["key", "action"])
            ) { kernel, args in
                let key = try str(args, "key", required: true)!
                let action = (try str(args, "action", required: true) ?? "down").lowercased()
                return ToolResult(text: try kernel.keyHold(key, down: action == "down"))
            },

            ToolDefinition(
                name: "cua_stop",
                description: "Release everything still held down (keys, mouse buttons). Use after an interruption.",
                inputSchema: schema([:], required: [])
            ) { kernel, _ in
                ToolResult(text: try kernel.stop())
            },

            ToolDefinition(
                name: "cua_permissions",
                description: "Report Accessibility / Screen Recording permission status for this process.",
                inputSchema: schema([:], required: [])
            ) { kernel, _ in
                let perms = kernel.permissions()
                return ToolResult(text: "accessibility=\(perms.accessibility ? "granted" : "missing")  screenRecording=\(perms.screenRecording ? "granted" : "missing")  \(perms.summary)",
                                  isError: !perms.allGranted,
                                  structured: ["accessibility": .bool(perms.accessibility),
                                               "screenRecording": .bool(perms.screenRecording)])
            },
        ]
    }
}
