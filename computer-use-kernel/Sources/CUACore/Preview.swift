import Foundation
import CoreGraphics
import CoreImage
import CoreMedia
import ApplicationServices
import ScreenCaptureKit

/// One node of a secure-field walk. A secure node with no frame, a child list
/// that could not be read, or a walk that hits the node budget is incomplete:
/// the preview must not send that frame.
public struct CUASecureScanNode: Sendable {
    public var secure: Bool
    public var frame: CUARect?
    public var childrenReadable: Bool
    public var children: [CUASecureScanNode]

    public init(
        secure: Bool,
        frame: CUARect? = nil,
        childrenReadable: Bool = true,
        children: [CUASecureScanNode] = []
    ) {
        self.secure = secure
        self.frame = frame
        self.childrenReadable = childrenReadable
        self.children = children
    }
}

public struct CUASecureScan: Equatable, Sendable {
    public let complete: Bool
    public let frames: [CUARect]
}

public enum CUASecureFieldScanner {
    public static let maxNodes = 3_000

    public static func scan(_ root: CUASecureScanNode, maxNodes: Int = maxNodes) -> CUASecureScan {
        var frames: [CUARect] = []
        var seen = 0
        var complete = true

        func walk(_ node: CUASecureScanNode) {
            guard complete else { return }
            if seen >= maxNodes {
                complete = false
                return
            }
            seen += 1
            if node.secure {
                guard let frame = node.frame, !frame.isEmpty else {
                    complete = false
                    return
                }
                frames.append(frame)
            }
            guard node.childrenReadable else {
                complete = false
                return
            }
            for child in node.children {
                walk(child)
            }
        }

        walk(root)
        return CUASecureScan(complete: complete, frames: complete ? frames : [])
    }

    /// Walk one approved window. Any AX read that is not a definite empty list
    /// makes the scan incomplete.
    public static func scan(window: AXElement, maxNodes: Int = maxNodes) -> CUASecureScan {
        var frames: [CUARect] = []
        var seen = 0
        var complete = true

        func walk(_ element: AXElement) {
            guard complete else { return }
            if seen >= maxNodes {
                complete = false
                return
            }
            seen += 1
            if element.isSecure {
                guard let frame = element.frame(), !frame.isEmpty else {
                    complete = false
                    return
                }
                frames.append(frame)
            }
            guard let children = childElements(element) else {
                complete = false
                return
            }
            for child in children {
                walk(child)
            }
        }

        walk(window)
        return CUASecureScan(complete: complete, frames: complete ? frames : [])
    }

    /// `nil` means the children attribute could not be read, so the scan must
    /// fail closed. An empty array means the element has no children.
    private static func childElements(_ element: AXElement) -> [AXElement]? {
        var value: CFTypeRef?
        let error = AXUIElementCopyAttributeValue(element.raw, kAXChildrenAttribute as CFString, &value)
        switch error {
        case .success:
            guard let values = value as? [AXUIElement] else { return [] }
            return values.map(AXElement.init)
        case .noValue, .attributeUnsupported:
            return []
        default:
            return nil
        }
    }
}

public enum CUAPreviewSample {
    case ready(image: CGImage, windowFrame: CUARect, scale: Double, secureFrames: [CUARect])
    case incomplete
    case failed
}

/// One-shot sampling used by `emitOneFrame()` and by tests.
public protocol CUAPreviewSampling: AnyObject {
    func previewSample(windowId: Int) -> CUAPreviewSample
}

/// Geometry and secure-field data for the continuous stream.
///
/// Kept separate from `CUAPreviewSampling` so a 4 fps stream never takes a
/// second `SCScreenshotManager` screenshot: the stream owns the pixels, this
/// source only answers "where is the window" and "what must be blacked out".
public protocol CUAPreviewStreamSource: AnyObject {
    func previewWindowGeometry(windowId: Int) -> (frame: CUARect, scale: Double)?
    func previewSecureScan(windowId: Int) -> CUASecureScan?
}

