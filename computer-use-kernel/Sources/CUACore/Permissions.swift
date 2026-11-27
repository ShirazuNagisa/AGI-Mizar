import Foundation
import ApplicationServices
import CoreGraphics

/// 系统权限状态。内核不做任何弹窗，只报告 + 可选地触发一次系统请求。
public struct CUAPermissions: Codable, Sendable {
    public let accessibility: Bool
    public let screenRecording: Bool

    public var allGranted: Bool { accessibility && screenRecording }

    public var summary: String {
        var problems: [String] = []
        if !accessibility { problems.append("辅助功能（Accessibility）") }
        if !screenRecording { problems.append("屏幕录制（Screen Recording）") }
        if problems.isEmpty { return "ok" }
        return "缺少：" + problems.joined(separator: "、")
    }

    public static func current() -> CUAPermissions {
        CUAPermissions(accessibility: AXIsProcessTrusted(),
                       screenRecording: CGPreflightScreenCaptureAccess())
    }

    /// 触发系统授权弹窗（只在用户明确要求时调用；重复调用不会重复弹）。
    public static func request(accessibility: Bool = true, screenRecording: Bool = true) {
        if accessibility {
            let options = [kAXTrustedCheckOptionPrompt.takeUnretainedValue() as String: true] as CFDictionary
            _ = AXIsProcessTrustedWithOptions(options)
        }
        if screenRecording {
            _ = CGRequestScreenCaptureAccess()
        }
    }

    /// 操作前的硬检查：缺权限直接抛可读错误，而不是让 AX 调用静默失败。
    public static func requireAccessibility() throws {
        guard AXIsProcessTrusted() else {
            throw CUAError.permissionMissing("辅助功能（Accessibility）")
        }
    }

    public static func requireScreenRecording() throws {
        guard CGPreflightScreenCaptureAccess() else {
            throw CUAError.permissionMissing("屏幕录制（Screen Recording）")
        }
    }
}
