import Foundation
import CoreGraphics

/// One decoded frame from the live preview stream.
///
/// The stream owns the pixels while a preview is active. `get_app_state` reuses
/// this frame instead of taking a one-shot `SCScreenshotManager` picture, which
/// would race the open `SCStream` and surface as `PROTOCOL_MISMATCH`.
public struct CUAPreviewFrame {
    /// Decoded sample, before secure-field redaction. The preview path redacts
    /// its own JPEG; the state screenshot keeps the same raw pixels the
    /// one-shot capture returned.
    public let image: CGImage
    public let pixelWidth: Int
    public let pixelHeight: Int
    /// Pixels per point of the captured window (display backing scale).
    public let scale: Double
    /// Monotonic time the frame was decoded, from
    /// `DispatchTime.now().uptimeNanoseconds`.
    public let timestamp: UInt64

    public init(
        image: CGImage,
        pixelWidth: Int,
        pixelHeight: Int,
        scale: Double,
        timestamp: UInt64
    ) {
        self.image = image
        self.pixelWidth = pixelWidth
        self.pixelHeight = pixelHeight
        self.scale = scale
        self.timestamp = timestamp
    }
}

/// Thread-safe read side of a live preview stream, implemented by
/// `CUAPreviewSession` (which forwards to the current `CUAContinuousPreview`).
public protocol CUAPreviewFrameSource: AnyObject {
    /// `true` while a stream for this window exists, even before its first
    /// frame arrives. Only then is waiting for a first frame worthwhile.
    func hasPreviewStream(windowId: Int) -> Bool
    /// Latest decoded frame, or `nil` when the stream has not produced one.
    func latestFrame(windowId: Int) -> CUAPreviewFrame?
}

/// Chooses the screenshot for `get_app_state`: a recent live frame when a
/// preview stream is active, otherwise the one-shot capture.
///
/// Timeline when a stream is active but has no frame yet:
/// 1. poll the frame cache every 10 ms for at most 500 ms (first frame);
/// 2. keep a frame only while it is at most 2 s old;
/// 3. fall back to the original one-shot capture when nothing usable arrived,
///    so a not-yet-warm stream cannot make `get_app_state` fail where it used
///    to work.
public enum CUAStateScreenshot {
    public static let maxFrameAgeNanos: UInt64 = 2_000_000_000
    public static let firstFrameTimeoutNanos: UInt64 = 500_000_000
    public static let pollIntervalNanos: UInt64 = 10_000_000

    public static func capture(
        windowId: Int?,
        windowFrame: CUARect,
        scale: Double,
        frames: CUAPreviewFrameSource?,
        now: () -> UInt64 = { DispatchTime.now().uptimeNanoseconds },
        wait: (UInt64) -> Void = { nanos in
            Thread.sleep(forTimeInterval: Double(nanos) / 1_000_000_000)
        },
        checkpoint: () throws -> Void = {},
        fallback: () throws -> CaptureResult
    ) throws -> CaptureResult {
        if let windowId, let frames, frames.hasPreviewStream(windowId: windowId) {
            var waited: UInt64 = 0
            while true {
                if let frame = frames.latestFrame(windowId: windowId),
                   isFresh(frame, now: now()) {
                    return try screenshot(from: frame, windowFrame: windowFrame, scale: scale)
                }
                guard waited < firstFrameTimeoutNanos else { break }
                try checkpoint()
                let step = min(pollIntervalNanos, firstFrameTimeoutNanos - waited)
                wait(step)
                waited += step
            }
        }
        return try fallback()
    }

    static func isFresh(_ frame: CUAPreviewFrame, now: UInt64) -> Bool {
        // A timestamp from the future cannot happen with the same monotonic
        // clock; treat it as fresh instead of wrapping into "very old".
        guard now >= frame.timestamp else { return true }
        return now - frame.timestamp <= maxFrameAgeNanos
    }

    /// Encode a cached frame as the state screenshot.
    ///
    /// `CaptureResult` promises `pixels = window points × scale`; the broker
    /// and the coordinate-evidence check both compare the screenshot size with
    /// that product. The stream is capped at `CUAPreviewSession.maxFrameEdge`
    /// pixels wide, so the frame is stretched to the window's native pixel size
    /// here. The PNG then follows exactly the same contract as a one-shot SCK
    /// capture (the detail is limited by the stream resolution).
    static func screenshot(
        from frame: CUAPreviewFrame,
        windowFrame: CUARect,
        scale: Double
    ) throws -> CaptureResult {
        let captureScale = scale.isFinite && scale > 0 ? scale : frame.scale
        var width = frame.pixelWidth
        var height = frame.pixelHeight
        if windowFrame.width > 0, windowFrame.height > 0,
           captureScale.isFinite, captureScale > 0 {
            width = max(1, Int((windowFrame.width * captureScale).rounded()))
            height = max(1, Int((windowFrame.height * captureScale).rounded()))
        }
        guard let image = CUAScreenshotRedaction.scaleImage(frame.image, width: width, height: height) else {
            throw CUAError.captureFailed("预览帧缩放失败")
        }
        let png = try CUACapture.encodePNG(image)
        return CaptureResult(
            pngData: png,
            pixelWidth: image.width,
            pixelHeight: image.height,
            scale: captureScale,
            backend: "preview-stream"
        )
    }
}
