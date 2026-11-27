import Foundation
import CoreGraphics
import ApplicationServices

/// 屏幕坐标（point，左上角原点，与 AX 一致）。
public struct CUAPoint: Codable, Equatable, Sendable {
    public var x: Double
    public var y: Double
    public init(x: Double, y: Double) { self.x = x; self.y = y }
}

public struct CUASize: Codable, Equatable, Sendable {
    public var width: Double
    public var height: Double
    public init(width: Double, height: Double) { self.width = width; self.height = height }
}

public struct CUARect: Codable, Equatable, Sendable {
    public var x: Double
    public var y: Double
    public var width: Double
    public var height: Double

    public init(x: Double, y: Double, width: Double, height: Double) {
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }

    public init(_ r: CGRect) {
        self.init(x: Double(r.origin.x), y: Double(r.origin.y), width: Double(r.size.width), height: Double(r.size.height))
    }

    public var cgRect: CGRect { CGRect(x: x, y: y, width: width, height: height) }

    public var center: CUAPoint { CUAPoint(x: x + width / 2, y: y + height / 2) }

    public var area: Double { max(0, width) * max(0, height) }

    public var isEmpty: Bool { width <= 0 || height <= 0 }

    public func insetBy(dx: Double, dy: Double) -> CUARect {
        CUARect(x: x + dx, y: y + dy, width: width - 2 * dx, height: height - 2 * dy)
    }

    /// 判断点是否在本矩形内。
    public func contains(_ p: CUAPoint) -> Bool {
        p.x >= x && p.x <= x + width && p.y >= y && p.y <= y + height
    }

    /// 把 point 坐标转成截图像素坐标（Retina 2x 等）。
    public func toPixels(scale: Double) -> CUARect {
        CUARect(x: (x * scale).rounded(), y: (y * scale).rounded(),
                width: (width * scale).rounded(), height: (height * scale).rounded())
    }

    /// 把截图像素坐标转回 point 坐标。
    public func toPoints(scale: Double) -> CUARect {
        guard scale > 0 else { return self }
        return CUARect(x: x / scale, y: y / scale, width: width / scale, height: height / scale)
    }
}

public enum CUAGeometry {
    /// 从 AXValue 里读 CGPoint；失败返回 nil。
    public static func point(from value: CFTypeRef?) -> CGPoint? {
        guard let value, CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
        var p = CGPoint.zero
        guard AXValueGetValue(value as! AXValue, .cgPoint, &p) else { return nil }
        return p
    }

    /// 从 AXValue 里读 CGSize；失败返回 nil。
    public static func size(from value: CFTypeRef?) -> CGSize? {
        guard let value, CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
        var s = CGSize.zero
        guard AXValueGetValue(value as! AXValue, .cgSize, &s) else { return nil }
        return s
    }

    /// 从 AXValue 里读 CFRange（文本选择用）。
    public static func range(from value: CFTypeRef?) -> CFRange? {
        guard let value, CFGetTypeID(value) == AXValueGetTypeID() else { return nil }
        var r = CFRange()
        guard AXValueGetValue(value as! AXValue, .cfRange, &r) else { return nil }
        return r
    }

    public static func axValue(_ point: CGPoint) -> AXValue? {
        var p = point
        return AXValueCreate(.cgPoint, &p)
    }

    public static func axValue(_ size: CGSize) -> AXValue? {
        var s = size
        return AXValueCreate(.cgSize, &s)
    }

    public static func axValue(_ range: CFRange) -> AXValue? {
        var r = range
        return AXValueCreate(.cfRange, &r)
    }
}
