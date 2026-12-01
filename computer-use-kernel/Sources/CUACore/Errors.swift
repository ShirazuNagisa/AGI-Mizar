import Foundation

/// 内核统一错误：每个错误都有稳定的 `code`（给模型/上层判断），`message`（人读），`hint`（下一步怎么办）。
/// code 命名对齐 ChatGPT 那套工具的错误语义（state 未就绪、索引过期、权限缺失等），便于替换时提示词不改。
public struct CUAError: Error, CustomStringConvertible {
    public let code: String
    public let message: String
    public let hint: String?

    public init(_ code: String, _ message: String, hint: String? = nil) {
        self.code = code
        self.message = message
        self.hint = hint
    }

    public var description: String {
        var s = "\(code): \(message)"
        if let hint { s += " (\(hint))" }
        return s
    }

    // 与 ChatGPT computer-use 的失败分类对齐
    public static func permissionMissing(_ what: String) -> CUAError {
        CUAError("PERMISSION_DENIED", "缺少系统权限：\(what)", hint: "在「系统设置 → 隐私与安全性」里给调用方勾选该权限后重试")
    }
    public static func appNotFound(_ app: String) -> CUAError {
        CUAError("APP_NOT_FOUND", "找不到应用：\(app)", hint: "先用 list_apps 看可用应用名 / bundle id / 路径")
    }
    public static func windowNotFound(_ app: String) -> CUAError {
        CUAError("WINDOW_NOT_FOUND", "应用 \(app) 当前没有可操作的窗口", hint: "先用 list_apps / get_app_state 确认窗口存在，或激活窗口")
    }
    /// 键盘类动作（press_key / type_text / paste）要求目标应用在前台：窗口还在，但焦点不归它。
    /// 与 Rust broker 的 `WINDOW_NOT_FRONT`（`crates/agi-computer-use/src/error.rs`）同名同义。
    public static func windowNotFront(_ app: String) -> CUAError {
        CUAError("WINDOW_NOT_FRONT", "\(app) 不在前台，键盘事件会打进别的应用", hint: "先用 cua_activate_window 激活目标窗口，或保持自动激活开启，确认后重试")
    }
    public static func windowGone(_ window: String) -> CUAError {
        CUAError("WINDOW_GONE", "受控窗口已消失或不再可安全操作：\(window)", hint: "重新调用 get_app_state 获取新的 windowId / stateEpoch")
    }
    public static func stateRequired(_ app: String) -> CUAError {
        CUAError("STATE_REQUIRED", "本轮还没有读取 \(app) 的状态", hint: "先调用 get_app_state(app)，再用它返回的元素索引操作")
    }
    public static func staleElement(_ index: String) -> CUAError {
        CUAError("STALE_ELEMENT", "元素索引 \(index) 已失效（界面变化或来自更早的轮次）", hint: "重新调用 get_app_state(app) 拿新的索引")
    }
    public static func elementNotFound(_ index: String) -> CUAError {
        CUAError("ELEMENT_NOT_FOUND", "当前快照里没有元素 \(index)", hint: "索引必须来自最近一次 get_app_state 的返回文本")
    }
    public static func actionUnsupported(_ action: String, role: String) -> CUAError {
        CUAError("ACTION_UNSUPPORTED", "元素（\(role)）不支持动作 \(action)", hint: "改用坐标点击，或换一个可交互元素")
    }
    public static func invalidArgument(_ message: String) -> CUAError {
        CUAError("INVALID_ARGUMENT", message)
    }
    public static func protocolViolation(_ message: String) -> CUAError {
        CUAError("PROTOCOL_MISMATCH", message, hint: "只发送当前 schema 声明的字段与类型")
    }
    public static func staleSnapshot(_ snapshot: String) -> CUAError {
        CUAError("STALE_ELEMENT", "snapshotId \(snapshot) 已失效", hint: "重新调用 get_app_state，并使用新的 stateEpoch / snapshotId")
    }
    public static func cancelled(_ operation: String) -> CUAError {
        CUAError("CANCELLED", "\(operation) 已被本地取消", hint: "broker 等待当前调用退出后调用 cua_stop 清理并复位取消状态")
    }
    public static func captureFailed(_ message: String) -> CUAError {
        CUAError("CAPTURE_FAILED", "截图失败：\(message)", hint: "确认「屏幕录制」权限，窗口未最小化")
    }
    public static func approvalRequired(_ app: String) -> CUAError {
        CUAError("APPROVAL_REQUIRED", "使用 \(app) 需要先获得用户批准", hint: "由宿主（AGI Mizar / DSH）先走审批，再重试")
    }
    public static func appDenied(_ app: String) -> CUAError {
        CUAError("APP_DENIED", "策略禁止操作 \(app)")
    }
    public static func timeout(_ what: String) -> CUAError {
        CUAError("TIMEOUT", "\(what) 超时")
    }
    public static func internalError(_ message: String) -> CUAError {
        CUAError("INTERNAL", message)
    }
    /// 键盘事件需要「目标进程内 key window」这个前提，拿不到就失败关闭：
    /// 内核不会为了投递输入去激活应用/抢前台。
    public static func inputFocusUnavailable(_ detail: String) -> CUAError {
        CUAError("INPUT_FOCUS_UNAVAILABLE",
                 "无法在目标进程内建立键盘焦点：\(detail)",
                 hint: "改用元素索引的 AX 动作（click / set_value），或显式调用 cua_activate_window 后再输入；内核不会自行抢前台")
    }
    /// 事件已经投递，但回读目标元素的 AXValue 确认输入没有生效（或有界重试后仍不生效）。
    /// 必须失败关闭：绝不能把「事件已发送」当成功。
    public static func inputNotApplied(_ detail: String) -> CUAError {
        CUAError("INPUT_NOT_APPLIED",
                 "输入没有生效：\(detail)",
                 hint: "重新调用 get_app_state 确认 focused 元素后再试；需要确定性写入时改用 set_value / paste")
    }
}
