import Darwin
import Foundation

public enum SidecarEventWriterError: Error, Equatable, CustomStringConvertible {
    case alreadyFailed
    case notConnected
    case invalidSocketPath
    case socketPathTooLong
    case connectionFailed(String)
    case encodingFailed(String)
    case sendFailed(String)
    case sequenceExhausted

    public var description: String {
        switch self {
        case .alreadyFailed:
            return "sidecar event writer is closed after a previous failure"
        case .notConnected:
            return "sidecar event writer is not connected"
        case .invalidSocketPath:
            return "sidecar event socket path is invalid"
        case .socketPathTooLong:
            return "sidecar event socket path is too long"
        case .connectionFailed(let detail):
            return "sidecar event connection failed: \(detail)"
        case .encodingFailed(let detail):
            return "sidecar event encoding failed: \(detail)"
        case .sendFailed(let detail):
            return "sidecar event send failed: \(detail)"
        case .sequenceExhausted:
            return "sidecar event sequence is exhausted"
        }
    }
}

public enum SidecarEventPhase: String {
    case begin
    case end
}

protocol SidecarEventTransport: AnyObject {
    func connect(socketPath: String) throws -> Int32
    func send(fileDescriptor: Int32, bytes: [UInt8]) throws
    func close(fileDescriptor: Int32)
}

public final class SidecarEventWriter {
    private static let maxFrameBodyBytes = 16 * 1024 * 1024

    private let lock = NSLock()
    private let socketPath: String
    private let instanceId: String
    private let transport: SidecarEventTransport
    private var fileDescriptor: Int32 = -1
    private var connected = false
    private var failed = false
    private var nextSequence: UInt64 = 1

    public init(socketPath: String, instanceId: String) {
        self.socketPath = socketPath
        self.instanceId = instanceId
        self.transport = UnixSidecarEventTransport()
    }

    internal init(
        socketPath: String,
        instanceId: String,
        transport: SidecarEventTransport
    ) {
        self.socketPath = socketPath
        self.instanceId = instanceId
        self.transport = transport
    }

    deinit {
        lock.lock()
        closeLocked()
        lock.unlock()
    }

    public func connect() throws {
        lock.lock()
        defer { lock.unlock() }

        guard !failed else { throw SidecarEventWriterError.alreadyFailed }
        guard !connected else { return }

        do {
            let descriptor = try transport.connect(socketPath: socketPath)
            fileDescriptor = descriptor
            let body = try encode(HelloPayload(
                instanceId: instanceId,
                pid: getpid(),
                protocolFingerprint: GeneratedCUAContract.protocolFingerprint
            ))
            try transport.send(fileDescriptor: descriptor, bytes: try frame(body))
            connected = true
        } catch {
            failLocked()
            throw normalizedConnectionError(error)
        }
    }

    public func sendToolProgress(
        toolName: String,
        requestIdJSON: String,
        phase: SidecarEventPhase
    ) throws {
        lock.lock()
        defer { lock.unlock() }

        guard !failed else { throw SidecarEventWriterError.alreadyFailed }
        guard connected, fileDescriptor >= 0 else {
            failed = true
            throw SidecarEventWriterError.notConnected
        }

        let sequence = nextSequence
        let (next, overflow) = nextSequence.addingReportingOverflow(1)
        guard !overflow else {
            failLocked()
            throw SidecarEventWriterError.sequenceExhausted
        }
        nextSequence = next

        do {
            let body = try encode(ToolProgressPayload(
                eventId: "cua-progress:\(requestIdJSON):\(phase.rawValue):\(sequence)",
                event: ToolProgressPayload.Event(
                    type: "toolProgress",
                    progress: ToolProgressPayload.Event.Progress(
                        tool: toolName,
                        message: "\(phase.rawValue):\(sequence)",
                        percent: nil
                    )
                )
            ))
            try transport.send(fileDescriptor: fileDescriptor, bytes: try frame(body))
        } catch {
            failLocked()
            throw normalizedSendError(error)
        }
    }

