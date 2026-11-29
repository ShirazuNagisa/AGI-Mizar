import Foundation
import CoreGraphics
import ApplicationServices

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

public protocol CUAPreviewSampling: AnyObject {
    func previewSample(windowId: Int) -> CUAPreviewSample
}

/// 4 fps preview of one approved window.
///
/// The timer skips a tick whose previous frame is still being encoded. Three
/// capture failures stop the preview. An incomplete secure-field scan skips
/// that frame and leaves the timer running.
public final class CUAPreviewSession {
    public static let intervalMs = 250
    public static let maxConsecutiveFailures = 3

    private let lock = NSLock()
    private let queue = DispatchQueue(label: "agi.cua.preview")
    private var timer: DispatchSourceTimer?
    private var running = false
    private var inFlight = false
    private var failures = 0
    private var requestID = ""
    private var windowId = 0
    private weak var sampler: CUAPreviewSampling?
    private weak var sender: SidecarEventWriter?
    public private(set) var skippedScans = 0

    public init() {}

    /// Local mode is refused. A second start for the same window only updates
    /// the request id the next frame is bound to.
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
            lock.unlock()
            return
        }
        failures = 0
        skippedScans = 0
        running = true
        lock.unlock()
        guard installsTimer else { return }
        installTimer()
    }

    public func stop() {
        lock.lock()
        running = false
        let timer = self.timer
        self.timer = nil
        lock.unlock()
        timer?.cancel()
    }

    /// One frame, used by the timer and by tests that do not install one.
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
            lock.lock()
            skippedScans += 1
            lock.unlock()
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
                lock.lock()
                skippedScans += 1
                lock.unlock()
                return
            } catch {
                noteFailure()
                return
            }
            lock.lock()
            let still = running && self.requestID == requestID && self.windowId == windowId
            lock.unlock()
            guard still else { return }
            do {
                try sender.sendFrame(
                    requestID: requestID,
                    windowID: UInt32(windowId),
                    width: encoded.width,
                    height: encoded.height,
                    scale: scale,
                    jpeg: encoded.data
                )
                lock.lock()
                failures = 0
                lock.unlock()
            } catch {
                noteFailure()
            }
        }
    }

    private func installTimer() {
        let timer = DispatchSource.makeTimerSource(queue: queue)
        timer.schedule(
            deadline: .now() + .milliseconds(Self.intervalMs),
            repeating: .milliseconds(Self.intervalMs)
        )
        timer.setEventHandler { [weak self] in
            self?.emitOneFrame()
        }
        lock.lock()
        self.timer?.cancel()
        self.timer = timer
        lock.unlock()
        timer.resume()
    }

    private func noteFailure() {
        lock.lock()
        failures += 1
        let stopNow = failures >= Self.maxConsecutiveFailures
        lock.unlock()
        if stopNow {
            stop()
        }
    }
}
