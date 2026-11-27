import Foundation
import ApplicationServices
import CoreGraphics

// MARK: - 可编辑角色

/// 哪些 AX 角色算「可以接收键盘文本输入」。
/// 只用于「没有明确 focused 元素时挑一个合理的输入目标」；真正的安全判定仍在
/// `CUASecureField`（secure 字段永远不会成为文本输入目标）。
public enum CUAInputRole {
    public static let editableRoles: Set<String> = [
        "AXTextField",
        "AXTextArea",
        "AXSearchField",
        "AXComboBox",
    ]

    public static func isEditable(_ role: String) -> Bool {
        editableRoles.contains(role)
    }

    public static func isEditable(_ element: AXElement) -> Bool {
        guard isEditable(element.role) else { return false }
        return element.isEnabled != false
    }
}

// MARK: - 目标解析

/// 键盘输入目标解析：优先用「应用当前真正 focused 的元素」，其次用快照里记录的
/// focused 元素，最后在窗口内挑第一个可编辑元素。纯 AX 读取，不激活应用。
public enum CUAInputTargetResolver {
    /// 文本输入（type_text / paste）：必须尽量落在可编辑元素上。
    /// `explicit` 来自 paste 的 element_index。
    public static func resolve(pid: pid_t, snapshot: AXSnapshot?, explicit: AXElement?,
                               forText: Bool, operation: String) throws -> AXElement {
        if let explicit {
            try CUASecureField.requireMutable(element: explicit, operation: operation)
            return explicit
        }
        guard pid > 0 else {
            throw CUAError.inputFocusUnavailable("目标进程不可用")
        }
        let app = AXElement.application(pid: pid)
        let liveFocused = app.element(kAXFocusedUIElementAttribute)

        // focused 的 secure 元素必须直接拒绝：不能因为「它不可编辑」就退回窗口里
        // 另一个可编辑元素，那会把密码输进别处。
        if let liveFocused {
            try CUASecureField.requireMutable(element: liveFocused, operation: operation)
        }
        if let focusedNode = snapshot?.nodes.first(where: { $0.focused == true }), focusedNode.isSecure {
            throw CUAError.appDenied("[secure] \(operation)")
        }

        if forText {
            if let liveFocused, CUAInputRole.isEditable(liveFocused) {
                return liveFocused
            }
            if let node = snapshot?.nodes.first(where: { $0.focused == true && CUAInputRole.isEditable($0.role) }) {
                return node.element
            }
            if let node = bestEditableNode(in: snapshot) {
                return node.element
            }
            if let liveFocused {
                // 非标准控件（自绘输入区）不一定是可编辑角色：仍交给自校验兜底，
                // 找不到可读 AXValue 时会失败关闭成 INPUT_NOT_APPLIED。
                return liveFocused
            }
        } else {
            if let liveFocused { return liveFocused }
            if let node = snapshot?.nodes.first(where: { $0.focused == true }) { return node.element }
            if let node = bestEditableNode(in: snapshot) { return node.element }
        }

        throw CUAError.inputFocusUnavailable(
            "在目标进程里找不到可聚焦的输入元素（focused element 与可编辑元素都为空）"
        )
    }

    /// 窗口内面积最大的可编辑节点：文档编辑器（TextArea）会压过工具栏里的搜索框。
    public static func bestEditableNode(in snapshot: AXSnapshot?) -> AXNodeSnapshot? {
        guard let snapshot else { return nil }
        let candidates = snapshot.nodes.filter {
            !$0.isSecure && CUAInputRole.isEditable($0.role) && ($0.frame?.isEmpty == false || $0.frame == nil)
        }
        guard !candidates.isEmpty else { return nil }
        return candidates.max { lhs, rhs in
            area(lhs.frame) < area(rhs.frame)
        }
    }

    private static func area(_ rect: CUARect?) -> Double {
        guard let rect else { return 0 }
        return max(0, rect.width) * max(0, rect.height)
    }
}

// MARK: - 焦点绑定

