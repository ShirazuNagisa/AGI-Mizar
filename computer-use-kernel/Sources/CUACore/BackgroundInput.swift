import Foundation
import AppKit
import ApplicationServices
import CoreGraphics

// MARK: - 事件投递

/// 事件投递抽象。
///
/// 正常输入路径（click / drag / scroll / press_key / type_text / paste 的合成键）
/// 只允许走「投递给目标进程」（`CGEventPostToPid` 语义）：事件直接进入目标进程的
/// 事件队列，不经过 HID tap，因此不会把目标应用带到前台、不切换 Space、也不改变
/// 用户的系统焦点。
public protocol CUAEventPosting {
    func post(_ event: CGEvent, toPid pid: pid_t) throws
}

/// 生产实现：`CGEventPostToPid`。这是内核里唯一的事件投递通道。
public struct CUAPostToProcessEvents: CUAEventPosting {
    public init() {}

    public func post(_ event: CGEvent, toPid pid: pid_t) throws {
        guard pid > 0 else {
            throw CUAError.invalidArgument("事件投递需要目标进程 pid")
        }
        event.postToPid(pid)
    }
}

// MARK: - 系统前台判定

/// 「当前哪个进程真正在前台」的唯一判定入口。
///
/// 权威来源是窗口服务器的 `AXFocusedApplication`（实时，不需要 run loop）；
/// `NSWorkspace.frontmostApplication` 在没有 run loop 的 CLI/MCP 进程里可能一直是
/// 启动时的旧值，只当兜底。键盘事件进哪个应用由窗口服务器决定，所以 AX 判定才是权威。
public protocol CUAFrontmostProbing {
    func frontmostPID() -> pid_t?
}

public struct CUAAXFrontmostProbe: CUAFrontmostProbing {
    public init() {}

    public func frontmostPID() -> pid_t? {
        if let focusedApp = AXElement.systemWide().element(kAXFocusedApplicationAttribute) {
            var pid: pid_t = 0
            if AXUIElementGetPid(focusedApp.raw, &pid) == .success, pid > 0 { return pid }
        }
        return NSWorkspace.shared.frontmostApplication?.processIdentifier
    }
}

// MARK: - 显式激活（唯一的前台切换通道）

/// 把应用切到前台的唯一通道。
/// 只有两处允许使用：用户显式调用 `cua_activate_window`，以及键盘动作前的
/// 前台闸门 `CUAService.ensureKeyboardTarget`（目标不在前台时按引用实现激活）。
/// 坐标点击/拖拽/滚轮一律不碰它：鼠标事件仍然只按 pid 投递，不抢前台。
public protocol CUAApplicationActivating {
    @discardableResult
    func activate(pid: pid_t) -> Bool
}

public struct CUAWindowActivator: CUAApplicationActivating {
    public init() {}

    @discardableResult
    public func activate(pid: pid_t) -> Bool {
        guard pid > 0, let running = NSRunningApplication(processIdentifier: pid) else { return false }
        return running.activate(options: [.activateAllWindows])
    }
}
