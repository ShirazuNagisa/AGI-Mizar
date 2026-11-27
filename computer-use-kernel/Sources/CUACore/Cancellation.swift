import Foundation
import Dispatch
import Darwin

public typealias CUACheckpoint = () throws -> Void

/// Process-local cancellation state. SIGUSR1 only flips this state through a
/// DispatchSource; it never performs AX/CGEvent work in signal context.
public final class CUACancellationController {
    private let lock = NSLock()
    private var cancelled = false
    private var generation: UInt64 = 0
    private var signalSource: DispatchSourceSignal?
    private var installedSignal: Int32?

    public init() {}

    public var isCancelled: Bool {
        lock.lock()
        defer { lock.unlock() }
        return cancelled
    }

    @discardableResult
    public func request() -> UInt64 {
        lock.lock()
        defer { lock.unlock() }
        if !cancelled {
            cancelled = true
            generation &+= 1
        }
        return generation
    }

    /// This is only called after the broker has drained the in-flight call and
    /// completed `cua_stop` cleanup. It intentionally does not reset generation.
    public func reset() {
        lock.lock()
        cancelled = false
        lock.unlock()
    }

    public func checkpoint(_ operation: String) throws {
        if isCancelled {
            throw CUAError.cancelled(operation)
        }
    }

    public func installSignalHandler(_ signalNumber: Int32 = SIGUSR1) {
        guard installedSignal == nil else { return }
        installedSignal = signalNumber
        signal(signalNumber, SIG_IGN)

        let source = DispatchSource.makeSignalSource(signal: signalNumber, queue: .global(qos: .userInitiated))
        source.setEventHandler { [weak self] in
            _ = self?.request()
        }
        source.resume()
        signalSource = source
    }

    deinit {
        signalSource?.cancel()
    }
}
