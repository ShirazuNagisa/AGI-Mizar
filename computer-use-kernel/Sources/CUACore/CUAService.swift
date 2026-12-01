import Foundation
import AppKit
import ApplicationServices

public enum CUAButton: String {
    case left, right, middle

    var cgButton: CGMouseButton {
        switch self {
        case .left: return .left
        case .right: return .right
        case .middle: return .center
        }
    }
}

/// `get_app_state` 的返回：文本树（变化部分）+ 可选的窗口截图 + 元数据。
public struct AppStateResult {
    public let appName: String
    public let bundleID: String?
    public let pid: pid_t
    public let windowID: Int?
    public let windowTitle: String?
    public let windowFrame: CUARect?
    public let scale: Double
    public let stateEpoch: Int
    public let snapshotId: String
    public let text: String
    public let elementCount: Int
    public let changedCount: Int
    public let screenshotPNG: Data?
    public let screenshotPath: String?
    public let screenshotWidth: Int?
    public let screenshotHeight: Int?
    public let notes: [String]
}

/// 一个应用的会话：保存最近一次快照（元素索引 → AX 元素）。
public final class AppSession {
    public let key: String
    public var info: AppInfo
    public var snapshot: AXSnapshot
    public var stateAt: Date
    public var turn: Int
    public let appBundleId: String?
    public let windowID: Int?
    public var stateEpoch: Int
    public var snapshotId: String
    public var screenshotAvailable: Bool
    public var screenshotScale: Double?

    init(key: String, info: AppInfo, snapshot: AXSnapshot, appBundleId: String?,
         windowID: Int?, stateEpoch: Int, snapshotId: String,
         screenshotAvailable: Bool = false, screenshotScale: Double? = nil) {
        self.key = key
        self.info = info
        self.snapshot = snapshot
        self.stateAt = Date()
        self.turn = 1
        self.appBundleId = appBundleId
        self.windowID = windowID
        self.stateEpoch = stateEpoch
        self.snapshotId = snapshotId
        self.screenshotAvailable = screenshotAvailable
        self.screenshotScale = screenshotScale
    }
}

/// 内核门面：MCP 服务、CLI、AGI Mizar 的 Rust 侧都调用这一层。
/// 语义对齐 ChatGPT 的 computer-use：先 `get_app_state`，再用它返回的元素索引操作。
public final class CUAService {
    public let policy: CUAPolicy
    public let approval: CUAApprovalProvider
    public let brokerMode: Bool
    public let cancellation: CUACancellationController
    public var screenshotDirectory: String
    public var saveScreenshotsToDisk: Bool
    /// 合成输入的唯一入口：坐标/键盘事件只投递给目标进程，不激活应用。
    public let input: CUAInput
    /// 键盘输入前的进程内焦点绑定（AX 层，不抢系统前台）。
    public let focusBinder: CUAFocusBinding
    /// 唯一能把应用切到前台的通道：显式 `activate_window` 与键盘动作的前台闸门共用。
    public let activator: CUAApplicationActivating
    /// 系统前台判定（AX `AXFocusedApplication` 权威，`NSWorkspace` 兜底）。
    public let frontmostProbe: CUAFrontmostProbing
    /// 键盘动作前目标不在前台时，是否允许用 `activator` 把它切到前台。
    /// 关掉后键盘动作在后台目标上直接返回 `WINDOW_NOT_FRONT`。
    public var autoActivateKeyboardTarget: Bool
    public var log: (String) -> Void

    /// 音频落盘目录（`~/Library/Caches/agi-mizar/cu/audio`），与截图同族。
    public let audioDirectory: String
    /// 音频采集通道工厂：默认系统声音优先、麦克风回退；测试注入假实现。
    public let audioCaptureFactory: CUAAudioCaptureFactory

    private var sessions: [String: AppSession] = [:]
    private let lock = NSLock()
    private let previewSession = CUAPreviewSession()
    private let audioLock = NSLock()
    private let audioQueue = DispatchQueue(label: "me.shirazu.agimizar.cua.audio-timer")
    private var audioSession: AudioRecordingSession?
    /// 自动停止（到达 maxDuration）后保留一次结果：之后补发的 stop 仍返回已录内容。
    private var lastAutoStoppedAudio: CUAAudioResult?

    public init(policy: CUAPolicy = .default,
                approval: CUAApprovalProvider = AllowAllApproval(),
                brokerMode: Bool = false,
                cancellation: CUACancellationController = CUACancellationController(),
                installCancelSignal: Bool = false,
                screenshotDirectory: String = NSTemporaryDirectory() + "cua-shots",
                saveScreenshotsToDisk: Bool = true,
                input: CUAInput = .shared,
                focusBinder: CUAFocusBinding = CUAAXFocusBinder(),
                activator: CUAApplicationActivating = CUAWindowActivator(),
                frontmostProbe: CUAFrontmostProbing = CUAAXFrontmostProbe(),
                autoActivateKeyboardTarget: Bool = true,
                audioDirectory: String = CUAService.defaultAudioDirectory(),
                audioCaptureFactory: @escaping CUAAudioCaptureFactory = CUAAudioCaptures.startBestAvailable,
                log: @escaping (String) -> Void = { _ in }) {
        var effectivePolicy = policy
        if brokerMode {
            effectivePolicy.denySensitiveApps = true
        }
        self.policy = effectivePolicy
        self.approval = approval
        self.brokerMode = brokerMode
        self.cancellation = cancellation
        self.screenshotDirectory = screenshotDirectory
        self.saveScreenshotsToDisk = brokerMode ? false : saveScreenshotsToDisk
        self.input = input
        self.focusBinder = focusBinder
        self.activator = activator
        self.frontmostProbe = frontmostProbe
        self.autoActivateKeyboardTarget = autoActivateKeyboardTarget
        self.audioDirectory = audioDirectory
        self.audioCaptureFactory = audioCaptureFactory
        self.log = log
        if installCancelSignal {
            self.cancellation.installSignalHandler()
        }
    }

    // MARK: - 基础

    /// 只保留最近 `keep` 张状态截图：每次 get_app_state 都会写一张，不回收会把缓存目录撑爆。
    static func pruneShots(_ directory: String, keep: Int) {
        let fm = FileManager.default
        guard let names = try? fm.contentsOfDirectory(atPath: directory) else { return }
        let shots = names.filter { $0.hasPrefix("state-") && $0.hasSuffix(".png") }.sorted()
        guard shots.count > keep else { return }
        for name in shots.dropLast(keep) {
            try? fm.removeItem(atPath: (directory as NSString).appendingPathComponent(name))
        }
    }

    public func permissions() -> CUAPermissions { CUAPermissions.current() }

    public func listApps(includeInstalled: Bool = true, limit: Int = 200) -> [AppInfo] {
        AppCatalog.list(includeInstalled: includeInstalled, limit: limit)
    }

    public func doctor() -> [String: String] {
        let perms = permissions()
        var out: [String: String] = [
            "accessibility": perms.accessibility ? "granted" : "missing",
            "screenRecording": perms.screenRecording ? "granted" : "missing",
            "osVersion": ProcessInfo.processInfo.operatingSystemVersionString,
        ]
        out["sessions"] = "\(sessions.count)"
        return out
    }

    // MARK: - 状态

    @discardableResult
    public func getAppState(app query: String, query filter: String? = nil,
                            includeScreenshot: Bool = true, disableDiff: Bool = false,
                            maxDepth: Int = 40, maxNodes: Int = 3000,
                            scale: Double? = nil) throws -> AppStateResult {
        guard !brokerMode else {
            throw CUAError.protocolViolation("broker mode requires appBundleId and windowId")
        }
        let info = try resolveApp(query)
        let key = sessionKey(info)
        let pid = info.pid ?? 0
        guard pid > 0 else {
            throw CUAError.appNotFound("\(info.name) 没有在运行，先 launch_app")
        }
        guard let window = keyWindow(pid: pid, appName: info.name) else {
            throw CUAError.windowNotFound(info.name)
        }
        let windowFrame = window.frame() ?? info.windows.first?.frame ?? CUARect(x: 0, y: 0, width: 0, height: 0)
        let cgWindow = windowNumber(pid: pid, frame: windowFrame, title: window.title)
        return try captureState(
            info: info,
            axWindow: window,
            windowID: cgWindow,
            windowFrame: windowFrame,
            key: key,
            query: filter,
            includeScreenshot: includeScreenshot,
            disableDiff: disableDiff,
            maxDepth: maxDepth,
            maxNodes: maxNodes,
            scale: scale,
            verifyWindow: nil
        )
    }