    /// One redacted preview frame. The event id is `cua-frame:<mcp id>:<sequence>`
    /// so the broker can bind it to the approved request. `jpeg` is base64 on the
    /// wire; the broker also accepts a raw byte array.
    public func sendFrame(
        requestID: String,
        windowID: UInt32,
        width: Int,
        height: Int,
        scale: Double,
        jpeg: Data
    ) throws {
        lock.lock()
        defer { lock.unlock() }

        guard !failed else { throw SidecarEventWriterError.alreadyFailed }
        guard connected, fileDescriptor >= 0 else {
            failed = true
            throw SidecarEventWriterError.notConnected
        }
        guard requestID.allSatisfy(\.isNumber), !requestID.isEmpty else {
            throw SidecarEventWriterError.encodingFailed("preview request id must be digits")
        }
        guard width > 0, height > 0, scale.isFinite, scale > 0, !jpeg.isEmpty else {
            throw SidecarEventWriterError.encodingFailed("preview frame is empty")
        }

        let sequence = nextSequence
        let (next, overflow) = nextSequence.addingReportingOverflow(1)
        guard !overflow else {
            failLocked()
            throw SidecarEventWriterError.sequenceExhausted
        }
        nextSequence = next

        do {
            let body = try encode(FramePayload(
                eventId: "cua-frame:\(requestID):\(sequence)",
                event: FramePayload.Event(
                    type: "frame",
                    frame: FramePayload.Event.Frame(
                        windowId: String(windowID),
                        width: width,
                        height: height,
                        scale: scale,
                        encoding: "jpeg",
                        data: jpeg.base64EncodedString()
                    )
                )
            ))
            try transport.send(fileDescriptor: fileDescriptor, bytes: try frame(body))
        } catch {
            failLocked()
            throw normalizedSendError(error)
        }
    }

    private func failLocked() {
        closeLocked()
        connected = false
        failed = true
    }

    private func closeLocked() {
        guard fileDescriptor >= 0 else { return }
        transport.close(fileDescriptor: fileDescriptor)
        fileDescriptor = -1
    }

    private func normalizedConnectionError(_ error: Error) -> SidecarEventWriterError {
        if let error = error as? SidecarEventWriterError {
            return error
        }
        return .connectionFailed(String(describing: error))
    }

    private func normalizedSendError(_ error: Error) -> SidecarEventWriterError {
        if let error = error as? SidecarEventWriterError {
            return error
        }
        return .sendFailed(String(describing: error))
    }

    private func encode<T: Encodable>(_ value: T) throws -> Data {
        do {
            let encoder = JSONEncoder()
            encoder.outputFormatting = [.sortedKeys, .withoutEscapingSlashes]
            return try encoder.encode(value)
        } catch {
            throw SidecarEventWriterError.encodingFailed(String(describing: error))
        }
    }

    private func frame(_ body: Data) throws -> [UInt8] {
        guard !body.isEmpty else {
            throw SidecarEventWriterError.encodingFailed("empty event body")
        }
        guard body.count <= Self.maxFrameBodyBytes, let length = UInt32(exactly: body.count) else {
            throw SidecarEventWriterError.encodingFailed("event body is too large")
        }
        var framed = Data(capacity: 4 + body.count)
        var bigEndianLength = length.bigEndian
        withUnsafeBytes(of: &bigEndianLength) { framed.append(contentsOf: $0) }
        framed.append(body)
        return Array(framed)
    }
}

private struct HelloPayload: Encodable {
    let instanceId: String
    let pid: Int32
    let protocolFingerprint: String
}

private struct FramePayload: Encodable {
    let eventId: String
    let event: Event

    struct Event: Encodable {
        let type: String
        let frame: Frame

        struct Frame: Encodable {
            let windowId: String
            let width: Int
            let height: Int
            let scale: Double
            let encoding: String
            let data: String
        }
    }
}