/// At most one AX walk per second; every other frame reuses the last result.
/// An incomplete result is cached too, so a failing scan cannot turn into four
/// AX walks a second, and each frame inside the window is dropped.
///
/// The cached walk is tagged with the window geometry it was taken at. Secure
/// frames are absolute screen coordinates; if the window moved or changed
/// scale since the walk, the masks no longer describe where the fields are, so
/// the caller must drop the frame instead of sending it.
struct CUASecureScanCache {
    static let refreshIntervalNanos: UInt64 = 1_000_000_000

    struct Entry {
        let scan: CUASecureScan?
        let windowFrame: CUARect
        let scale: Double
    }

    private var lastEntry: Entry?
    private var refreshedAt: UInt64?

    mutating func entry(
        now: UInt64,
        windowFrame: CUARect,
        scale: Double,
        refresh: () -> CUASecureScan?
    ) -> Entry {
        if let lastEntry, let refreshedAt, now &- refreshedAt < Self.refreshIntervalNanos {
            return lastEntry
        }
        let entry = Entry(scan: refresh(), windowFrame: windowFrame, scale: scale)
        lastEntry = entry
        refreshedAt = now
        return entry
    }
}

/// Display-level share used only for the system screen-sharing indicator.
///
/// ScreenCaptureKit presents a menu-bar sharing control for every active
/// `SCStream`. A window-only stream is still subject to that UI, but in practice
/// macOS only presents the capsule for a display stream; keeping a tiny 1 fps
/// display stream alongside the window preview gives the capsule without
/// replacing the pixels the card shows.
final class CUASharingIndicator: NSObject, SCStreamOutput, SCStreamDelegate {
    private let lock = NSLock()
    private var stream: SCStream?
    private var setup: Task<Void, Never>?
    private let queue = DispatchQueue(label: "agi.cua.sharing-indicator")

    func start() {
        lock.lock()
        guard stream == nil, setup == nil else {
            lock.unlock()
            return
        }
        let task = Task.detached(priority: .utility) { [weak self] in
            guard let self else { return }
            await self.run()
        }
        setup = task
        lock.unlock()
    }

    func stop() {
        lock.lock()
        let task = setup
        let current = stream
        setup = nil
        stream = nil
        lock.unlock()
        task?.cancel()
        if let current {
            Task.detached { try? await current.stopCapture() }
        }
    }

    private func run() async {
        do {
            let content = try await SCShareableContent.excludingDesktopWindows(
                false,
                onScreenWindowsOnly: true
            )
            guard let display = content.displays.first else { return }
            let configuration = SCStreamConfiguration()
            configuration.width = 320
            configuration.height = 180
            configuration.showsCursor = false
            configuration.minimumFrameInterval = CMTime(value: 1, timescale: 1)
            let filter = SCContentFilter(display: display, excludingWindows: [])
            let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: queue)
            lock.lock()
            guard setup != nil else {
                lock.unlock()
                return
            }
            self.stream = stream
            lock.unlock()
            try await stream.startCapture()
        } catch {
            // No indicator stream is better than failing the preview itself.
            lock.lock()
            setup = nil
            stream = nil
            lock.unlock()
        }
    }

    func stream(
        _ stream: SCStream,
        didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of outputType: SCStreamOutputType
    ) {}

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        lock.lock()
        setup = nil
        self.stream = nil
        lock.unlock()
    }
}

/// 4 fps preview of one approved window.
///
/// Production capture is a window-level `SCStream`: `start` still returns
/// synchronously, and a detached task resolves `SCShareableContent` and starts
/// the stream. Frames arrive on a dedicated serial queue, are redacted with the
/// cached secure-field scan and encoded through `CUAScreenshotRedaction`.
///
/// `installsTimer` keeps the existing signature and tests: it now means "start
/// continuous capture". Tests pass `false` and drive `emitOneFrame()` directly.
public final class CUAPreviewSession {
    public static let intervalMs = 250
    public static let maxConsecutiveFailures = 3
    /// The broker's own admission limit (`MAX_FRAME_EDGE`). The stream asks for
    /// at most this many pixels of width; the encoder's existing 480 long-edge
    /// bound still applies on top of it.
    public static let maxFrameEdge = 640

