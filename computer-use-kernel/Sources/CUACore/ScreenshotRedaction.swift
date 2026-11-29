import Foundation
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers

public struct CUAScreenshotRedactionPlan: Equatable, Sendable {
    public let imageWidth: Int
    public let imageHeight: Int
    public let outputWidth: Int
    public let outputHeight: Int
    public let secureRectsPixels: [CUARect]
    public let jpegQuality: Double
}

/// Pure image-safety primitives. The production broker screenshot path remains
/// disabled until secure-field discovery and window binding can be proven
/// complete for every captured window.
public enum CUAScreenshotRedaction {
    public static let maxLongEdge = 1_600
    public static let jpegQuality = 0.8
    /// Preview frames are a separate, smaller encoding than a verified screenshot.
    public static let previewMaxLongEdge = 480
    public static let previewJpegQuality = 0.7
    public static let previewMaxBytes = 2 * 1024 * 1024

    public static func makePlan(
        windowFrame: CUARect,
        scale: Double,
        imageWidth: Int,
        imageHeight: Int,
        secureFrames: [CUARect],
        secureFieldScanComplete: Bool,
        maxLongEdge: Int = CUAScreenshotRedaction.maxLongEdge,
        jpegQuality: Double = CUAScreenshotRedaction.jpegQuality
    ) throws -> CUAScreenshotRedactionPlan {
        guard secureFieldScanComplete else {
            throw CUAError.captureFailed("secure field 枚举不完整")
        }
        guard imageWidth > 0, imageHeight > 0, scale.isFinite, scale > 0 else {
            throw CUAError.captureFailed("截图尺寸或 scale 无效")
        }

        let imageBounds = CUARect(x: 0, y: 0, width: Double(imageWidth), height: Double(imageHeight))
        var masks: [CUARect] = []
        for secure in secureFrames {
            guard secure.x.isFinite, secure.y.isFinite,
                  secure.width.isFinite, secure.height.isFinite,
                  !secure.isEmpty else {
                throw CUAError.captureFailed("secure field 几何不可验证")
            }
            let pixel = CUARect(
                x: (secure.x - windowFrame.x) * scale,
                y: (secure.y - windowFrame.y) * scale,
                width: secure.width * scale,
                height: secure.height * scale
            )
            if let clipped = clip(pixel, to: imageBounds) {
                masks.append(clipped)
            }
        }

        let output = boundedOutputSize(width: imageWidth, height: imageHeight, maxLongEdge: maxLongEdge)
        return CUAScreenshotRedactionPlan(
            imageWidth: imageWidth,
            imageHeight: imageHeight,
            outputWidth: output.width,
            outputHeight: output.height,
            secureRectsPixels: masks,
            jpegQuality: jpegQuality
        )
    }

    /// Redact, shrink the long edge to 480, and encode JPEG q0.7.
    ///
    /// An incomplete secure-field scan throws and the caller must not send the
    /// frame. The returned size is the encoded size, which the broker rejects
    /// above 640 on the long edge.
    public static func previewJPEG(
        image: CGImage,
        windowFrame: CUARect,
        scale: Double,
        secureFrames: [CUARect],
        secureFieldScanComplete: Bool
    ) throws -> (data: Data, width: Int, height: Int) {
        let plan = try makePlan(
            windowFrame: windowFrame,
            scale: scale,
            imageWidth: image.width,
            imageHeight: image.height,
            secureFrames: secureFrames,
            secureFieldScanComplete: secureFieldScanComplete,
            maxLongEdge: previewMaxLongEdge,
            jpegQuality: previewJpegQuality
        )
        guard let redacted = redact(image, plan: plan) else {
            throw CUAError.captureFailed("预览打码失败")
        }
        guard let scaled = scaleImage(redacted, width: plan.outputWidth, height: plan.outputHeight) else {
            throw CUAError.captureFailed("预览缩放失败")
        }
        let data = try encodeJPEG(scaled, quality: plan.jpegQuality)
        guard data.count <= previewMaxBytes else {
            throw CUAError.captureFailed("预览帧超过 2 MiB")
        }
        return (data, plan.outputWidth, plan.outputHeight)
    }

    public static func image(from data: Data) -> CGImage? {
        guard let source = CGImageSourceCreateWithData(data as CFData, nil) else { return nil }
        return CGImageSourceCreateImageAtIndex(source, 0, nil)
    }

    public static func scaleImage(_ image: CGImage, width: Int, height: Int) -> CGImage? {
        if image.width == width && image.height == height { return image }
        guard width > 0, height > 0, let context = CGContext(
            data: nil,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            return nil
        }
        context.interpolationQuality = .medium
        context.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
        return context.makeImage()
    }

    public static func clip(_ rect: CUARect, to bounds: CUARect) -> CUARect? {
        let minX = max(rect.x, bounds.x)
        let minY = max(rect.y, bounds.y)
        let maxX = min(rect.x + rect.width, bounds.x + bounds.width)
        let maxY = min(rect.y + rect.height, bounds.y + bounds.height)
        guard maxX > minX, maxY > minY else { return nil }
        return CUARect(x: minX, y: minY, width: maxX - minX, height: maxY - minY)
    }

    public static func boundedOutputSize(width: Int, height: Int,
                                         maxLongEdge: Int = maxLongEdge) -> (width: Int, height: Int) {
        let longest = max(width, height)
        guard longest > maxLongEdge else { return (width, height) }
        let ratio = Double(maxLongEdge) / Double(longest)
        return (
            max(1, Int((Double(width) * ratio).rounded())),
            max(1, Int((Double(height) * ratio).rounded()))
        )
    }

    public static func redact(_ image: CGImage, plan: CUAScreenshotRedactionPlan) -> CGImage? {
        guard let context = CGContext(
            data: nil,
            width: image.width,
            height: image.height,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ) else {
            return nil
        }
        context.draw(image, in: CGRect(x: 0, y: 0, width: image.width, height: image.height))
        context.setFillColor(CGColor(gray: 0, alpha: 1))
        for rect in plan.secureRectsPixels {
            let y = Double(image.height) - rect.y - rect.height
            context.fill(CGRect(x: rect.x, y: y, width: rect.width, height: rect.height))
        }
        return context.makeImage()
    }

    public static func encodeJPEG(_ image: CGImage, quality: Double = jpegQuality) throws -> Data {
        let data = NSMutableData()
        guard let destination = CGImageDestinationCreateWithData(
            data,
            UTType.jpeg.identifier as CFString,
            1,
            nil
        ) else {
            throw CUAError.captureFailed("无法创建 JPEG 目标")
        }
        CGImageDestinationAddImage(
            destination,
            image,
            [kCGImageDestinationLossyCompressionQuality: quality] as CFDictionary
        )
        guard CGImageDestinationFinalize(destination) else {
            throw CUAError.captureFailed("JPEG 编码失败")
        }
        return data as Data
    }
}