private struct ToolProgressPayload: Encodable {
    let eventId: String
    let event: Event

    struct Event: Encodable {
        let type: String
        let progress: Progress

        struct Progress: Encodable {
            let tool: String
            let message: String
            let percent: Double?

            private enum CodingKeys: String, CodingKey {
                case tool
                case message
                case percent
            }

            func encode(to encoder: Encoder) throws {
                var container = encoder.container(keyedBy: CodingKeys.self)
                try container.encode(tool, forKey: .tool)
                try container.encode(message, forKey: .message)
                if let percent {
                    try container.encode(percent, forKey: .percent)
                } else {
                    try container.encodeNil(forKey: .percent)
                }
            }
        }
    }
}

private final class UnixSidecarEventTransport: SidecarEventTransport {
    func connect(socketPath: String) throws -> Int32 {
        let pathBytes = Array(socketPath.utf8)
        guard !pathBytes.contains(0) else {
            throw SidecarEventWriterError.invalidSocketPath
        }

        var address = sockaddr_un()
        let pathCapacity = MemoryLayout.size(ofValue: address.sun_path)
        guard pathBytes.count < pathCapacity else {
            throw SidecarEventWriterError.socketPathTooLong
        }
        guard pathCapacity <= Int(UInt8.max) else {
            throw SidecarEventWriterError.socketPathTooLong
        }

        address.sun_len = UInt8(pathCapacity)
        address.sun_family = sa_family_t(AF_UNIX)
        withUnsafeMutableBytes(of: &address.sun_path) { destination in
            pathBytes.withUnsafeBytes { source in
                if let sourceBase = source.baseAddress, !source.isEmpty {
                    destination.copyMemory(from: UnsafeRawBufferPointer(
                        start: sourceBase,
                        count: source.count
                    ))
                }
            }
            destination[pathBytes.count] = 0
        }

        let descriptor = Darwin.socket(AF_UNIX, SOCK_STREAM, 0)
        guard descriptor >= 0 else {
            throw SidecarEventWriterError.connectionFailed(posixMessage("socket"))
        }

        var noSigPipe: Int32 = 1
        guard setsockopt(
            descriptor,
            SOL_SOCKET,
            SO_NOSIGPIPE,
            &noSigPipe,
            socklen_t(MemoryLayout<Int32>.size)
        ) == 0 else {
            let error = SidecarEventWriterError.connectionFailed(posixMessage("setsockopt"))
            Darwin.close(descriptor)
            throw error
        }

        let result = withUnsafePointer(to: &address) { pointer in
            pointer.withMemoryRebound(to: sockaddr.self, capacity: 1) { sockaddrPointer in
                Darwin.connect(
                    descriptor,
                    sockaddrPointer,
                    socklen_t(MemoryLayout<sockaddr_un>.size)
                )
            }
        }
        guard result == 0 else {
            let error = SidecarEventWriterError.connectionFailed(posixMessage("connect"))
            Darwin.close(descriptor)
            throw error
        }
        return descriptor
    }

    func send(fileDescriptor: Int32, bytes: [UInt8]) throws {
        var offset = 0
        while offset < bytes.count {
            let sent = bytes.withUnsafeBytes { rawBuffer -> Int in
                guard let base = rawBuffer.baseAddress else { return 0 }
                return Darwin.send(
                    fileDescriptor,
                    base.advanced(by: offset),
                    bytes.count - offset,
                    0
                )
            }
            if sent < 0 {
                if errno == EINTR {
                    continue
                }
                throw SidecarEventWriterError.sendFailed(posixMessage("send"))
            }
            if sent == 0 {
                throw SidecarEventWriterError.sendFailed("send returned zero bytes")
            }
            offset += sent
        }
    }

    func close(fileDescriptor: Int32) {
        Darwin.close(fileDescriptor)
    }

    private func posixMessage(_ operation: String) -> String {
        "\(operation): \(String(cString: strerror(errno)))"
    }
}