    @discardableResult
    public func getAppState(appBundleId: String, windowId: Int, query filter: String? = nil,
                            includeScreenshot: Bool = true, disableDiff: Bool = false,
                            maxDepth: Int = 40, maxNodes: Int = 3000,
                            scale: Double? = nil) throws -> AppStateResult {
        guard brokerMode else {
            throw CUAError.protocolViolation("exact appBundleId/windowId state is only available in broker mode")
        }
        let target = try resolveBrokerTarget(appBundleId: appBundleId, windowId: windowId)
        let info = appInfo(for: target)
        guard let window = exactAXWindow(
            pid: target.appPid,
            windowId: windowId,
            frame: target.window.frame,
            title: target.window.title
        ) else {
            throw CUAError.windowGone(
                "CGWindowID \(windowId) has no matching accessibility window "
                + "for pid \(target.appPid)"
            )
        }
        let key = brokerSessionKey(bundleID: appBundleId, windowID: windowId)
        let result = try captureState(
            info: info,
            axWindow: window,
            windowID: windowId,
            windowFrame: target.window.frame,
            key: key,
            query: filter,
            includeScreenshot: includeScreenshot,
            disableDiff: disableDiff,
            maxDepth: maxDepth,
            maxNodes: maxNodes,
            scale: scale,
            verifyWindow: {
                _ = try self.verifyBrokerTarget(
                    appBundleId: appBundleId,
                    windowId: windowId,
                    expectedPid: target.appPid
                )
            }
        )
        return result
    }

    private func captureState(info: AppInfo, axWindow: AXElement, windowID: Int?,
                              windowFrame: CUARect, key: String, query filter: String?,
                              includeScreenshot: Bool, disableDiff: Bool,
                              maxDepth: Int, maxNodes: Int, scale: Double?,
                              verifyWindow: (() throws -> Void)?) throws -> AppStateResult {
        let pid = info.pid ?? 0
        guard pid > 0 else {
            throw CUAError.appNotFound("\(info.name) 没有在运行，先 launch_app")
        }
        var notes: [String] = []
        let screenScale = scale ?? CUAScreen.scale(for: windowFrame)
        try checkpoint("get_app_state")

        var screenshot: CaptureResult?
        var screenshotPath: String?
        if includeScreenshot {
            do {
                let shot = try CUAStateScreenshot.capture(
                    windowId: windowID,
                    windowFrame: windowFrame,
                    scale: screenScale,
                    frames: previewSession,
                    checkpoint: { try self.checkpoint("screenshot") },
                    fallback: {
                        try CUACapture.captureWindow(
                            pid: pid,
                            windowNumber: windowID,
                            frameHint: windowFrame,
                            checkpoint: { try self.checkpoint("screenshot") }
                        )
                    }
                )
                try checkpoint("get_app_state")
                screenshot = shot
                // broker 模式也要落盘：契约里 screenshot.url 是给模型和宿主引用文件用的，
                // 只把 base64 塞进上下文既贵又没法回溯；落盘后用固定名额回收。
                if saveScreenshotsToDisk || brokerMode {
                    let path = (screenshotDirectory as NSString)
                        .appendingPathComponent("state-\(pid)-\(Int(Date().timeIntervalSince1970)).png")
                    do {
                        try CUACapture.write(shot.pngData, to: path)
                        screenshotPath = path
                        CUAService.pruneShots(screenshotDirectory, keep: 20)
                    } catch {
                        notes.append("截图落盘失败：\(error)")
                    }
                }
            } catch let error as CUAError {
                // broker 模式坐标输入依赖截图证据：截图失败必须整体失败关闭，
                // 不能像本地模式那样降级为 notes 里的提示后继续。
                if brokerMode { throw error }
                notes.append("截图不可用：\(error.code) \(error.message)")
            } catch {
                if brokerMode { throw CUAError.captureFailed(error.localizedDescription) }
                notes.append("截图不可用：\(error.localizedDescription)")
            }
        }
        if brokerMode && includeScreenshot && screenshot == nil {
            throw screenshotUnavailable("broker mode requires a captured window screenshot")
        }

        let builder = AXTreeBuilder(
            maxDepth: maxDepth,
            maxNodes: maxNodes,
            query: filter,
            checkpoint: { try self.checkpoint("get_app_state") }
        )
        let snapshot = try builder.build(
            window: axWindow,
            appName: info.name,
            bundleID: info.bundleID,
            pid: pid,
            scale: screenScale,
            windowNumber: windowID,
            screenshotPath: screenshotPath,
            screenshotWidth: screenshot?.pixelWidth,
            screenshotHeight: screenshot?.pixelHeight
        )
        try checkpoint("get_app_state")

        let previous = sessions[key]?.snapshot
        let diff = disableDiff ? (snapshot.text(), snapshot.nodes.count) : snapshot.diff(against: previous)
        if snapshot.nodes.count >= maxNodes { notes.append("元素数达到上限 \(maxNodes)，树被截断") }
        if windowID == nil { notes.append("该窗口不在当前桌面空间，截图可能失败") }
        try verifyWindow?()
        try checkpoint("get_app_state")

        let stateEpoch = (sessions[key]?.stateEpoch ?? 0) + 1
        let snapshotId = "snapshot-\(stateEpoch)"
        let result = AppStateResult(
            appName: info.name, bundleID: info.bundleID, pid: pid,
            windowID: windowID,
            windowTitle: axWindow.title, windowFrame: windowFrame, scale: screenScale,
            stateEpoch: stateEpoch, snapshotId: snapshotId,
            text: diff.0, elementCount: snapshot.nodes.count, changedCount: diff.1,
            screenshotPNG: screenshot?.pngData, screenshotPath: screenshotPath,
            screenshotWidth: screenshot?.pixelWidth, screenshotHeight: screenshot?.pixelHeight,
            notes: notes
        )
        let screenshotAvailable = screenshot.map {
            !$0.pngData.isEmpty && $0.pixelWidth > 0 && $0.pixelHeight > 0
                && $0.scale.isFinite && $0.scale > 0
        } ?? false
        let screenshotScale = screenshotAvailable ? screenshot?.scale : nil

        lock.lock()
        if let existing = sessions[key] {
            existing.snapshot = snapshot
            existing.info = info
            existing.stateAt = Date()
            existing.turn += 1
            existing.stateEpoch = stateEpoch
            existing.snapshotId = snapshotId
            existing.screenshotAvailable = screenshotAvailable
            existing.screenshotScale = screenshotScale
        } else {
            sessions[key] = AppSession(
                key: key,
                info: info,
                snapshot: snapshot,
                appBundleId: info.bundleID,
                windowID: windowID,
                stateEpoch: stateEpoch,
                snapshotId: snapshotId,
                screenshotAvailable: screenshotAvailable,
                screenshotScale: screenshotScale
            )
        }
        lock.unlock()
        log("get_app_state app=\(info.name) pid=\(pid) nodes=\(snapshot.nodes.count) changed=\(diff.1)")
        return result
    }

    public func sessionInfo(app query: String) -> [String: Any]? {
        guard let info = AppCatalog.resolve(query) else { return nil }
        return sessionInfo(resolved: info)
    }

    private func sessionInfo(resolved info: AppInfo) -> [String: Any]? {
        guard let session = sessions[sessionKey(info)] else { return nil }
        return [
            "app": session.info.name,
            "bundleID": session.info.bundleID ?? "",
            "pid": Int(session.info.pid ?? 0),
            "turn": session.turn,
            "elements": session.snapshot.nodes.count,
            "stateAt": ISO8601DateFormatter().string(from: session.stateAt),
        ]
    }

    // MARK: - 操作（对齐 ChatGPT 的 10 个工具 + paste）

