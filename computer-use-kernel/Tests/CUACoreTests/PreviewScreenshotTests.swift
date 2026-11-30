import XCTest
import CoreGraphics
import Dispatch
@testable import CUACore

/// Selection between the live preview frame and the one-shot capture. No real
/// screen, stream or window is touched: the frame source, clock and fallback
/// are all injected.
final class StateScreenshotSelectionTests: XCTestCase {
    private let windowFrame = CUARect(x: 10, y: 20, width: 100, height: 50)

    func testNoLiveStreamFallsBackWithoutWaiting() throws {
        let frame = makeFrame(timestamp: 1_000)
        let source = FakeFrameSource(active: false) { _ in frame }
        var fallbacks = 0
        var waits = 0
        var now: UInt64 = 1_500_000_000

        let result = try CUAStateScreenshot.capture(
            windowId: 7,
            windowFrame: windowFrame,
            scale: 2,
            frames: source,
            now: { now },
            wait: { nanos in waits += 1; now += nanos },
            fallback: { fallbacks += 1; return fallbackResult() }
        )

        XCTAssertEqual(fallbacks, 1)
        XCTAssertEqual(waits, 0, "no stream means no first-frame wait")
        XCTAssertEqual(result.backend, "fallback")
        XCTAssertEqual(source.reads, 0)
    }

    func testFreshFrameIsEncodedWithoutOneShotCapture() throws {
        let frame = makeFrame(timestamp: 1_000_000)
        let source = FakeFrameSource(active: true) { _ in frame }
        var fallbacks = 0
        var waits = 0
        var now: UInt64 = 1_500_000_000

        let result = try CUAStateScreenshot.capture(
            windowId: 7,
            windowFrame: windowFrame,
            scale: 2,
            frames: source,
            now: { now },
            wait: { nanos in waits += 1; now += nanos },
            fallback: { fallbacks += 1; return fallbackResult() }
        )

        XCTAssertEqual(fallbacks, 0, "a live frame must not trigger a one-shot capture")
        XCTAssertEqual(waits, 0, "a fresh frame is served on the first read")
        XCTAssertEqual(result.backend, "preview-stream")
        XCTAssertEqual(result.scale, 2)
        XCTAssertEqual(result.pixelWidth, 200, "pixels = window points × scale")
        XCTAssertEqual(result.pixelHeight, 100)
        let decoded = try XCTUnwrap(CUAScreenshotRedaction.image(from: result.pngData))
        XCTAssertEqual(decoded.width, 200)
        XCTAssertEqual(decoded.height, 100)
    }

    func testWaitsForFirstFrameForAtMost500ms() throws {
        let frame = makeFrame(timestamp: 0)
        // First read happens before the stream produced anything; the second
        // read (after one poll) sees the first frame.
        let source = FakeFrameSource(active: true) { reads in reads >= 2 ? frame : nil }
        var fallbacks = 0
        var waited: UInt64 = 0
        var now: UInt64 = 0

        let result = try CUAStateScreenshot.capture(
            windowId: 7,
            windowFrame: windowFrame,
            scale: 2,
            frames: source,
            now: { now },
            wait: { nanos in waited += nanos; now += nanos },
            fallback: { fallbacks += 1; return fallbackResult() }
        )

        XCTAssertEqual(fallbacks, 0)
        XCTAssertEqual(waited, CUAStateScreenshot.pollIntervalNanos)
        XCTAssertLessThanOrEqual(waited, CUAStateScreenshot.firstFrameTimeoutNanos)
        XCTAssertEqual(result.backend, "preview-stream")
    }

    func testNoFirstFrameFallsBackAfterTheFullWait() throws {
        let source = FakeFrameSource(active: true)
        var fallbacks = 0
        var waited: UInt64 = 0
        var now: UInt64 = 0

        let result = try CUAStateScreenshot.capture(
            windowId: 7,
            windowFrame: windowFrame,
            scale: 2,
            frames: source,
            now: { now },
            wait: { nanos in waited += nanos; now += nanos },
            fallback: { fallbacks += 1; return fallbackResult() }
        )

        XCTAssertEqual(fallbacks, 1)
        XCTAssertEqual(waited, CUAStateScreenshot.firstFrameTimeoutNanos,
                       "the wait is bounded by 500 ms")
        XCTAssertEqual(result.backend, "fallback")
    }

