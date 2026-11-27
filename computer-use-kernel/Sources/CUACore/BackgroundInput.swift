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

// MARK: - 显式激活（只给 activate_window 用）

/// 把应用切到前台的唯一通道。
/// 内核只在用户显式调用 `cua_activate_window` 时用它；任何输入路径都不许碰。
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