    public func click(app query: String, elementIndex: String? = nil, x: Double? = nil, y: Double? = nil,
                      clickCount: Int = 1, button: CUAButton = .left, key: String? = nil,
                      windowId: Int? = nil, stateEpoch: Int? = nil, snapshotId: String? = nil) throws -> String {
        try checkpoint("click")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        let flags = try key.map { try CUAKeyParser.parse($0).flags } ?? []

        if let elementIndex {
            let node = try resolveNode(session: session, index: elementIndex)
            guard let element = session.snapshot.element(Int(elementIndex) ?? -1) else {
                throw CUAError.elementNotFound(elementIndex)
            }
            try validate(node: node, element: element)
            if clickCount == 1, button == .left, node.actions.contains(kAXPressAction) {
                try verifyBrokerTargetIfNeeded(session)
                try checkpoint("click")
                if element.perform(kAXPressAction) {
                    try checkpoint("click")
                    log("click app=\(info.name) element=\(elementIndex) AXPress")
                    return "已在 \(info.name) 上按下 \(node.role)「\(node.title ?? node.value ?? "")」"
                }
            }
            guard let frame = node.frame ?? element.frame() else {
                throw CUAError.actionUnsupported("click", role: node.role)
            }
            let p = frame.center
            let target = try verifyBrokerTargetIfNeeded(session)
            _ = try requireCoordinateScreenshotEvidence(
                session,
                operation: "click coordinate fallback",
                expectedWindowID: session.windowID,
                currentWindowFrame: target?.window.frame,
                currentWindowScale: target.map { CUAScreen.scale(for: $0.window.frame) }
            )
            try postClick(
                pid: info.pid ?? 0,
                point: p,
                clickCount: clickCount,
                button: button,
                flags: flags
            )
            try checkpoint("click")
            log("click app=\(info.name) element=\(elementIndex) at=\(Int(p.x)),\(Int(p.y))")
            return "已点击 \(info.name) 的 \(node.role)「\(node.title ?? node.value ?? "")」@\(Int(p.x)),\(Int(p.y))"
        }

        guard let x, let y else {
            throw CUAError.invalidArgument("click 需要 element_index，或同时给 x 和 y（截图像素坐标）")
        }
        let target = try verifyBrokerTargetIfNeeded(session)
        let scale = try requireCoordinateScreenshotEvidence(
            session,
            operation: "click",
            expectedWindowID: session.windowID,
            currentWindowFrame: target?.window.frame,
            currentWindowScale: target.map { CUAScreen.scale(for: $0.window.frame) }
        )
        let point = CUAGeometry.toScreenPoint(
            window: windowGeometry(for: session, scale: scale), x: x, y: y
        )
        try postClick(
            pid: info.pid ?? 0,
            point: point,
            clickCount: clickCount,
            button: button,
            flags: flags
        )
        try checkpoint("click")
        log("click app=\(info.name) px=\(Int(x)),\(Int(y)) pt=\(Int(point.x)),\(Int(point.y)) scale=\(scale)")
        return "已点击 \(info.name) 截图像素 (\(Int(x)),\(Int(y)))（换算为 \(Int(point.x)),\(Int(point.y))pt）"
    }

    public func drag(app query: String, fromX: Double, fromY: Double, toX: Double, toY: Double,
                     key: String? = nil, windowId: Int? = nil, stateEpoch: Int? = nil,
                     snapshotId: String? = nil) throws -> String {
        try checkpoint("drag")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        let target = try verifyBrokerTargetIfNeeded(session)
        let scale = try requireCoordinateScreenshotEvidence(
            session,
            operation: "drag",
            expectedWindowID: session.windowID,
            currentWindowFrame: target?.window.frame,
            currentWindowScale: target.map { CUAScreen.scale(for: $0.window.frame) }
        )
        let geometry = windowGeometry(for: session, scale: scale)
        let from = CUAGeometry.toScreenPoint(window: geometry, x: fromX, y: fromY)
        let to = CUAGeometry.toScreenPoint(window: geometry, x: toX, y: toY)
        let flags = try key.map { try CUAKeyParser.parse($0).flags } ?? []
        try postDrag(pid: info.pid ?? 0, from: from, to: to, flags: flags)
        try checkpoint("drag")
        log("drag app=\(info.name) from=\(Int(fromX)),\(Int(fromY)) origin=\(Int(geometry.origin.x)),\(Int(geometry.origin.y)) to=\(Int(to.x)),\(Int(to.y))")
        return "已在 \(info.name) 从 (\(Int(fromX)),\(Int(fromY))) 拖到 (\(Int(toX)),\(Int(toY)))（截图像素，窗口原点 \(Int(geometry.origin.x)),\(Int(geometry.origin.y))）"
    }

    public func scroll(app query: String, elementIndex: String, direction: String, pages: Double = 1,
                       windowId: Int? = nil, stateEpoch: Int? = nil,
                       snapshotId: String? = nil) throws -> String {
        try checkpoint("scroll")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        let node = try resolveNode(session: session, index: elementIndex)
        let dir = direction.lowercased()
        let actionName: String
        switch dir {
        case "up", "u": actionName = "AXScrollUpByPage"
        case "down", "d": actionName = "AXScrollDownByPage"
        case "left", "l": actionName = "AXScrollLeftByPage"
        case "right", "r": actionName = "AXScrollRightByPage"
        default: throw CUAError.invalidArgument("direction 必须是 up/down/left/right")
        }
        // 首选 AX 的「按页滚动」动作：不依赖指针位置，后台窗口也能滚，Notes 这类
        // 忽略合成滚轮事件的应用也照样生效。
        // 先沿快照里的 parentIndex 往上找（不依赖 AXParent 属性，很多应用不实现它）
        var scroller: AXElement?
        var cursor: AXNodeSnapshot? = node
        var guardCount = 0
        while let current = cursor, guardCount < 16 {
            if current.actions.contains(actionName) { scroller = current.element; break }
            cursor = current.parentIndex.flatMap { session.snapshot.node($0) }
            guardCount += 1
        }
        if scroller == nil {
            scroller = node.element.firstAncestor(where: { $0.actions().contains(actionName) })
        }
        if let scroller {
            let times = max(1, Int(ceil(pages)))
            var performed = 0
            for _ in 0..<times {
                try verifyBrokerTargetIfNeeded(session)
                try checkpoint("scroll")
                if scroller.perform(actionName) { performed += 1 }
            }
            if performed > 0 {
                try checkpoint("scroll")
                log("scroll app=\(info.name) element=\(elementIndex) AX-\(actionName) x\(performed)")
                return "已滚动 \(info.name) 的 \(node.role)（\(direction) \(performed) 页，AX 动作）"
            }
        }
        // 第二档：直接改所属 AXScrollArea 里滚动条的 AXValue（很多应用不实现 AXScroll*ByPage，
        // 但滚动条的值是可写的，Notes 就是这种）。
        var scrollArea: AXNodeSnapshot?
        var walker: AXNodeSnapshot? = node
        var walks = 0
        while let current = walker, walks < 16 {
            if current.role == "AXScrollArea" { scrollArea = current; break }
            walker = current.parentIndex.flatMap { session.snapshot.node($0) }
            walks += 1
        }
        if let scrollArea, let bar = scrollArea.element.children().first(where: { $0.role == "AXScrollBar" }),
           let raw = bar.attribute(kAXValueAttribute) as? NSNumber {
            let delta = pages * 0.1 * ((dir == "up" || dir == "u" || dir == "left" || dir == "l") ? -1 : 1)
            let target = min(1, max(0, raw.doubleValue + delta))
            try verifyBrokerTargetIfNeeded(session)
            try checkpoint("scroll")
            if bar.set(kAXValueAttribute, target as CFNumber) {
                try checkpoint("scroll")
                log("scroll app=\(info.name) scrollbar \(raw.doubleValue) -> \(target)")
                return "已滚动 \(info.name) 的 \(node.role)（\(direction) \(pages) 页，滚动条值 \(String(format: "%.2f", raw.doubleValue)) → \(String(format: "%.2f", target))）"
            }
        }

        guard let frame = node.frame else { throw CUAError.actionUnsupported("scroll", role: node.role) }
        try verifyBrokerTargetIfNeeded(session)
        try postScroll(pid: info.pid ?? 0, at: frame.center, direction: direction, pages: pages)
        try checkpoint("scroll")
        log("scroll app=\(info.name) element=\(elementIndex) dir=\(direction) pages=\(pages)")
        return "已滚动 \(info.name) 的 \(node.role)（\(direction) \(pages) 页）"
    }

    public func pressKey(app query: String, key: String, windowId: Int? = nil,
                         stateEpoch: Int? = nil, snapshotId: String? = nil) throws -> String {
        try checkpoint("press_key")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        let chord = try CUAKeyParser.parse(key)
        try verifyBrokerTargetIfNeeded(session)
        let pid = info.pid ?? 0
        // 键盘事件虽然按 pid 投递，但仍要求目标应用是系统前台：窗口不在前台时
        // 先走唯一的激活通道，2s 内确认不到就失败关闭（WINDOW_NOT_FRONT）。
        try ensureKeyboardTarget(pid: pid, appName: info.name)
        // 纯虚拟键（Return / Tab / super+c）不能要求文本 marker；字面量键（中文等
        // 走 unicode 直塞）与 type_text 走同一条自校验路径。
        if let literal = chord.literal, !literal.isEmpty {
            let target = try resolveInputTarget(
                pid: pid, session: session, explicit: nil, forText: true, operation: "press_key"
            )
            try deliverTextInput(
                operation: "press_key", pid: pid, windowNumber: session.windowID,
                target: target, marker: literal
            ) {
                try self.postKey(pid: pid, key: key, windowNumber: session.windowID)
            }
        } else {
            let target = try resolveInputTarget(
                pid: pid, session: session, explicit: nil, forText: false, operation: "press_key"
            )
            try focusBinder.bindElementFocus(pid: pid, windowNumber: session.windowID, element: target)
            try postKey(pid: pid, key: key, windowNumber: session.windowID)
        }
        try checkpoint("press_key")
        log("press_key app=\(info.name) key=\(key)")
        return "已在 \(info.name) 按下 \(key)"
    }