    private let lock = NSLock()
    private var running = false
    private var inFlight = false
    private var failures = 0
    private var requestID = ""
    private var windowId = 0
    private weak var sampler: CUAPreviewSampling?
    private weak var sender: SidecarEventWriter?
    private var continuous: CUAContinuousPreview?
    /// A display-level share whose only job is to make macOS show its own
    /// screen-sharing capsule. The preview pixels come from the window stream
    /// so another app covering the target cannot appear in the card.
    private let sharingIndicator = CUASharingIndicator()
    /// Stops a stream that no tool call has touched for a while. Without this
    /// the display capture (and macOS's sharing capsule) would outlive the turn
    /// because the sidecar is long-lived.
    private var idleStop: DispatchWorkItem?
    public private(set) var skippedScans = 0

    public init() {}

    /// Local mode is refused. A second start for the same window only updates
    /// the request id the next frame is bound to; the running stream is reused.
    public func start(
        windowId: Int,
        requestID: String,
        brokerMode: Bool,
        sampler: CUAPreviewSampling,
        sender: SidecarEventWriter,
        installsTimer: Bool = true
    ) throws {
        guard brokerMode else {
            throw CUAError.captureFailed("preview 只在 broker 模式可用")
        }
        guard windowId > 0, requestID.allSatisfy(\.isNumber), !requestID.isEmpty else {
            throw CUAError.captureFailed("preview 缺少窗口或请求编号")
        }
        lock.lock()
        let sameWindow = running && self.windowId == windowId
        self.requestID = requestID
        self.windowId = windowId
        self.sampler = sampler
        self.sender = sender
        if sameWindow {
            let streamLive = continuous != nil
            lock.unlock()
            if installsTimer {
                sharingIndicator.start()
            }
            armIdleStop()
            if installsTimer, !streamLive {
                startContinuousCapture(windowId: windowId, sampler: sampler, sender: sender)
            }
            return
        }
        failures = 0
        skippedScans = 0
        running = true
        let previous = continuous
        continuous = nil
        lock.unlock()
        previous?.stop()
        if installsTimer {
            sharingIndicator.start()
        }
        armIdleStop()
        guard installsTimer else { return }
        startContinuousCapture(windowId: windowId, sampler: sampler, sender: sender)
    }

    public func stop() {
        lock.lock()
        running = false
        let stream = continuous
        continuous = nil
        idleStop?.cancel()
        idleStop = nil
        lock.unlock()
        sharingIndicator.stop()
        stream?.stop()
    }

    /// Re-arm the inactivity stop. Every tool call that targets a window calls
    /// `start`, so a live turn keeps the stream; a turn that ends stops it.
    private func armIdleStop() {
        let work = DispatchWorkItem { [weak self] in self?.stop() }
        lock.lock()
        idleStop?.cancel()
        idleStop = work
        lock.unlock()
        DispatchQueue.global(qos: .utility).asyncAfter(deadline: .now() + 15, execute: work)
    }

    /// A stream reports a terminal failure or an unexpected stop. Only the
    /// session's current stream may end the preview; a late callback from a
    /// stream that was already replaced must not stop its successor.
    func endPreview(from preview: CUAContinuousPreview) {
        lock.lock()
        let isCurrent = continuous === preview
        lock.unlock()
        if isCurrent {
            stop()
        }
    }

