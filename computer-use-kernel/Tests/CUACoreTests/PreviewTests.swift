import XCTest
import CoreGraphics
import ImageIO
import UniformTypeIdentifiers
@testable import CUACore

final class PreviewRedactionTests: XCTestCase {
    func testIncompleteScanDoesNotEncode() {
        let image = solidImage(width: 20, height: 10, gray: 255)
        XCTAssertThrowsError(try CUAScreenshotRedaction.previewJPEG(
            image: image,
            windowFrame: CUARect(x: 0, y: 0, width: 20, height: 10),
            scale: 1,
            secureFrames: [],
            secureFieldScanComplete: false
        ))
    }

    func testPreviewLongEdgeIs480AndSecurePixelsAreBlack() throws {
        let image = solidImage(width: 960, height: 400, gray: 255)
        let encoded = try CUAScreenshotRedaction.previewJPEG(
            image: image,
            windowFrame: CUARect(x: 0, y: 0, width: 960, height: 400),
            scale: 1,
            secureFrames: [CUARect(x: 0, y: 0, width: 480, height: 400)],
            secureFieldScanComplete: true
        )
        XCTAssertEqual(encoded.width, 480)
        XCTAssertEqual(encoded.height, 200)
        XCTAssertLessThanOrEqual(max(encoded.width, encoded.height), 480)
        XCTAssertEqual([UInt8](encoded.data.prefix(3)), [0xFF, 0xD8, 0xFF])
        let decoded = try XCTUnwrap(CUAScreenshotRedaction.image(from: encoded.data))
        let covered = try XCTUnwrap(pixel(decoded, x: 4, y: 4))
        let clear = try XCTUnwrap(pixel(decoded, x: decoded.width - 4, y: 4))
        XCTAssertLessThan(covered.red, 16)
        XCTAssertGreaterThan(clear.red, 200)
    }

    func testSecureWalkFailsClosedWhenAFrameOrChildListIsMissing() {
        let missing = CUASecureFieldScanner.scan(CUASecureScanNode(
            secure: true,
            frame: nil
        ))
        XCTAssertFalse(missing.complete)
        XCTAssertTrue(missing.frames.isEmpty)

        let unreadable = CUASecureFieldScanner.scan(CUASecureScanNode(
            secure: false,
            childrenReadable: false,
            children: [CUASecureScanNode(secure: true, frame: CUARect(x: 1, y: 1, width: 2, height: 2))]
        ))
        XCTAssertFalse(unreadable.complete)

        let complete = CUASecureFieldScanner.scan(CUASecureScanNode(
            secure: false,
            children: [CUASecureScanNode(
                secure: true,
                frame: CUARect(x: 1, y: 2, width: 3, height: 4)
            )]
        ))
        XCTAssertTrue(complete.complete)
        XCTAssertEqual(complete.frames.count, 1)
    }
}

final class SecureScanCacheTests: XCTestCase {
    private let frame = CUARect(x: 0, y: 0, width: 10, height: 10)

    func testScanIsRefreshedAtMostOncePerSecond() {
        var cache = CUASecureScanCache()
        var calls = 0
        let refresh: () -> CUASecureScan? = {
            calls += 1
            return CUASecureScan(complete: true, frames: [CUARect(x: 0, y: 0, width: 1, height: 1)])
        }

        XCTAssertNotNil(cache.entry(now: 0, windowFrame: frame, scale: 2, refresh: refresh).scan)
        XCTAssertEqual(calls, 1)
        XCTAssertNotNil(cache.entry(now: 250_000_000, windowFrame: frame, scale: 2, refresh: refresh).scan)
        XCTAssertNotNil(cache.entry(now: 999_999_999, windowFrame: frame, scale: 2, refresh: refresh).scan)
        XCTAssertEqual(calls, 1, "frames within a second reuse the cached scan")
        XCTAssertNotNil(cache.entry(now: 1_000_000_000, windowFrame: frame, scale: 2, refresh: refresh).scan)
        XCTAssertEqual(calls, 2)
    }

    func testIncompleteScanIsCachedToo() {
        var cache = CUASecureScanCache()
        var calls = 0
        let refresh: () -> CUASecureScan? = {
            calls += 1
            return CUASecureScan(complete: false, frames: [])
        }

        XCTAssertEqual(cache.entry(now: 5, windowFrame: frame, scale: 2, refresh: refresh).scan?.complete, false)
        XCTAssertEqual(cache.entry(now: 5 + 250_000_000, windowFrame: frame, scale: 2, refresh: refresh).scan?.complete, false)
        XCTAssertEqual(calls, 1)
    }

    func testReusedEntryKeepsTheFrameItWasScannedAt() {
        var cache = CUASecureScanCache()
        var calls = 0
        let refresh: () -> CUASecureScan? = {
            calls += 1
            return CUASecureScan(complete: true, frames: [])
        }
        let moved = CUARect(x: 40, y: 40, width: 10, height: 10)

        XCTAssertEqual(cache.entry(now: 0, windowFrame: frame, scale: 2, refresh: refresh).windowFrame, frame)
        let reused = cache.entry(now: 250_000_000, windowFrame: moved, scale: 2, refresh: refresh)
        XCTAssertEqual(reused.windowFrame, frame, "reused walk is tagged with the geometry it came from")
        XCTAssertEqual(calls, 1, "a moved window waits for the next one-second refresh")
    }
}

