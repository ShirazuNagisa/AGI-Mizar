import Foundation
import AppKit
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers
import ScreenCaptureKit

/// 截图结果：PNG 数据 + 尺寸（像素）+ 该窗口所在屏的缩放（像素/点）。
public struct CaptureResult {
    public let pngData: Data
    public let pixelWidth: Int
    public let pixelHeight: Int
    public let scale: Double
    public let backend: String

    public var base64: String { pngData.base64EncodedString() }
}

/// 截图只用 ScreenCaptureKit。没有可靠 secure redaction 全链证明时，不用
/// `screencapture` 子进程或任何开发路径盲回退。
public enum CUACapture {

    public static func captureWindow(pid: pid_t, windowNumber: Int?, frameHint: CUARect? = nil,
                                     checkpoint: CUACheckpoint? = nil) throws -> CaptureResult {
        try checkpoint?()
        try CUAPermissions.requireScreenRecording()
        let scale = CUAScreen.scale(for: frameHint ?? CUARect(x: 0, y: 0, width: 1, height: 1))
        if let windowNumber {
            do {
                let result = try Self.captureWithSCK(
                    windowID: CGWindowID(windowNumber),
                    scale: scale,
                    checkpoint: checkpoint
                )
                try checkpoint?()
                return result
            } catch let error as CUAError where error.code == "CANCELLED" {
                throw error
            } catch {
                // Preserve the existing dev fallback for capture failures only.
            }
        }
        throw CUAError("CAPTURE_FAILED",
                       "无法截取窗口（window=\(windowNumber.map(String.init) ?? "?")，pid=\(pid)）",
                       hint: "SCK 不可用；不会回退到 screencapture 盲截")
    }

    public static func captureDisplay(displayID: CGDirectDisplayID? = nil,
                                      checkpoint: CUACheckpoint? = nil) throws -> CaptureResult {
        try checkpoint?()
        try CUAPermissions.requireScreenRecording()
        let display = try resolveDisplay(displayID, checkpoint: checkpoint)
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let config = SCStreamConfiguration()
        config.width = display.width
        config.height = display.height
        config.showsCursor = false
        let image = try Self.capture(filter: filter, config: config, checkpoint: checkpoint)
        try checkpoint?()
        let png = try Self.encodePNG(image)
        var scale = CUAScreen.primaryScale
        if let screen = NSScreen.screens.first(where: {
            ($0.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber)?.uint32Value == display.displayID
        }) {
            scale = Double(screen.backingScaleFactor)
        }
        return CaptureResult(pngData: png, pixelWidth: image.width, pixelHeight: image.height, scale: scale, backend: "sck-display")
    }

    // MARK: - SCK

    private static func captureWithSCK(windowID: CGWindowID, scale: Double,
                                       checkpoint: CUACheckpoint?) throws -> CaptureResult {
        let content = try shareableContent(onScreenOnly: false, checkpoint: checkpoint)
        guard let window = content.windows.first(where: { $0.windowID == windowID }) else {
            throw CUAError.captureFailed("SCK 未找到窗口 \(windowID)")
        }
        let filter = SCContentFilter(desktopIndependentWindow: window)
        let config = SCStreamConfiguration()
        let s = max(1, scale)
        config.width = Int((Double(window.frame.width) * s).rounded())
        config.height = Int((Double(window.frame.height) * s).rounded())
        config.showsCursor = false
        config.ignoreShadowsSingleWindow = true
        let image = try capture(filter: filter, config: config, checkpoint: checkpoint)
        try checkpoint?()
        let png = try encodePNG(image)
        return CaptureResult(pngData: png, pixelWidth: image.width, pixelHeight: image.height, scale: s, backend: "sck-window")
    }

    private static func capture(filter: SCContentFilter, config: SCStreamConfiguration,
                                checkpoint: CUACheckpoint?) throws -> CGImage {
        var result: Result<CGImage, Error>?
        let sem = DispatchSemaphore(value: 0)
        let task = Task.detached {
            do {
                let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
                result = .success(image)
            } catch {
                result = .failure(error)
            }
            sem.signal()
        }
        do {
            try waitBounded(sem, seconds: 5, operation: "SCK 截图", checkpoint: checkpoint)
        } catch {
            task.cancel()
            throw error
        }
        switch result {
        case .success(let image): return image
        case .failure(let error): throw CUAError.captureFailed("SCK: \(error.localizedDescription)")
        case nil: throw CUAError.timeout("SCK 截图")
        }
    }

    private static func shareableContent(onScreenOnly: Bool = true,
                                         checkpoint: CUACheckpoint? = nil) throws -> SCShareableContent {
        var result: Result<SCShareableContent, Error>?
        let sem = DispatchSemaphore(value: 0)
        let task = Task.detached {
            do {
                let content = try await SCShareableContent.excludingDesktopWindows(false, onScreenWindowsOnly: onScreenOnly)
                result = .success(content)
            } catch {
                result = .failure(error)
            }
            sem.signal()
        }
        do {
            try waitBounded(sem, seconds: 5, operation: "SCK 枚举窗口", checkpoint: checkpoint)
        } catch {
            task.cancel()
            throw error
        }
        switch result {
        case .success(let c): return c
        case .failure(let e): throw CUAError.captureFailed("SCK 枚举: \(e.localizedDescription)")
        case nil: throw CUAError.timeout("SCK 枚举窗口")
        }
    }

    private static func resolveDisplay(_ id: CGDirectDisplayID?,
                                       checkpoint: CUACheckpoint? = nil) throws -> SCDisplay {
        let content = try shareableContent(onScreenOnly: true, checkpoint: checkpoint)
        if let id, let match = content.displays.first(where: { $0.displayID == id }) { return match }
        guard let first = content.displays.first else { throw CUAError.captureFailed("没有可用显示器") }
        return first
    }

    private static func waitBounded(_ semaphore: DispatchSemaphore, seconds: TimeInterval,
                                    operation: String, checkpoint: CUACheckpoint?) throws {
        let deadline = Date().addingTimeInterval(seconds)
        while Date() < deadline {
            try checkpoint?()
            if semaphore.wait(timeout: .now() + .milliseconds(50)) == .success {
                try checkpoint?()
                return
            }
        }
        throw CUAError.timeout(operation)
    }

    // MARK: - 工具

    public static func encodePNG(_ image: CGImage) throws -> Data {
        let data = NSMutableData()
        guard let dest = CGImageDestinationCreateWithData(data, UTType.png.identifier as CFString, 1, nil) else {
            throw CUAError.captureFailed("无法创建 PNG 目标")
        }
        CGImageDestinationAddImage(dest, image, nil)
        guard CGImageDestinationFinalize(dest) else { throw CUAError.captureFailed("PNG 编码失败") }
        return data as Data
    }

    public static func write(_ png: Data, to path: String) throws {
        let dir = (path as NSString).deletingLastPathComponent
        if !dir.isEmpty { try? FileManager.default.createDirectory(atPath: dir, withIntermediateDirectories: true) }
        try png.write(to: URL(fileURLWithPath: path))
    }
}