    /// One frame, used by tests that do not start a stream. Production frames
    /// come from `SCStreamOutput`.
    public func emitOneFrame() {
        lock.lock()
        guard running, !inFlight else {
            lock.unlock()
            return
        }
        inFlight = true
        let requestID = self.requestID
        let windowId = self.windowId
        let sampler = self.sampler
        let sender = self.sender
        lock.unlock()

        defer {
            lock.lock()
            inFlight = false
            lock.unlock()
        }

        guard let sampler, let sender else {
            noteFailure()
            return
        }
        switch sampler.previewSample(windowId: windowId) {
        case .incomplete:
            noteSkippedScan()
            return
        case .failed:
            noteFailure()
            return
        case .ready(let image, let windowFrame, let scale, let secureFrames):
            let encoded: (data: Data, width: Int, height: Int)
            do {
                encoded = try CUAScreenshotRedaction.previewJPEG(
                    image: image,
                    windowFrame: windowFrame,
                    scale: scale,
                    secureFrames: secureFrames,
                    secureFieldScanComplete: true
                )
            } catch let error as CUAError where error.message.contains("枚举不完整") {
                noteSkippedScan()
                return
            } catch {
                noteFailure()
                return
            }
            guard isCurrentTarget(requestID: requestID, windowId: windowId) else { return }
            do {
                try sender.sendFrame(
                    requestID: requestID,
                    windowID: UInt32(windowId),
                    width: encoded.width,
                    height: encoded.height,
                    scale: scale,
                    jpeg: encoded.data
                )
                noteSuccess()
            } catch {
                noteFailure()
            }
        }
    }

    // MARK: - Continuous capture plumbing

    private func startContinuousCapture(
        windowId: Int,
        sampler: CUAPreviewSampling,
        sender: SidecarEventWriter
    ) {
        guard let source = sampler as? CUAPreviewStreamSource else { return }
        // Stop can race the first start. The guard inside the lock decides
        // whether this window is still the one the session wants; a preview
        // created below is only started while it is still the current one.
        lock.lock()
        guard running, self.windowId == windowId else {
            lock.unlock()
            return
        }
        let preview = CUAContinuousPreview(
            windowId: windowId,
            source: source,
            sender: sender,
            session: self
        )
        let previous = continuous
        continuous = preview
        lock.unlock()
        previous?.stop()
        preview.start()
    }

    /// The frame target under the session lock. `nil` means the preview was
    /// stopped or rebound to another window between two frames.
    func frameTarget(windowId: Int) -> (requestID: String, windowId: Int, sender: SidecarEventWriter)? {
        lock.lock()
        defer { lock.unlock() }
        guard running, self.windowId == windowId, let sender else { return nil }
        return (requestID, self.windowId, sender)
    }

    func isCurrentTarget(requestID: String, windowId: Int) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return running && self.requestID == requestID && self.windowId == windowId
    }

    func noteSkippedScan() {
        lock.lock()
        skippedScans += 1
        lock.unlock()
    }

    func noteSuccess() {
        lock.lock()
        failures = 0
        lock.unlock()
    }

    func noteFailure() {
        lock.lock()
        failures += 1
        let stopNow = failures >= Self.maxConsecutiveFailures
        lock.unlock()
        if stopNow {
            stop()
        }
    }
}

/// Read side used by `get_app_state`: the session lock decides whether the
/// stream is still bound to the requested window, then the stream's own lock
/// serves the frame. `stop()` drops the stream reference, so a read that races
/// it sees "no stream" and falls back to one-shot capture.
extension CUAPreviewSession: CUAPreviewFrameSource {
    public func hasPreviewStream(windowId: Int) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return running && self.windowId == windowId && continuous != nil
    }

    public func latestFrame(windowId: Int) -> CUAPreviewFrame? {
        lock.lock()
        guard running, self.windowId == windowId, let preview = continuous else {
            lock.unlock()
            return nil
        }
        lock.unlock()
        return preview.latestFrame(windowId: windowId)
    }
}

/// One window-level `SCStream`. `start()` returns immediately; the async
/// `SCShareableContent` lookup and `startCapture()` run on a detached task.
/// `stop()` is safe before, during and after that setup: a generation check
/// disposes a stream that finishes setting up after the stop.
final class CUAContinuousPreview: NSObject, SCStreamOutput, SCStreamDelegate {
    private let windowId: Int
    private weak var source: CUAPreviewStreamSource?
    private let sender: SidecarEventWriter
    private weak var session: CUAPreviewSession?
    private let sampleQueue = DispatchQueue(label: "agi.cua.preview.stream")
    private let ciContext = CIContext(options: nil)
    private let lock = NSLock()
    private var stream: SCStream?
    private var setupTask: Task<Void, Never>?
    private var stopped = false
    private var generation: UInt64 = 0
    private var scanCache = CUASecureScanCache()
    /// Latest decoded sample. Written on the sample queue, read from whichever
    /// thread calls `get_app_state`; always guarded by `lock`.
    private var cachedFrame: CUAPreviewFrame?