    func testStaleFrameIsNotReusedAndFallsBack() throws {
        let frame = makeFrame(timestamp: 0)
        let source = FakeFrameSource(active: true) { _ in frame }
        var fallbacks = 0
        var now: UInt64 = CUAStateScreenshot.maxFrameAgeNanos + 1

        let result = try CUAStateScreenshot.capture(
            windowId: 7,
            windowFrame: windowFrame,
            scale: 2,
            frames: source,
            now: { now },
            wait: { nanos in now += nanos },
            fallback: { fallbacks += 1; return fallbackResult() }
        )

        XCTAssertEqual(fallbacks, 1, "a frame older than 2 s is not evidence")
        XCTAssertEqual(result.backend, "fallback")
    }

    func testFrameOlderThanTwoSecondsIsNotFresh() {
        let frame = makeFrame(timestamp: 10)
        XCTAssertTrue(CUAStateScreenshot.isFresh(frame, now: 10 + CUAStateScreenshot.maxFrameAgeNanos))
        XCTAssertFalse(CUAStateScreenshot.isFresh(frame, now: 11 + CUAStateScreenshot.maxFrameAgeNanos))
        XCTAssertTrue(CUAStateScreenshot.isFresh(frame, now: 0), "clock-in-the-future stays usable")
    }
}

final class PreviewFrameCacheTests: XCTestCase {
    func testStreamCachesLatestFrameAndDropsItOnStop() {
        let session = CUAPreviewSession()
        let preview = CUAContinuousPreview(
            windowId: 7,
            source: FakeStreamSource(),
            sender: SidecarEventWriter(socketPath: "/tmp/unused", instanceId: "cache"),
            session: session
        )

        preview.cacheFrame(image: solidImage(width: 8, height: 4), scale: 2)
        let frame = preview.latestFrame(windowId: 7)
        XCTAssertEqual(frame?.pixelWidth, 8)
        XCTAssertEqual(frame?.pixelHeight, 4)
        XCTAssertEqual(frame?.scale, 2)
        XCTAssertGreaterThan(frame?.timestamp ?? 0, 0)
        XCTAssertNil(preview.latestFrame(windowId: 8), "frames are bound to the stream's window")

        preview.stop()
        XCTAssertNil(preview.latestFrame(windowId: 7))
        XCTAssertNil(session.latestFrame(windowId: 7))
        XCTAssertFalse(session.hasPreviewStream(windowId: 7))
    }

    func testSessionServesNoFrameWithoutAnActiveStream() {
        let session = CUAPreviewSession()
        XCTAssertFalse(session.hasPreviewStream(windowId: 7))
        XCTAssertNil(session.latestFrame(windowId: 7))
    }

    func testConcurrentCacheReadsAndWritesAreSerialized() {
        let preview = CUAContinuousPreview(
            windowId: 7,
            source: FakeStreamSource(),
            sender: SidecarEventWriter(socketPath: "/tmp/unused", instanceId: "cache-threads"),
            session: CUAPreviewSession()
        )
        let image = solidImage(width: 16, height: 8)

        DispatchQueue.concurrentPerform(iterations: 500) { index in
            if index % 2 == 0 {
                preview.cacheFrame(image: image, scale: 2)
            } else {
                _ = preview.latestFrame(windowId: 7)
            }
        }

        XCTAssertNotNil(preview.latestFrame(windowId: 7))
    }
}

// MARK: - Helpers

private final class FakeFrameSource: CUAPreviewFrameSource {
    var active: Bool
    private let provider: (Int) -> CUAPreviewFrame?
    private(set) var reads = 0

    init(active: Bool, provider: @escaping (Int) -> CUAPreviewFrame? = { _ in nil }) {
        self.active = active
        self.provider = provider
    }

    func hasPreviewStream(windowId: Int) -> Bool { active }

    func latestFrame(windowId: Int) -> CUAPreviewFrame? {
        reads += 1
        return provider(reads)
    }
}

private final class FakeStreamSource: CUAPreviewStreamSource {
    func previewWindowGeometry(windowId: Int) -> (frame: CUARect, scale: Double)? { nil }
    func previewSecureScan(windowId: Int) -> CUASecureScan? { nil }
}

private func makeFrame(timestamp: UInt64) -> CUAPreviewFrame {
    let image = solidImage(width: 8, height: 4)
    return CUAPreviewFrame(
        image: image,
        pixelWidth: image.width,
        pixelHeight: image.height,
        scale: 2,
        timestamp: timestamp
    )
}

private func fallbackResult() -> CaptureResult {
    CaptureResult(pngData: Data(), pixelWidth: 1, pixelHeight: 1, scale: 1, backend: "fallback")
}

private func solidImage(width: Int, height: Int) -> CGImage {
    let context = CGContext(
        data: nil,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    )!
    context.setFillColor(CGColor(gray: 0.5, alpha: 1))
    context.fill(CGRect(x: 0, y: 0, width: width, height: height))
    return context.makeImage()!
}