/// 进程内焦点绑定：键盘事件投递前，让目标窗口成为该进程的 key window，
/// 并把焦点真正交给目标 AX 元素。
///
/// 只改 AX 的进程内焦点（`kAXMainAttribute` / `kAXFocusedAttribute`），
/// 不调用 `NSRunningApplication.activate`、不调 `NSApp.activate`、不动 Space。
/// 做不到时抛 `INPUT_FOCUS_UNAVAILABLE` 失败关闭，绝不退化成抢前台。
public protocol CUAFocusBinding {
    func bindKeyWindow(pid: pid_t, windowNumber: Int?) throws

    /// 绑定元素级焦点并回读确认。默认实现用于测试替身：先绑 key window，
    /// 再要求元素 readback 变成 focused。
    func bindElementFocus(pid: pid_t, windowNumber: Int?, element: AXElement) throws
}

public extension CUAFocusBinding {
    func bindElementFocus(pid: pid_t, windowNumber: Int?, element: AXElement) throws {
        try bindKeyWindow(pid: pid, windowNumber: windowNumber)
        try CUAAXFocusBinder.requireElementFocused(element, pid: pid)
    }
}

public struct CUAAXFocusBinder: CUAFocusBinding {
    public init() {}

    public func bindKeyWindow(pid: pid_t, windowNumber: Int?) throws {
        guard pid > 0 else {
            throw CUAError.inputFocusUnavailable("目标进程不可用")
        }
        guard let window = Self.resolveWindow(pid: pid, windowNumber: windowNumber) else {
            throw CUAError.inputFocusUnavailable("目标窗口已不存在")
        }
        if Self.isKeyWindow(pid: pid, window: window) { return }
        _ = window.set(kAXMainAttribute, kCFBooleanTrue)
        _ = window.set(kAXFocusedAttribute, kCFBooleanTrue)
        guard Self.isKeyWindow(pid: pid, window: window) || window.isFocused == true else {
            throw CUAError.inputFocusUnavailable("目标窗口无法成为该进程的 key window")
        }
    }

    /// 元素级焦点：设置后必须回读确认（`AXFocused` 为 true，或应用的
    /// `AXFocusedUIElement` 就是这个元素）。跨进程焦点是异步的，所以这里做有界轮询。
    public func bindElementFocus(pid: pid_t, windowNumber: Int?, element: AXElement) throws {
        try bindKeyWindow(pid: pid, windowNumber: windowNumber)
        try Self.requireElementFocused(element, pid: pid)
        // 元素聚焦可能把 key window 抢回自己的窗口；确认它仍是这个进程的 key window。
        guard Self.resolveWindow(pid: pid, windowNumber: windowNumber).map({ Self.isKeyWindow(pid: pid, window: $0) }) ?? false else {
            throw CUAError.inputFocusUnavailable("元素聚焦后目标窗口不再是 key window")
        }
    }

    /// 设置元素聚焦并回读确认；失败再试一次，仍不成立就抛 `INPUT_FOCUS_UNAVAILABLE`。
    public static func requireElementFocused(_ element: AXElement, pid: pid_t,
                                             timeoutMs: Int = 1_200) throws {
        guard pid > 0 else {
            throw CUAError.inputFocusUnavailable("目标进程不可用")
        }
        let deadline = Date().addingTimeInterval(Double(timeoutMs) / 1000)
        var setSucceeded = false
        var attempts = 0
        while Date() < deadline {
            attempts += 1
            if attempts == 1 || !setSucceeded {
                setSucceeded = element.set(kAXFocusedAttribute, kCFBooleanTrue)
            }
            if focusReadbackMatches(element: element, pid: pid) { return }
            usleep(50_000)
        }
        // 最后一轮：设置一次再读一次，给「属性可写但读回滞后」的应用最后一次机会。
        if !focusReadbackMatches(element: element, pid: pid) {
            _ = element.set(kAXFocusedAttribute, kCFBooleanTrue)
            usleep(80_000)
        }
        guard focusReadbackMatches(element: element, pid: pid) else {
            throw CUAError.inputFocusUnavailable(
                "元素（\(element.role)）无法成为 focused element"
                + "（AXFocused set=\(setSucceeded ? "ok" : "failed")，回读不一致）"
            )
        }
    }