    public func typeText(app query: String, text: String, windowId: Int? = nil,
                         stateEpoch: Int? = nil, snapshotId: String? = nil) throws -> String {
        try checkpoint("type_text")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        try verifyBrokerTargetIfNeeded(session)
        let pid = info.pid ?? 0
        try ensureKeyboardTarget(pid: pid, appName: info.name)
        guard !text.isEmpty else {
            log("type_text app=\(info.name) chars=0")
            return "已向 \(info.name) 输入 0 个字符"
        }
        let target = try resolveInputTarget(
            pid: pid, session: session, explicit: nil, forText: true, operation: "type_text"
        )
        try deliverTextInput(
            operation: "type_text", pid: pid, windowNumber: session.windowID,
            target: target, marker: text
        ) {
            try self.postType(pid: pid, text: text, windowNumber: session.windowID)
        }
        try checkpoint("type_text")
        log("type_text app=\(info.name) chars=\(text.count)")
        return "已向 \(info.name) 输入 \(text.count) 个字符"
    }

    public func setValue(app query: String, elementIndex: String, value: String,
                         windowId: Int? = nil, stateEpoch: Int? = nil,
                         snapshotId: String? = nil) throws -> String {
        try checkpoint("set_value")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        let node = try resolveNode(session: session, index: elementIndex)
        guard let element = session.snapshot.element(Int(elementIndex) ?? -1) else {
            throw CUAError.elementNotFound(elementIndex)
        }
        try validate(node: node, element: element)
        try CUASecureField.requireMutable(element: element, operation: "set_value")
        try verifyBrokerTargetIfNeeded(session)
        try checkpoint("set_value")
        try CUAText.setValue(
            element: element,
            value: value,
            pid: info.pid ?? 0,
            input: input,
            prepareKeyboard: {
                try self.requireKeyWindow(pid: info.pid ?? 0, windowNumber: session.windowID)
            },
            checkpoint: { try self.checkpoint("set_value") }
        )
        try checkpoint("set_value")
        log("set_value app=\(info.name) element=\(elementIndex)")
        return "已把 \(info.name) 的 \(node.role) 设为「\(value.prefix(60))」"
    }

    public func selectText(app query: String, elementIndex: String, text: String,
                           prefix: String? = nil, suffix: String? = nil,
                           selection: TextSelectionMode = .text, windowId: Int? = nil,
                           stateEpoch: Int? = nil, snapshotId: String? = nil) throws -> String {
        try checkpoint("select_text")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        let node = try resolveNode(session: session, index: elementIndex)
        guard let element = session.snapshot.element(Int(elementIndex) ?? -1) else {
            throw CUAError.elementNotFound(elementIndex)
        }
        try validate(node: node, element: element)
        try CUASecureField.requireMutable(element: element, operation: "select_text")
        try verifyBrokerTargetIfNeeded(session)
        try checkpoint("select_text")
        let range = try CUAText.selectText(
            element: element,
            text: text,
            prefix: prefix,
            suffix: suffix,
            mode: selection,
            checkpoint: { try self.checkpoint("select_text") }
        )
        try checkpoint("select_text")
        log("select_text app=\(info.name) element=\(elementIndex) range=\(range.location),\(range.length)")
        return "已在 \(info.name) 的 \(node.role) 里选中「\(text.prefix(40))」（\(selection.rawValue)）"
    }

    public func performSecondaryAction(app query: String, elementIndex: String, action: String,
                                       windowId: Int? = nil, stateEpoch: Int? = nil,
                                       snapshotId: String? = nil) throws -> String {
        try checkpoint("perform_secondary_action")
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        let node = try resolveNode(session: session, index: elementIndex)
        guard let element = session.snapshot.element(Int(elementIndex) ?? -1) else {
            throw CUAError.elementNotFound(elementIndex)
        }
        guard node.actions.contains(action) || element.actions().contains(action) else {
            throw CUAError.actionUnsupported(action, role: node.role)
        }
        try CUASecureField.requireMutable(element: element, operation: "perform_secondary_action")
        try verifyBrokerTargetIfNeeded(session)
        try checkpoint("perform_secondary_action")
        guard element.perform(action) else {
            throw CUAError.actionUnsupported(action, role: node.role)
        }
        try checkpoint("perform_secondary_action")
        log("perform_secondary_action app=\(info.name) element=\(elementIndex) action=\(action)")
        return "已对 \(info.name) 的 \(node.role) 执行 \(action)"
    }

    public func paste(app query: String, text: String, format: PasteFormat = .text,
                      elementIndex: String? = nil, restoreClipboard: Bool = true,
                      windowId: Int? = nil, stateEpoch: Int? = nil,
                      snapshotId: String? = nil) throws -> String {
        try checkpoint("paste")
        if brokerMode && !restoreClipboard {
            throw CUAError.protocolViolation("broker 模式不允许 restore_clipboard=false")
        }
        let (info, session) = try requireSession(
            query,
            windowId: windowId,
            stateEpoch: stateEpoch,
            snapshotId: snapshotId
        )
        var element: AXElement?
        if let elementIndex {
            let node = try resolveNode(session: session, index: elementIndex)
            guard let candidate = session.snapshot.element(Int(elementIndex) ?? -1) else {
                throw CUAError.elementNotFound(elementIndex)
            }
            try validate(node: node, element: candidate)
            element = candidate
        }
        let target = try resolveInputTarget(
            pid: info.pid ?? 0, session: session, explicit: element, forText: true, operation: "paste"
        )
        try CUASecureField.requireMutable(element: target, operation: "paste")
        try verifyBrokerTargetIfNeeded(session)
        let pid = info.pid ?? 0
        try ensureKeyboardTarget(pid: pid, appName: info.name)
        // HTML 粘贴进 AXValue 的不是原文（标签会被渲染），只有纯文本/markdown 能
        // 用原文做 marker 自校验；富文本仍做焦点绑定，但不做文本回读判定。
        let marker: String? = format == .html ? nil : text
        try deliverTextInput(
            operation: "paste", pid: pid, windowNumber: session.windowID,
            target: target, marker: marker
        ) {
            try CUAText.paste(
                element: target,
                text: text,
                pid: pid,
                format: format,
                restoreClipboard: restoreClipboard,
                input: self.input,
                prepare: { try CUAAXFocusBinder.requireElementFocused(target, pid: pid) },
                checkpoint: { try self.checkpoint("paste") }
            )
        }
        try checkpoint("paste")
        log("paste app=\(info.name) chars=\(text.count) format=\(format.rawValue)")
        return "已粘贴 \(text.count) 个字符到 \(info.name)（\(format.rawValue)）"
    }

    // MARK: - 扩展（ChatGPT 的 macOS 面没有、通用工具需要）

    public func capture(app query: String? = nil, fullScreen: Bool = false) throws -> CaptureResult {
        if brokerMode {
            throw CUAError.captureFailed("broker 模式截图关闭：截图端到端安全尚未验证")
        }
        try checkpoint("screenshot")
        if fullScreen || query == nil {
            return try CUACapture.captureDisplay(checkpoint: { try self.checkpoint("screenshot") })
        }
        let info = try resolveApp(query!)
        guard let pid = info.pid, let window = keyWindow(pid: pid, appName: info.name) else {
            throw CUAError.windowNotFound(info.name)
        }
        let frame = window.frame() ?? CUARect(x: 0, y: 0, width: 0, height: 0)
        let number = windowNumber(pid: pid, frame: frame, title: window.title)
        return try CUACapture.captureWindow(
            pid: pid,
            windowNumber: number,
            frameHint: frame,
            checkpoint: { try self.checkpoint("screenshot") }
        )
    }

    // MARK: - 音频录制