    init(
        windowId: Int,
        source: CUAPreviewStreamSource,
        sender: SidecarEventWriter,
        session: CUAPreviewSession
    ) {
        self.windowId = windowId
        self.source = source
        self.sender = sender
        self.session = session
    }

    /// Non-blocking. Once stopped this instance never starts.
    func start() {
        lock.lock()
        guard !stopped else {
            lock.unlock()
            return
        }
        generation &+= 1
        let generation = self.generation
        let task = Task.detached(priority: .userInitiated) { [weak self] in
            guard let self else { return }
            await self.run(generation: generation)
        }
        setupTask = task
        lock.unlock()
    }

    /// Cancels a pending setup and stops a running stream. The sample queue is
    /// owned by this instance, so dropping the reference lets it drain.
    func stop() {
        lock.lock()
        stopped = true
        generation &+= 1
        let stream = self.stream
        self.stream = nil
        let task = setupTask
        setupTask = nil
        cachedFrame = nil
        lock.unlock()
        task?.cancel()
        if let stream {
            Task.detached { try? await stream.stopCapture() }
        }
    }

    /// Latest frame for this stream's window, or `nil` before the first sample
    /// or after `stop()`.
    func latestFrame(windowId: Int) -> CUAPreviewFrame? {
        lock.lock()
        defer { lock.unlock() }
        guard !stopped, self.windowId == windowId else { return nil }
        return cachedFrame
    }

    /// Store one decoded sample. Internal so the frame cache can be tested
    /// without starting a real `SCStream`.
    func cacheFrame(image: CGImage, scale: Double) {
        let frame = CUAPreviewFrame(
            image: image,
            pixelWidth: image.width,
            pixelHeight: image.height,
            scale: scale,
            timestamp: DispatchTime.now().uptimeNanoseconds
        )
        lock.lock()
        guard !stopped else {
            lock.unlock()
            return
        }
        cachedFrame = frame
        lock.unlock()
    }

    private func isCurrent(_ generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        return !stopped && self.generation == generation
    }

    /// Stores the stream only while this setup is still the live one. Keeping
    /// the lock in a synchronous helper avoids `NSLock.unlock()` inside `async`.
    private func install(_ stream: SCStream, generation: UInt64) -> Bool {
        lock.lock()
        defer { lock.unlock() }
        guard !stopped, generation == self.generation else { return false }
        self.stream = stream
        return true
    }

    private func run(generation: UInt64) async {
        do {
            let content = try await SCShareableContent.excludingDesktopWindows(
                false,
                onScreenWindowsOnly: true
            )
            guard isCurrent(generation) else { return }
            guard let window = content.windows.first(where: { $0.windowID == CGWindowID(windowId) }),
                  window.frame.width > 0, window.frame.height > 0 else {
                // No window, no frames: end the preview instead of retrying a
                // capture that cannot show anything.
                session?.endPreview(from: self)
                return
            }

            let windowFrame = CUARect(window.frame)
            let scale = max(1, CUAScreen.scale(for: windowFrame))
            // Pixels come from the window itself: a display crop would show
            // whatever covers the target (the agent UI is usually in front).
            let configuration = SCStreamConfiguration()
            let nativeWidth = (windowFrame.width * scale).rounded()
            let width = min(CUAPreviewSession.maxFrameEdge, max(1, Int(nativeWidth)))
            let aspect = windowFrame.height / windowFrame.width
            let height = max(1, Int((Double(width) * aspect).rounded()))
            configuration.width = width
            configuration.height = height
            configuration.showsCursor = false
            configuration.minimumFrameInterval = CMTime(
                value: 1,
                timescale: CMTimeScale(1000 / CUAPreviewSession.intervalMs)
            )
            configuration.queueDepth = 3

            let filter = SCContentFilter(desktopIndependentWindow: window)
            let stream = SCStream(filter: filter, configuration: configuration, delegate: self)
            try stream.addStreamOutput(self, type: .screen, sampleHandlerQueue: sampleQueue)

            guard install(stream, generation: generation) else { return }

            try await stream.startCapture()
            guard isCurrent(generation) else {
                try? await stream.stopCapture()
                return
            }
        } catch {
            // Nothing will ever arrive on this stream; a preview that keeps
            // "running" without frames is worse than one that stops.
            session?.endPreview(from: self)
        }
    }

