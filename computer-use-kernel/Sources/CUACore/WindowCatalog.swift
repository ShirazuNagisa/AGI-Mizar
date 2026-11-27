import Foundation
import AppKit
import CoreGraphics
import ApplicationServices

/// 一个可用窗口的轻量描述（point 坐标，左上角原点）。
public struct WindowInfo: Codable, Equatable, Sendable {
    public let id: Int
    public let ownerPID: pid_t
    public let ownerName: String
    public let title: String?
    public let frame: CUARect
    public let layer: Int
    public let isOnScreen: Bool
}

/// 一个可操作应用的描述。
public struct AppInfo: Codable, Sendable {
    public let name: String
    public let bundleID: String?
    public let path: String?
    public let pid: pid_t?
    public let isRunning: Bool
    public let windowCount: Int
    public let windows: [WindowInfo]

    enum CodingKeys: String, CodingKey {
        case name, bundleID, path, pid, isRunning, windowCount, windows
    }
}

public enum CGWindowCatalog {
    /// 当前屏幕上的全部普通窗口（layer 0）。
    public static func onScreen() -> [WindowInfo] {
        list(options: [.optionOnScreenOnly, .excludeDesktopElements])
    }

    /// 全部窗口（含其他桌面空间/被遮挡的），用于找 window id 做窗口级截图。
    public static func all() -> [WindowInfo] {
        list(options: [.optionAll, .excludeDesktopElements])
    }

    private static func list(options: CGWindowListOption) -> [WindowInfo] {
        guard let list = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] else {
            return []
        }
        var result: [WindowInfo] = []
        for raw in list {
            let layer = (raw[kCGWindowLayer as String] as? Int) ?? 0
            guard layer == 0 else { continue }
            let alpha = (raw[kCGWindowAlpha as String] as? Double) ?? 1
            guard alpha > 0.01 else { continue }
            let bounds = (raw[kCGWindowBounds as String] as? [String: Any]) ?? [:]
            let x = (bounds["X"] as? Double) ?? 0
            let y = (bounds["Y"] as? Double) ?? 0
            let w = (bounds["Width"] as? Double) ?? 0
            let h = (bounds["Height"] as? Double) ?? 0
            guard w > 1, h > 1 else { continue }
            result.append(WindowInfo(
                id: (raw[kCGWindowNumber as String] as? Int) ?? 0,
                ownerPID: (raw[kCGWindowOwnerPID as String] as? pid_t) ?? 0,
                ownerName: (raw[kCGWindowOwnerName as String] as? String) ?? "",
                title: raw[kCGWindowName as String] as? String,
                frame: CUARect(x: x, y: y, width: w, height: h),
                layer: layer,
                isOnScreen: (raw[kCGWindowIsOnscreen as String] as? Bool) ?? true
            ))
        }
        return result
    }

    /// 同一 pid 下最大的普通窗口（近似「key window」）。
    public static func biggestWindow(pid: pid_t) -> WindowInfo? {
        all().filter { $0.ownerPID == pid }.max { $0.frame.area < $1.frame.area }
    }
}

public enum CUAScreen {
    /// Cocoa 的屏幕框是左下原点，CG/AX 用左上原点。这里统一换算成「左上原点」的全局坐标。
    public static func topLeftFrame(_ screen: NSScreen) -> CGRect {
        let main = NSScreen.screens.first?.frame ?? screen.frame
        let f = screen.frame
        return CGRect(x: f.minX, y: main.maxY - f.maxY, width: f.width, height: f.height)
    }

    /// 给定矩形（point，左上原点）落在哪块屏上，返回该屏的像素/点比例（Retina 通常是 2）。
    public static func scale(for rect: CUARect) -> Double {
        let center = rect.center
        for screen in NSScreen.screens {
            let f = topLeftFrame(screen)
            if center.x >= f.minX, center.x <= f.maxX, center.y >= f.minY, center.y <= f.maxY {
                return Double(screen.backingScaleFactor)
            }
        }
        return Double(NSScreen.main?.backingScaleFactor ?? 2)
    }

    public static func screen(containing point: CUAPoint) -> NSScreen? {
        NSScreen.screens.first { topLeftFrame($0).contains(CGPoint(x: point.x, y: point.y)) }
    }

    public static var primaryScale: Double {
        Double(NSScreen.main?.backingScaleFactor ?? 2)
    }
}