    /// `~/Library/Caches/agi-mizar/cu/audio`。`cua-mcp` 以 App 身份运行时
    /// 由 `FileManager` 解析当前用户的 Caches 目录，测试可覆写。
    public static func defaultAudioDirectory() -> String {
        let base = FileManager.default.urls(for: .cachesDirectory, in: .userDomainMask).first
            ?? URL(fileURLWithPath: NSTemporaryDirectory(), isDirectory: true)
        return base
            .appendingPathComponent("agi-mizar", isDirectory: true)
            .appendingPathComponent("cu", isDirectory: true)
            .appendingPathComponent("audio", isDirectory: true)
            .path
    }

    public static let defaultAudioMaxDurationMs = 60_000
    public static let maximumAudioDurationMs = 300_000

    private struct AudioRecordingSession {
        let capture: CUAAudioCapture
        let fileURL: URL
        let maxDurationMs: Int
        let timer: DispatchSourceTimer
    }

    /// 开始录制。重复 start、非法时长都抛 `INVALID_ARGUMENT`。
    @discardableResult
    public func startAudioRecording(maxDurationMs: Int? = nil) throws -> (maxDurationMs: Int, source: CUAAudioSource) {
        let duration = maxDurationMs ?? Self.defaultAudioMaxDurationMs
        guard duration > 0, duration <= Self.maximumAudioDurationMs else {
            throw CUAError.invalidArgument(
                "maxDurationMs 必须在 1...\(Self.maximumAudioDurationMs) 之间（收到 \(duration)）"
            )
        }

        audioLock.lock()
        defer { audioLock.unlock() }
        guard audioSession == nil else {
            throw CUAError.invalidArgument("音频录制已在进行中，先调用 stop_audio_recording")
        }
        // 新的 start 作废上一轮自动停止留下的一次性结果。
        lastAutoStoppedAudio = nil

        let directory = URL(fileURLWithPath: audioDirectory, isDirectory: true)
        do {
            try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        } catch {
            throw CUAError.internalError("无法创建音频目录：\(error.localizedDescription)")
        }
        let fileURL = directory.appendingPathComponent("\(UUID().uuidString).wav")
        let capture = try audioCaptureFactory(fileURL)
        try capture.start(fileURL: fileURL)

        let timer = DispatchSource.makeTimerSource(queue: audioQueue)
        timer.schedule(deadline: .now() + .milliseconds(duration))
        timer.setEventHandler { [weak self] in
            self?.finishAudioRecording(automatically: true)
        }
        timer.resume()
        audioSession = AudioRecordingSession(
            capture: capture,
            fileURL: fileURL,
            maxDurationMs: duration,
            timer: timer
        )
        log("audio recording started source=\(capture.source.rawValue) maxDurationMs=\(duration)")
        return (duration, capture.source)
    }

    /// 停止录制并返回落盘结果。若已因 maxDuration 自动停止，仍返回那次结果；
    /// 从未开始或已显式 stop 过则抛 `INVALID_ARGUMENT`。
    public func stopAudioRecording() throws -> CUAAudioResult {
        audioLock.lock()
        defer { audioLock.unlock() }
        if let session = audioSession {
            let result = finishAudioLocked(session)
            lastAutoStoppedAudio = nil
            log("audio recording stopped source=\(result.source.rawValue) durationMs=\(result.durationMs)")
            return result
        }
        if let result = lastAutoStoppedAudio {
            lastAutoStoppedAudio = nil
            log("audio recording auto-stopped result returned durationMs=\(result.durationMs)")
            return result
        }
        throw CUAError.invalidArgument("当前没有进行中的音频录制")
    }

    private func finishAudioRecording(automatically: Bool) {
        audioLock.lock()
        defer { audioLock.unlock() }
        guard let session = audioSession else { return }
        let result = finishAudioLocked(session)
        if automatically {
            lastAutoStoppedAudio = result
            log("audio recording auto-stopped source=\(result.source.rawValue) durationMs=\(result.durationMs)")
        }
    }

    /// 调用方必须持有 `audioLock`。
    private func finishAudioLocked(_ session: AudioRecordingSession) -> CUAAudioResult {
        session.timer.cancel()
        audioSession = nil
        let summary = session.capture.stop()
        return CUAAudioResult(
            fileURL: session.fileURL,
            durationMs: summary.durationMs,
            sampleRate: summary.sampleRate,
            channels: summary.channels,
            source: session.capture.source
        )
    }

    public func listWindows(app query: String) throws -> [WindowInfo] {
        try checkpoint("list_windows")
        let info = try resolveApp(query)
        guard let pid = info.pid else { throw CUAError.appNotFound("\(info.name) 没有在运行") }
        try checkpoint("list_windows")
        return AppCatalog.windows(for: pid)
    }

    public func activateWindow(app query: String, title: String? = nil) throws -> String {
        try checkpoint("activate_window")
        let info = try resolveApp(query)
        guard let pid = info.pid else { throw CUAError.appNotFound("\(info.name) 没有在运行") }
        let axApp = AXElement.application(pid: pid)
        let windows = axApp.elements(kAXWindowsAttribute)
        let target: AXElement?
        if let title {
            target = windows.first { ($0.title ?? "").lowercased().contains(title.lowercased()) }
        } else {
            target = axApp.element(kAXMainWindowAttribute) ?? windows.first
        }
        guard let window = target else { throw CUAError.windowNotFound(info.name) }
        try checkpoint("activate_window")
        _ = window.raise()
        // 这是整个内核里唯一允许把应用切到前台的调用点：
        // 只有用户显式调用 `cua_activate_window` 才会走到这里。
        let activated = activator.activate(pid: pid)
        try checkpoint("activate_window")
        let suffix = activated ? "" : "（应用没有报告前台状态）"
        return "已激活 \(info.name) 的窗口「\(window.title ?? "")」\(suffix)"
    }

    public func launchApp(_ query: String, waitForWindow: Bool = true) throws -> AppInfo {
        try checkpoint("launch_app")
        if let running = AppCatalog.resolve(query), running.isRunning {
            return running
        }
        guard let info = AppCatalog.resolve(query) else { throw CUAError.appNotFound(query) }
        try policy.check(info)
        try approval.approve(app: info, reason: "启动并操作应用")
        try checkpoint("launch_app")
        let pid = try AppCatalog.launch(info)
        try checkpoint("launch_app")
        if waitForWindow { _ = AppCatalog.waitForWindow(pid: pid) }
        try checkpoint("launch_app")
        return AppCatalog.resolve(info.bundleID ?? info.name) ?? info
    }

    public func clipboard(read: Bool = true, text: String? = nil, format: PasteFormat = .text) throws -> String {
        try checkpoint("clipboard")
        if read {
            return CUAPinboard.readText() ?? ""
        }
        guard let text else { throw CUAError.invalidArgument("写剪贴板需要 text") }
        _ = CUAPinboard.write(text: text, format: format)
        try checkpoint("clipboard")
        return "已写入剪贴板（\(format.rawValue)，\(text.count) 字符）"
    }

    public func keyHold(_ key: String, down: Bool) throws -> String {
        try checkpoint("key_hold")
        // key_hold 没有 app 参数：投递对象就是当前系统焦点所属进程（只读解析，不激活任何人）。
        let pid = try focusedTargetPid()
        if down {
            try input.keyDown(key, pid: pid, checkpoint: { try self.checkpoint("key_hold") })
        } else {
            try input.keyUp(key, pid: pid, checkpoint: { try self.checkpoint("key_hold") })
        }
        try checkpoint("key_hold")
        return "\(down ? "按住" : "松开") \(key)"
    }

    /// Keep a 4 fps preview of the approved window until `stop` (pause, takeover,
    /// disconnect). A new call for the same window only rebinds the request id.
    public func notePreviewWindow(windowId: Int, requestID: String, sender: SidecarEventWriter) {
        guard brokerMode else { return }
        try? previewSession.start(
            windowId: windowId,
            requestID: requestID,
            brokerMode: brokerMode,
            sampler: self,
            sender: sender
        )
    }

    public func stop() throws -> String {
        previewSession.stop()
        lock.lock()
        sessions.removeAll()
        lock.unlock()
        input.releaseAll()
        cancellation.reset()
        return "已松开所有按键与鼠标键，丢弃 session 快照，并复位取消状态"
    }

    public func endSession(app query: String) {
        if brokerMode {
            lock.lock()
            sessions.removeAll()
            lock.unlock()
        } else if let info = AppCatalog.resolve(query) {
            lock.lock()
            sessions.removeValue(forKey: sessionKey(info))
            lock.unlock()
        }
        input.releaseAll()
    }

    // MARK: - 内部