    // MARK: - SCStreamOutput

    func stream(
        _ stream: SCStream,
        didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
        of outputType: SCStreamOutputType
    ) {
        guard outputType == .screen else { return }
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(
            sampleBuffer,
            createIfNecessary: false
        ) as? [[SCStreamFrameInfo: Any]],
              let statusRaw = attachments.first?[.status] as? Int,
              SCFrameStatus(rawValue: statusRaw) == .complete else {
            return
        }
        guard let session, let target = session.frameTarget(windowId: windowId) else { return }
        guard let geometry = source?.previewWindowGeometry(windowId: windowId) else {
            session.noteFailure()
            return
        }
        guard let image = cgImage(from: sampleBuffer) else {
            session.noteFailure()
            return
        }
        // Cache the raw sample before the redaction decision: `get_app_state`
        // serves its screenshot from here, and a temporary incomplete scan must
        // not remove the pixels the tool is allowed to return.
        cacheFrame(image: image, scale: geometry.scale)
        let scanEntry = scanCacheEntry(geometry: geometry)
        guard scanEntry.windowFrame == geometry.frame, scanEntry.scale == geometry.scale else {
            // The window moved or changed display scale since the walk; the
            // cached masks point at the old place, so fail closed this frame.
            session.noteSkippedScan()
            return
        }
        guard let scan = scanEntry.scan else {
            session.noteFailure()
            return
        }
        guard scan.complete else {
            session.noteSkippedScan()
            return
        }
        let windowWidth = geometry.frame.width
        guard windowWidth > 0 else {
            session.noteFailure()
            return
        }
        // The stream may already be smaller than window points × display
        // scale; the redaction plan must use the image's own pixel scale.
        let pixelScale = Double(image.width) / windowWidth
        let encoded: (data: Data, width: Int, height: Int)
        do {
            encoded = try CUAScreenshotRedaction.previewJPEG(
                image: image,
                windowFrame: geometry.frame,
                scale: pixelScale,
                secureFrames: scan.frames,
                secureFieldScanComplete: scan.complete
            )
        } catch {
            session.noteFailure()
            return
        }
        guard session.isCurrentTarget(requestID: target.requestID, windowId: target.windowId) else {
            return
        }
        do {
            try target.sender.sendFrame(
                requestID: target.requestID,
                windowID: UInt32(windowId),
                width: encoded.width,
                height: encoded.height,
                scale: geometry.scale,
                jpeg: encoded.data
            )
            session.noteSuccess()
        } catch {
            session.noteFailure()
        }
    }

    private func scanCacheEntry(
        geometry: (frame: CUARect, scale: Double)
    ) -> CUASecureScanCache.Entry {
        scanCache.entry(
            now: DispatchTime.now().uptimeNanoseconds,
            windowFrame: geometry.frame,
            scale: geometry.scale,
            refresh: { [weak source] in source?.previewSecureScan(windowId: windowId) }
        )
    }

    private func cgImage(from sampleBuffer: CMSampleBuffer) -> CGImage? {
        guard let buffer = CMSampleBufferGetImageBuffer(sampleBuffer) else { return nil }
        let ciImage = CIImage(cvPixelBuffer: buffer)
        return ciContext.createCGImage(ciImage, from: ciImage.extent)
    }

    // MARK: - SCStreamDelegate

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        session?.endPreview(from: self)
    }
}