    /// 回读：元素自己的 `AXFocused`，或应用级 `AXFocusedUIElement` 指向它。
    public static func focusReadbackMatches(element: AXElement, pid: pid_t) -> Bool {
        if element.isFocused == true { return true }
        let app = AXElement.application(pid: pid)
        guard let focused = app.element(kAXFocusedUIElementAttribute) else { return false }
        return focused == element
    }

    /// 按 CGWindowID 精确找窗口；没有 id 时退到进程的 focused/main 窗口。
    public static func resolveWindow(pid: pid_t, windowNumber: Int?) -> AXElement? {
        let app = AXElement.application(pid: pid)
        let windows = app.elements(kAXWindowsAttribute)
        guard !windows.isEmpty else { return nil }
        if let windowNumber,
           let exact = windows.first(where: {
               CUAAXWindowIdentity.windowNumber(of: $0) == windowNumber
           }) {
            return exact
        }
        return app.element(kAXFocusedWindowAttribute)
            ?? app.element(kAXMainWindowAttribute)
            ?? windows.first
    }

    /// 目标窗口是否已经是该进程的 key window（进程内判断，不涉及系统前台应用）。
    public static func isKeyWindow(pid: pid_t, window: AXElement) -> Bool {
        let app = AXElement.application(pid: pid)
        guard let focused = app.element(kAXFocusedWindowAttribute) else { return false }
        return focused == window
    }
}

// MARK: - 投递自校验

/// 一次文本投递后的判定。纯字符串逻辑，方便单测。
public struct CUAInputSelfCheckResult: Equatable {
    public let markerPresent: Bool
    public let changed: Bool
    public let current: String?

    public init(markerPresent: Bool, changed: Bool, current: String?) {
        self.markerPresent = markerPresent
        self.changed = changed
        self.current = current
    }
}

public enum CUAInputSelfCheckDecision: Equatable {
    /// 自校验通过（或这次投递没有可校验的文本 marker）。
    case applied
    /// 值完全没变（投递没落地）：可以重绑焦点再投递一次。
    case retry
    /// 值变了但没有 marker（部分落地）：重投会重复内容，直接失败关闭。
    case notApplied
}

public enum CUAInputSelfCheck {
    public static func evaluate(baseline: String?, current: String?, marker: String?) -> CUAInputSelfCheckResult {
        guard let marker, !marker.isEmpty else {
            return CUAInputSelfCheckResult(markerPresent: true, changed: current != baseline, current: current)
        }
        guard let current else {
            return CUAInputSelfCheckResult(markerPresent: false, changed: false, current: nil)
        }
        return CUAInputSelfCheckResult(
            markerPresent: current.contains(marker),
            changed: current != baseline,
            current: current
        )
    }

    public static func decide(baseline: String?, current: String?, marker: String?) -> CUAInputSelfCheckDecision {
        let result = evaluate(baseline: baseline, current: current, marker: marker)
        guard let marker, !marker.isEmpty else { return .applied }
        if result.markerPresent { return .applied }
        return result.changed ? .notApplied : .retry
    }

    /// 宿主文本系统可能把刚输入的内容做「智能替换」：首字母自动大写、弯引号、
    /// 破折号等。比较时先规范化排版差异，再忽略大小写。
    public static func isSmartSubstitution(of expected: String, _ actual: String) -> Bool {
        normalizeForComparison(expected) == normalizeForComparison(actual)
    }

    public static func normalizeForComparison(_ text: String) -> String {
        var out = String()
        out.reserveCapacity(text.count)
        for character in text {
            switch character {
            case "“", "”", "„", "‟", "「", "」":
                out.append("\"")
            case "‘", "’", "‚", "‛":
                out.append("'")
            case "–", "—", "‒", "―":
                out.append("-")
            case "…":
                out.append("...")
            case "\u{00A0}":
                out.append(" ")
            default:
                out.append(character)
            }
        }
        let lowered = out.lowercased()
        // 智能破折号会把 "--" 变成一个长破折号：统一折叠连续连字符再比较。
        return lowered.replacingOccurrences(
            of: "-+", with: "-", options: .regularExpression
        )
    }
}