    private func checkpoint(_ operation: String) throws {
        do {
            try cancellation.checkpoint(operation)
        } catch {
            input.releaseAll()
            throw error
        }
    }

    /// 会话快照对应的窗口坐标系（截图原点 + scale）。坐标换算只允许用这一个入口，
    /// 调用点不得自己除 scale（否则窗口不在 (0,0) 时整体偏移一个窗口原点）。
    func windowGeometry(for session: AppSession, scale: Double) -> CUAWindowGeometry {
        CUAWindowGeometry(
            windowFrame: session.snapshot.windowFrame ?? CUARect(x: 0, y: 0, width: 0, height: 0),
            scale: scale
        )
    }

    func requireCoordinateScreenshotEvidence(
        _ session: AppSession,
        operation: String,
        expectedWindowID: Int?,
        currentWindowFrame: CUARect? = nil,
        currentWindowScale: Double? = nil
    ) throws -> Double {
        guard session.screenshotAvailable,
              let screenshotScale = session.screenshotScale,
              screenshotScale.isFinite,
              screenshotScale > 0 else {
            throw screenshotUnavailable("\(operation) requires a screenshot in the current snapshot")
        }
        guard let sessionWindowID = session.windowID,
              let snapshotWindowID = session.snapshot.windowNumber,
              sessionWindowID == snapshotWindowID else {
            throw screenshotUnavailable("\(operation) screenshot is not bound to the current window")
        }
        if let expectedWindowID, expectedWindowID != sessionWindowID {
            throw screenshotUnavailable("\(operation) screenshot window does not match the requested window")
        }
        guard session.snapshot.scale.isFinite,
              session.snapshot.scale > 0,
              abs(session.snapshot.scale - screenshotScale) <= 0.01 else {
            throw screenshotUnavailable("\(operation) screenshot scale does not match the snapshot scale")
        }
        guard let width = session.snapshot.screenshotWidth,
              let height = session.snapshot.screenshotHeight,
              width > 0,
              height > 0 else {
            throw screenshotUnavailable("\(operation) screenshot dimensions are unavailable")
        }
        if let frame = session.snapshot.windowFrame, frame.width > 0, frame.height > 0 {
            let expectedWidth = (frame.width * screenshotScale).rounded()
            let expectedHeight = (frame.height * screenshotScale).rounded()
            if abs(Double(width) - expectedWidth) > 2 || abs(Double(height) - expectedHeight) > 2 {
                throw screenshotUnavailable("\(operation) screenshot dimensions do not match the window/scale")
            }
        }
        if let currentWindowFrame,
           let snapshotFrame = session.snapshot.windowFrame,
           !approximatelyEqual(currentWindowFrame, snapshotFrame) {
            throw screenshotUnavailable("\(operation) window moved or resized since the screenshot")
        }
        if let currentWindowScale,
           (!currentWindowScale.isFinite || abs(currentWindowScale - screenshotScale) > 0.01) {
            throw screenshotUnavailable("\(operation) current window scale changed since the screenshot")
        }
        return screenshotScale
    }

    private func approximatelyEqual(_ left: CUARect, _ right: CUARect) -> Bool {
        abs(left.x - right.x) <= 2
            && abs(left.y - right.y) <= 2
            && abs(left.width - right.width) <= 2
            && abs(left.height - right.height) <= 2
    }

    private func screenshotUnavailable(_ detail: String) -> CUAError {
        CUAError(
            "SIDECAR_UNAVAILABLE",
            "SCREENSHOT_UNAVAILABLE: \(detail)",
            hint: "重新调用 get_app_state，并在当前截图证据缺失时改用元素索引/AX 动作"
        )
    }

    /// `key_hold` 没有 app 参数：目标进程就是当前系统焦点元素所属的进程。
    /// 只读解析，不做任何激活/切前台。
    private func focusedTargetPid() throws -> pid_t {
        guard let focused = AXElement.focused() else {
            throw CUAError.inputFocusUnavailable("没有可投递键盘事件的焦点元素；先让目标应用获得焦点")
        }
        var pid: pid_t = 0
        guard AXUIElementGetPid(focused.raw, &pid) == .success, pid > 0 else {
            throw CUAError.inputFocusUnavailable("无法确定焦点元素所属的进程")
        }
        return pid
    }

    // MARK: - 输入投递（只投给目标进程；键盘动作另经前台闸门）

    /// 键盘输入目标：显式元素 → 当前 focused 元素 → 快照里 focused 的元素 →
    /// 窗口内面积最大的可编辑元素。解析失败、元素 secure 或不可聚焦都失败关闭。
    func resolveInputTarget(pid: pid_t, session: AppSession, explicit: AXElement?,
                            forText: Bool, operation: String) throws -> AXElement {
        let live = AXElement.application(pid: pid).element(kAXFocusedUIElementAttribute)
        let target = try CUAInputTargetResolver.resolve(
            pid: pid,
            snapshot: session.snapshot,
            explicit: explicit,
            forText: forText,
            operation: operation
        )
        let snapshotMatch = session.snapshot.nodes.first(where: { $0.element == target })
        return target
    }

    /// 键盘动作的前台闸门。键盘事件按 pid 投递，但目标窗口未必是系统前台：
    /// 先用 `frontmostProbe`（AX `AXFocusedApplication` 权威、`NSWorkspace` 兜底）确认；
    /// 不在前台时只走唯一的激活通道 `activator`，最多等 2s 再确认，仍不成立就
    /// 失败关闭成 `WINDOW_NOT_FRONT`（不猜、不把事件投给别的窗口）。
    func ensureKeyboardTarget(pid: pid_t, appName: String) throws {
        guard pid > 0 else { throw CUAError.windowNotFound(appName) }
        if frontmostProbe.frontmostPID() == pid { return }
        guard autoActivateKeyboardTarget else { throw CUAError.windowNotFront(appName) }
        guard activator.activate(pid: pid) else { throw CUAError.windowNotFront(appName) }
        let deadline = Date().addingTimeInterval(2.0)
        while Date() < deadline {
            if frontmostProbe.frontmostPID() == pid { return }
            usleep(50_000)
        }
        throw CUAError.windowNotFront(appName)
    }

    /// 键盘事件的前提：目标窗口是该进程的 key window（进程内焦点）。
    /// 做不到就失败关闭，绝不为了投递输入去抢前台。
    func requireKeyWindow(pid: pid_t, windowNumber: Int?) throws {
        guard pid > 0 else {
            throw CUAError.inputFocusUnavailable("应用进程不可用")
        }
        try focusBinder.bindKeyWindow(pid: pid, windowNumber: windowNumber)
    }

    /// 绑定元素级焦点：把键盘焦点真正交给目标 AX 元素，并回读确认。
    func bindInputFocus(pid: pid_t, windowNumber: Int?, target: AXElement) throws {
        guard pid > 0 else {
            throw CUAError.inputFocusUnavailable("应用进程不可用")
        }
        try focusBinder.bindElementFocus(pid: pid, windowNumber: windowNumber, element: target)
    }

    /// 投递 + 自校验（AXValue / marker）+ 有界重试（最多两次投递）。
    ///
    /// 只有「回读确认 marker 出现」才算成功。宿主文本系统（自动大写/自动更正）
    /// 可能在投递后几百毫秒内改写刚输入的内容，所以回读要等值稳定；如果只是
    /// 大小写/弯引号这类「智能替换」，用同一个 AX 元素的选中文本做确定性修复
    /// （不抢前台、不动剪贴板）。完全没落地时重绑焦点再投一次；仍失败就抛
    /// `INPUT_NOT_APPLIED` 失败关闭。
    func deliverTextInput(operation: String, pid: pid_t, windowNumber: Int?,
                          target: AXElement, marker: String?,
                          verifyTimeoutMs: Int = 1_500,
                          deliver: () throws -> Void) throws {
        let baseline = target.valueString
        var attempt = 0
        while attempt < 2 {
            attempt += 1
            try bindInputFocus(pid: pid, windowNumber: windowNumber, target: target)
            try checkpoint(operation)
            try deliver()
            try checkpoint(operation)
            guard let marker, !marker.isEmpty else { return }
            let current = waitForSettledValue(target, marker: marker, timeoutMs: verifyTimeoutMs)
            let result = CUAInputSelfCheck.evaluate(baseline: baseline, current: current, marker: marker)
            if result.markerPresent {
                log("\(operation) self-check ok role=\(target.role) attempt=\(attempt) "
                    + "before=\(baseline?.count ?? -1) after=\(current?.count ?? -1)")
                return
            }
            if result.changed {
                // 值变了但没有 marker：先试确定性字面量修复（智能大写/弯引号等），
                // 修复后仍对不上就失败关闭，不盲目重投。
                if repairLiteralText(target: target, expected: marker, current: current) {
                    let repaired = waitForSettledValue(target, marker: marker, timeoutMs: verifyTimeoutMs)
                    if CUAInputSelfCheck.evaluate(baseline: baseline, current: repaired, marker: marker).markerPresent {
                        log("\(operation) self-check ok role=\(target.role) attempt=\(attempt) "
                            + "(literal text restored after host text substitution)")
                        return
                    }
                }
                throw CUAError.inputNotApplied(
                    "\(operation) 投递后元素 AXValue 与输入内容不一致（可能是宿主自动更正/自动大写改写了文本，"
                    + "且该元素不支持 AX 修复）；role=\(target.role)"
                )
            }
            log("\(operation) self-check no marker role=\(target.role) attempt=\(attempt) "
                + "before=\(baseline?.count ?? -1) after=\(current?.count ?? -1); rebind, retry once")
            if attempt >= 2 {
                throw CUAError.inputNotApplied(
                    "\(operation) 两次投递后元素 AXValue 里仍没有本次输入内容（role=\(target.role)）"
                )
            }
        }
        throw CUAError.inputNotApplied("\(operation) 投递后自校验失败")
    }