private final class ScriptedPreview: CUAPreviewSampling {
    var samples: [CUAPreviewSample]
    init(_ samples: [CUAPreviewSample]) { self.samples = samples }
    func previewSample(windowId: Int) -> CUAPreviewSample {
        samples.isEmpty ? .failed : samples.removeFirst()
    }
}

private final class RecordingTransport: SidecarEventTransport {
    var sent: [[UInt8]] = []
    func connect(socketPath: String) throws -> Int32 { 1 }
    func send(fileDescriptor: Int32, bytes: [UInt8]) throws { sent.append(bytes) }
    func close(fileDescriptor: Int32) {}
}

final class PreviewSessionTests: XCTestCase {
    func testLocalModeRefusesPreview() {
        let session = CUAPreviewSession()
        XCTAssertThrowsError(try session.start(
            windowId: 7,
            requestID: "1",
            brokerMode: false,
            sampler: ScriptedPreview([]),
            sender: SidecarEventWriter(socketPath: "/tmp/unused", instanceId: "test"),
            installsTimer: false
        )) { error in
            XCTAssertEqual((error as? CUAError)?.message, "截图失败：preview 只在 broker 模式可用")
        }
    }

    func testStopPreventsAnotherFrameAndIncompleteScanDoesNotSend() throws {
        let transport = RecordingTransport()
        let writer = SidecarEventWriter(socketPath: "/tmp/preview", instanceId: "preview", transport: transport)
        try writer.connect()
        let image = solidImage(width: 8, height: 8, gray: 255)
        let sampler = ScriptedPreview([
            .incomplete,
            .ready(
                image: image,
                windowFrame: CUARect(x: 0, y: 0, width: 8, height: 8),
                scale: 1,
                secureFrames: []
            ),
        ])
        let session = CUAPreviewSession()
        try session.start(
            windowId: 7,
            requestID: "4",
            brokerMode: true,
            sampler: sampler,
            sender: writer,
            installsTimer: false
        )
        session.emitOneFrame()
        XCTAssertEqual(session.skippedScans, 1)
        XCTAssertEqual(transport.sent.count, 1, "only the hello frame has been written")
        session.emitOneFrame()
        XCTAssertEqual(transport.sent.count, 2)
        let body = try frameBody(transport.sent[1])
        let json = try XCTUnwrap(String(data: body, encoding: .utf8))
        XCTAssertTrue(json.contains("\"type\":\"frame\""))
        XCTAssertTrue(json.contains("\"encoding\":\"jpeg\""))
        XCTAssertTrue(json.contains("cua-frame:4:"))
        XCTAssertTrue(json.contains("\"windowId\":\"7\""))
        session.stop()
        session.emitOneFrame()
        XCTAssertEqual(transport.sent.count, 2)
    }

    func testThreeCaptureFailuresStopThePreview() throws {
        let transport = RecordingTransport()
        let writer = SidecarEventWriter(socketPath: "/tmp/preview-fail", instanceId: "preview", transport: transport)
        try writer.connect()
        let session = CUAPreviewSession()
        try session.start(
            windowId: 7,
            requestID: "4",
            brokerMode: true,
            sampler: ScriptedPreview([.failed, .failed, .failed, .failed]),
            sender: writer,
            installsTimer: false
        )
        session.emitOneFrame()
        session.emitOneFrame()
        session.emitOneFrame()
        session.emitOneFrame()
        XCTAssertEqual(transport.sent.count, 1)
    }
}

private func solidImage(width: Int, height: Int, gray: UInt8) -> CGImage {
    let context = CGContext(
        data: nil,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: 0,
        space: CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
    )!
    context.setFillColor(CGColor(gray: CGFloat(gray) / 255, alpha: 1))
    context.fill(CGRect(x: 0, y: 0, width: width, height: height))
    return context.makeImage()!
}

private func pixel(_ image: CGImage, x: Int, y: Int) -> (red: UInt8, green: UInt8, blue: UInt8)? {
    guard let data = image.dataProvider?.data, let bytes = CFDataGetBytePtr(data) else { return nil }
    let offset = y * image.bytesPerRow + x * image.bitsPerPixel / 8
    return (bytes[offset], bytes[offset + 1], bytes[offset + 2])
}

private func frameBody(_ framed: [UInt8]) throws -> Data {
    XCTAssertGreaterThanOrEqual(framed.count, 4)
    let length = Int(framed[0]) << 24 | Int(framed[1]) << 16 | Int(framed[2]) << 8 | Int(framed[3])
    XCTAssertEqual(length, framed.count - 4)
    return Data(framed.dropFirst(4))
}