    /// 等 AXValue 稳定：marker 出现后再观察 `settleSeconds`，把投递后的异步
    /// 自动更正也包含进来；没出现就等满 timeout。
    func waitForSettledValue(_ target: AXElement, marker: String,
                             timeoutMs: Int, settleSeconds: TimeInterval = 0.65) -> String? {
        guard timeoutMs > 0 else { return target.valueString }
        let timeout = Double(timeoutMs) / 1000
        let start = Date()
        var markerSeenAt: Date?
        var last = target.valueString
        while Date().timeIntervalSince(start) < timeout {
            let now = Date()
            if let last, last.contains(marker) {
                if markerSeenAt == nil { markerSeenAt = now }
                if let seen = markerSeenAt, now.timeIntervalSince(seen) >= settleSeconds { return last }
            } else {
                markerSeenAt = nil
            }
            usleep(60_000)
            last = target.valueString
        }
        return last
    }

    /// 智能替换后的确定性修复：把刚输入的那段（光标前 \(expected.utf16.count) 个
    /// 单元）选中，用 `AXSelectedText` 写回原文。只在「该段文本与期望只差大小写/
    /// 弯引号等排版替换」时动手，避免误改用户内容。失败返回 false 由调用方失败关闭。
    func repairLiteralText(target: AXElement, expected: String, current: String?) -> Bool {
        guard let current else { return false }
        let expectedLength = expected.utf16.count
        guard expectedLength > 0 else { return false }
        guard let rangeValue = target.attribute(kAXSelectedTextRangeAttribute),
              CFGetTypeID(rangeValue) == AXValueGetTypeID() else { return false }
        var caret = CFRange(location: 0, length: 0)
        guard AXValueGetValue(rangeValue as! AXValue, .cfRange, &caret),
              caret.length == 0,
              caret.location >= expectedLength else { return false }
        let inserted = CFRange(location: caret.location - expectedLength, length: expectedLength)
        let ns = current as NSString
        let nsRange = NSRange(location: inserted.location, length: inserted.length)
        guard nsRange.location >= 0, nsRange.location + nsRange.length <= ns.length else { return false }
        let typedRegion = ns.substring(with: nsRange)
        guard CUAInputSelfCheck.isSmartSubstitution(of: expected, typedRegion) else { return false }
        guard let axRange = CUAGeometry.axValue(inserted),
              target.set(kAXSelectedTextRangeAttribute, axRange),
              target.set(kAXSelectedTextAttribute, expected as CFString) else { return false }
        return true
    }

    func postClick(pid: pid_t, point: CUAPoint, clickCount: Int, button: CUAButton,
                   flags: CGEventFlags) throws {
        try input.click(
            at: point,
            pid: pid,
            count: clickCount,
            button: button.cgButton,
            flags: flags,
            checkpoint: { try self.checkpoint("click") }
        )
    }

    func postDrag(pid: pid_t, from: CUAPoint, to: CUAPoint, flags: CGEventFlags) throws {
        try input.drag(
            from: from,
            to: to,
            pid: pid,
            flags: flags,
            checkpoint: { try self.checkpoint("drag") }
        )
    }

    func postScroll(pid: pid_t, at point: CUAPoint, direction: String, pages: Double) throws {
        try input.scroll(
            at: point,
            pid: pid,
            direction: direction,
            pages: pages,
            checkpoint: { try self.checkpoint("scroll") }
        )
    }

    func postKey(pid: pid_t, key: String, windowNumber: Int?) throws {
        try requireKeyWindow(pid: pid, windowNumber: windowNumber)
        try input.press(key, pid: pid, checkpoint: { try self.checkpoint("press_key") })
    }

    func postType(pid: pid_t, text: String, windowNumber: Int?) throws {
        try requireKeyWindow(pid: pid, windowNumber: windowNumber)
        try input.type(text, pid: pid, checkpoint: { try self.checkpoint("type_text") })
    }

    private func sessionKey(_ info: AppInfo) -> String {
        info.bundleID ?? info.name
    }

    private func resolveApp(_ query: String) throws -> AppInfo {
        if brokerMode {
            // broker 是长期进程且从不跑主 RunLoop，NSWorkspace 的 runningApplications 缓存
            // 会停在 sidecar 启动那一刻；这里必须用 libproc 的实时进程快照。
            let matches = AppCatalog.liveRunningApplications().filter {
                $0.bundleIdentifier == query
            }
            guard matches.count == 1, let running = matches.first else {
                throw CUAError.appDenied(query)
            }
            let info = AppCatalog.appInfo(for: running)
            try policy.check(info)
            return info
        }
        guard let info = AppCatalog.resolve(query) else { throw CUAError.appNotFound(query) }
        try policy.check(info)
        return info
    }

    private func requireSession(_ query: String, windowId: Int? = nil,
                                stateEpoch: Int? = nil,
                                snapshotId: String? = nil) throws -> (AppInfo, AppSession) {
        let info: AppInfo
        let key: String
        let expectedWindowId: Int?
        let expectedPid: pid_t?
        let expectedStateEpoch: Int?
        let expectedSnapshotId: String?

        if brokerMode {
            guard let boundWindowId = windowId,
                  let boundStateEpoch = stateEpoch,
                  let boundSnapshotId = snapshotId else {
                throw CUAError.stateRequired("appBundleId, windowId, stateEpoch, and snapshotId are required")
            }
            let target = try resolveBrokerTarget(appBundleId: query, windowId: boundWindowId)
            info = appInfo(for: target)
            key = brokerSessionKey(bundleID: query, windowID: boundWindowId)
            expectedWindowId = boundWindowId
            expectedPid = target.appPid
            expectedStateEpoch = boundStateEpoch
            expectedSnapshotId = boundSnapshotId
        } else {
            guard windowId == nil, stateEpoch == nil, snapshotId == nil else {
                throw CUAError.protocolViolation("stateEpoch/snapshotId/windowId are only valid in broker mode")
            }
            info = try resolveApp(query)
            key = sessionKey(info)
            expectedWindowId = nil
            expectedPid = info.pid
            expectedStateEpoch = nil
            expectedSnapshotId = nil
        }

        guard let session = sessions[key] else {
            throw CUAError.stateRequired(info.name)
        }
        if brokerMode {
            guard session.appBundleId == query,
                  session.windowID == expectedWindowId,
                  session.stateEpoch == expectedStateEpoch,
                  session.snapshotId == expectedSnapshotId else {
                throw CUAError.staleSnapshot(expectedSnapshotId ?? "<missing>")
            }
        }
        if let currentPid = info.pid, let sessionPid = session.info.pid, currentPid != sessionPid {
            sessions.removeValue(forKey: key)
            throw CUAError.stateRequired("\(info.name)（进程已变化）")
        }
        if let expectedPid, let currentPid = info.pid, expectedPid != currentPid {
            throw CUAError.windowGone("process changed for \(query)")
        }
        try verifyBrokerTargetIfNeeded(session)
        try approval.approve(app: info, reason: "操作应用 \(info.name)")
        return (info, session)
    }

    private func brokerSessionKey(bundleID: String, windowID: Int) -> String {
        "broker|\(bundleID)|\(windowID)"
    }

    private func bundleIdsByPID() -> [pid_t: String] {
        var result: [pid_t: String] = [:]
        // 不走 NSWorkspace：长期 broker 里的这份缓存看不到新启动的进程。
        for app in AppCatalog.liveRunningApplications() {
            if let bundleID = app.bundleIdentifier {
                result[app.processIdentifier] = bundleID
            }
        }
        // 刚启动的进程可能落在批量枚举的边界上：对目标窗口的 owner 直接补一次实时查询。
        for window in CGWindowCatalog.all() where window.ownerPID > 0 && result[window.ownerPID] == nil {
            if let app = NSRunningApplication(processIdentifier: window.ownerPID),
               let bundleID = app.bundleIdentifier {
                result[window.ownerPID] = bundleID
            }
        }
        return result
    }

    private func resolveBrokerTarget(appBundleId: String, windowId: Int) throws -> CUABrokerTarget {
        // 新启动的 app 会有一小段「窗口已出现、进程/窗口还没注册完」的竞态：
        // 同一份精确校验有界重试，校验语义不变，只是不把注册延迟当策略拒绝。
        let deadline = Date().addingTimeInterval(1.0)
        var lastError: CUAError?
        repeat {
            do {
                let target = try CUABrokerTargetValidator.resolve(
                    appBundleId: appBundleId,
                    windowId: windowId,
                    bundleIdsByPID: bundleIdsByPID(),
                    windows: CGWindowCatalog.all()
                )
                let info = appInfo(for: target)
                try policy.check(info)
                return target
            } catch let error as CUAError {
                lastError = error
                switch error.code {
                case "APP_DENIED", "WINDOW_GONE":
                    usleep(60_000)
                default:
                    throw error
                }
            }
        } while Date() < deadline
        throw lastError ?? CUAError.windowGone("CGWindowID \(windowId) is unavailable")
    }

    private func verifyBrokerTarget(appBundleId: String, windowId: Int,
                                    expectedPid: pid_t?) throws -> CUABrokerTarget {
        let target = try resolveBrokerTarget(appBundleId: appBundleId, windowId: windowId)
        if let expectedPid, target.appPid != expectedPid {
            throw CUAError.windowGone("pid changed for CGWindowID \(windowId)")
        }
        return target
    }

    @discardableResult
    private func verifyBrokerTargetIfNeeded(_ session: AppSession) throws -> CUABrokerTarget? {
        guard brokerMode else { return nil }
        guard let bundleID = session.appBundleId, let windowID = session.windowID else {
            throw CUAError.protocolViolation("broker session is missing exact app/window binding")
        }
        return try verifyBrokerTarget(
            appBundleId: bundleID,
            windowId: windowID,
            expectedPid: session.info.pid
        )
    }

    private func appInfo(for target: CUABrokerTarget) -> AppInfo {
        // 同上：用实时快照取名字/路径，避免长期 broker 里拿到 sidecar 启动时的旧缓存。
        let running = AppCatalog.liveRunningApplications().first {
            $0.processIdentifier == target.appPid
        }
        return AppInfo(
            name: running?.localizedName ?? target.appBundleId,
            bundleID: target.appBundleId,
            path: running?.bundleURL?.path,
            pid: target.appPid,
            isRunning: true,
            windowCount: 1,
            windows: [target.window]
        )
    }

    /// 在目标进程的 AX 窗口里唯一定位 broker 批准的那个 CGWindowID。
    ///
    /// 批准之后重新解析一遍（而不是复用批准前的任何对象）：窗口号来自
    /// `CUAAXWindowIdentity`（AXWindowNumber → _AXUIElementGetWindow），
    /// 都拿不到时才用「frame + title 唯一匹配」。任何不唯一/几何对不上都返回 nil，
    /// 交给调用方失败关闭。
    private func exactAXWindow(pid: pid_t, windowId: Int, frame: CUARect, title: String?) -> AXElement? {
        let app = AXElement.application(pid: pid)
        let windows = app.elements(kAXWindowsAttribute)
        guard !windows.isEmpty else { return nil }
        let candidates = windows.enumerated().map { index, window in
            CUAAXWindowCandidate(
                index: index,
                windowNumber: CUAAXWindowIdentity.windowNumber(of: window),
                title: window.title,
                frame: window.frame()
            )
        }
        guard let index = CUAAXWindowMatcher.uniqueMatch(
            windowId: windowId,
            frame: frame,
            title: title,
            candidates: candidates
        ) else {
            return nil
        }
        return windows[index]
    }

    private func resolveNode(session: AppSession, index: String) throws -> AXNodeSnapshot {
        let trimmed = index.trimmingCharacters(in: .whitespaces)
        guard let value = Int(trimmed) else { throw CUAError.invalidArgument("element_index 必须是数字字符串") }
        guard let node = session.snapshot.node(value) else {
            if value < session.snapshot.nodes.count {
                throw CUAError.staleElement(index)
            }
            throw CUAError.elementNotFound(index)
        }
        return node
    }

    /// 轻量校验：元素还在、角色/位置没变（明显变化就当过期）。
    private func validate(node: AXNodeSnapshot, element: AXElement) throws {
        guard element.role == node.role else { throw CUAError.staleElement("\(node.index)") }
        if let old = node.frame, let now = element.frame() {
            if abs(old.x - now.x) > 4 || abs(old.y - now.y) > 4 || abs(old.width - now.width) > 4 || abs(old.height - now.height) > 4 {
                throw CUAError.staleElement("\(node.index)")
            }
        }
    }

    private func keyWindow(pid: pid_t, appName: String) -> AXElement? {
        let app = AXElement.application(pid: pid)
        if let focused = app.element(kAXFocusedWindowAttribute) { return focused }
        if let main = app.element(kAXMainWindowAttribute) { return main }
        return app.elements(kAXWindowsAttribute).first
    }

    private func windowNumber(pid: pid_t, frame: CUARect, title: String?) -> Int? {
        let windows = CGWindowCatalog.all().filter { $0.ownerPID == pid && $0.layer == 0 }
        if let exact = windows.first(where: {
            abs($0.frame.x - frame.x) < 3 && abs($0.frame.y - frame.y) < 3 &&
            abs($0.frame.width - frame.width) < 3 && abs($0.frame.height - frame.height) < 3
        }) { return exact.id }
        if let title, !title.isEmpty, let byTitle = windows.first(where: { ($0.title ?? "") == title }) { return byTitle.id }
        return windows.max { $0.frame.area < $1.frame.area }?.id
    }
}

extension CUAService: CUAPreviewSampling {
    public func previewSample(windowId: Int) -> CUAPreviewSample {
        guard brokerMode else { return .failed }
        guard let window = CGWindowCatalog.all().first(where: { $0.id == windowId }),
              window.ownerPID > 0 else {
            return .failed
        }
        guard let ax = exactAXWindow(
            pid: window.ownerPID,
            windowId: windowId,
            frame: window.frame,
            title: window.title
        ) else {
            return .incomplete
        }
        let scan = CUASecureFieldScanner.scan(window: ax)
        guard scan.complete else { return .incomplete }
        do {
            let shot = try CUACapture.captureWindow(
                pid: window.ownerPID,
                windowNumber: windowId,
                frameHint: window.frame,
                checkpoint: nil
            )
            guard let image = CUAScreenshotRedaction.image(from: shot.pngData) else { return .failed }
            return .ready(
                image: image,
                windowFrame: window.frame,
                scale: shot.scale,
                secureFrames: scan.frames
            )
        } catch {
            return .failed
        }
    }
}

/// Geometry and secure-field data for `CUAContinuousPreview`. The stream owns
/// the pixels, so these two reads are the only per-frame AX/CG work: geometry
/// follows window movement, and the AX walk is cached by the caller for a
/// second.
extension CUAService: CUAPreviewStreamSource {
    public func previewWindowGeometry(windowId: Int) -> (frame: CUARect, scale: Double)? {
        guard brokerMode else { return nil }
        guard let window = CGWindowCatalog.all().first(where: { $0.id == windowId }),
              window.ownerPID > 0 else {
            return nil
        }
        return (window.frame, CUAScreen.scale(for: window.frame))
    }

    public func previewSecureScan(windowId: Int) -> CUASecureScan? {
        guard brokerMode else { return nil }
        guard let window = CGWindowCatalog.all().first(where: { $0.id == windowId }),
              window.ownerPID > 0 else {
            return nil
        }
        guard let ax = exactAXWindow(
            pid: window.ownerPID,
            windowId: windowId,
            frame: window.frame,
            title: window.title
        ) else {
            // No exact window means the walk could not be bound; fail closed.
            return CUASecureScan(complete: false, frames: [])
        }
        return CUASecureFieldScanner.scan(window: ax)
    }
}
