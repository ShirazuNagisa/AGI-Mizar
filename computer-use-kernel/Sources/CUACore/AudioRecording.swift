import Foundation
import AVFoundation
import CoreAudio
import CoreMedia
import ScreenCaptureKit

/// 音频采集实际走的通道。动作结果里原样返回，模型/审计才能解释录到了什么。
public enum CUAAudioSource: String {
    case system
    case microphone
}

/// 一次录制结束后的可观测结果。`durationMs` 按真正写进 WAV 的帧数换算，
/// 不是墙钟时间——自动停止时两者可能差一个采集缓冲。
public struct CUAAudioResult {
    public let fileURL: URL
    public let durationMs: Int
    public let sampleRate: Int
    public let channels: Int
    public let source: CUAAudioSource

    public var fileURLString: String { fileURL.absoluteString }
    public var present: Bool { FileManager.default.fileExists(atPath: fileURL.path) }
}

/// 一个已经打开的音频采集通道。`start` 失败必须自己清理已创建的文件/资源；
/// `stop` 只负责冲刷并关闭，不再抛错（自动停止路径也复用它）。
public protocol CUAAudioCapture: AnyObject {
    var source: CUAAudioSource { get }
    var sampleRate: Int { get }
    var channels: Int { get }
    func start(fileURL: URL) throws
    func stop() -> CUAAudioCaptureSummary
}

public struct CUAAudioCaptureSummary {
    public let durationMs: Int
    public let sampleRate: Int
    public let channels: Int
}

/// 采集通道工厂：先试系统声音（ScreenCaptureKit），拿不到再退回默认输入设备。
/// 测试注入假实现，生产走 [`CUAAudioCaptures.startBestAvailable`]。
public typealias CUAAudioCaptureFactory = (URL) throws -> CUAAudioCapture

public enum CUAAudioCaptures {
    /// 系统声音优先，失败才换默认输入设备。两个都失败时把两条失败原因一起报，
    /// 免得用户只看到"麦克风不可用"却不知道屏幕录制权限才是根因。
    public static func startBestAvailable(fileURL: URL) throws -> CUAAudioCapture {
        var systemFailure: Error?
        do {
            let capture = CUASystemAudioCapture()
            try capture.start(fileURL: fileURL)
            return capture
        } catch {
            systemFailure = error
        }
        do {
            let capture = CUAMicrophoneCapture()
            try capture.start(fileURL: fileURL)
            return capture
        } catch {
            let systemText = systemFailure.map { String(describing: $0) } ?? "unknown"
            throw CUAError(
                "PERMISSION_DENIED",
                "无法采集系统声音或麦克风（系统声音：\(systemText)；麦克风：\(error)）",
                hint: "在「系统设置 → 隐私与安全性」里给 AGI Mizar 勾选「屏幕录制」或「麦克风」后重试"
            )
        }
    }
}

// MARK: - WAV 落盘

/// 极简 16-bit PCM WAV 写入器。不依赖 AVAssetWriter：采集线程递过来的
/// AudioBufferList / AVAudioPCMBuffer 直接转 Int16 交错写盘，停止时回填头部。
final class CUAAudioFileWriter {
    let sampleRate: Int
    let channels: Int

    private let url: URL
    private let lock = NSLock()
    private var handle: FileHandle?
    private var dataBytes = 0
    private var frames = 0

    init(url: URL, sampleRate: Int, channels: Int) throws {
        guard sampleRate > 0, channels > 0, channels <= 8 else {
            throw CUAError.invalidArgument("音频采样率/声道数非法（sampleRate=\(sampleRate), channels=\(channels)）")
        }
        self.url = url
        self.sampleRate = sampleRate
        self.channels = channels
        FileManager.default.createFile(atPath: url.path, contents: nil)
        let handle = try FileHandle(forWritingTo: url)
        try handle.write(contentsOf: Self.header(sampleRate: sampleRate, channels: channels, dataBytes: 0))
        self.handle = handle
    }

    /// 写一个 ScreenCaptureKit 音频采样。缓冲可能是交错或非交错、Float32 或 Int16。
    func append(_ sampleBuffer: CMSampleBuffer) {
        guard CMSampleBufferIsValid(sampleBuffer),
              let description = CMSampleBufferGetFormatDescription(sampleBuffer),
              let asbdPointer = CMAudioFormatDescriptionGetStreamBasicDescription(description) else {
            return
        }
        let asbd = asbdPointer.pointee
        let framesInBuffer = CMSampleBufferGetNumSamples(sampleBuffer)
        let bufferChannels = Int(asbd.mChannelsPerFrame)
        guard framesInBuffer > 0, bufferChannels > 0 else { return }

        let listSize = MemoryLayout<AudioBufferList>.size
            + max(0, bufferChannels - 1) * MemoryLayout<AudioBuffer>.size
        let raw = UnsafeMutableRawPointer.allocate(
            byteCount: listSize,
            alignment: MemoryLayout<AudioBufferList>.alignment
        )
        defer { raw.deallocate() }
        let list = raw.bindMemory(to: AudioBufferList.self, capacity: 1)
        var blockBuffer: CMBlockBuffer?
        let status = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sampleBuffer,
            bufferListSizeNeededOut: nil,
            bufferListOut: list,
            bufferListSize: listSize,
            blockBufferAllocator: nil,
            blockBufferMemoryAllocator: nil,
            flags: UInt32(kCMSampleBufferFlag_AudioBufferList_Assure16ByteAlignment),
            blockBufferOut: &blockBuffer
        )
        guard status == noErr else { return }

        let buffers = UnsafeMutableAudioBufferListPointer(list)
        let isFloat = asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0
        let bits = Int(asbd.mBitsPerChannel)

        var samples = [Int16]()
        samples.reserveCapacity(framesInBuffer * self.channels)
        if isFloat && bits == 32 {
            if buffers.count >= bufferChannels {
                // 非交错：每个 AudioBuffer 一个声道。
                for frame in 0..<framesInBuffer {
                    for channel in 0..<min(bufferChannels, buffers.count) {
                        guard let data = buffers[channel].mData?.assumingMemoryBound(to: Float.self) else {
                            samples.append(0)
                            continue
                        }
                        samples.append(Self.int16(data[frame]))
                    }
                }
            } else if let data = buffers.first?.mData?.assumingMemoryBound(to: Float.self) {
                // 交错：一个 AudioBuffer 里是 frame-major 的 N 声道。
                for frame in 0..<framesInBuffer {
                    for channel in 0..<bufferChannels {
                        samples.append(Self.int16(data[frame * bufferChannels + channel]))
                    }
                }
            }
        } else if !isFloat && bits == 16 {
            if buffers.count >= bufferChannels {
                for frame in 0..<framesInBuffer {
                    for channel in 0..<min(bufferChannels, buffers.count) {
                        guard let data = buffers[channel].mData?.assumingMemoryBound(to: Int16.self) else {
                            samples.append(0)
                            continue
                        }
                        samples.append(data[frame])
                    }
                }
            } else if let data = buffers.first?.mData?.assumingMemoryBound(to: Int16.self) {
                for frame in 0..<framesInBuffer {
                    for channel in 0..<bufferChannels {
                        samples.append(data[frame * bufferChannels + channel])
                    }
                }
            }
        }
        guard !samples.isEmpty else { return }
        var data = Data(capacity: samples.count * 2)
        for sample in samples {
            withUnsafeBytes(of: sample.littleEndian) { data.append(contentsOf: $0) }
        }
        appendRaw(data, frameCount: framesInBuffer)
    }

    /// 写一个 AVAudioEngine 输入缓冲。只支持本机默认输入格式里最常见的 Float32/Int16。
    func append(_ buffer: AVAudioPCMBuffer) {
        let framesInBuffer = Int(buffer.frameLength)
        let bufferChannels = Int(buffer.format.channelCount)
        guard framesInBuffer > 0, bufferChannels > 0 else { return }

        var samples = [Int16]()
        samples.reserveCapacity(framesInBuffer * bufferChannels)
        if let floatData = buffer.floatChannelData {
            if buffer.format.isInterleaved {
                let stride = bufferChannels
                for frame in 0..<framesInBuffer {
                    for channel in 0..<bufferChannels {
                        samples.append(Self.int16(floatData[0][frame * stride + channel]))
                    }
                }
            } else {
                for frame in 0..<framesInBuffer {
                    for channel in 0..<min(bufferChannels, Int(buffer.format.channelCount)) {
                        samples.append(Self.int16(floatData[channel][frame]))
                    }
                }
            }
        } else if let int16Data = buffer.int16ChannelData {
            if buffer.format.isInterleaved {
                let stride = bufferChannels
                for frame in 0..<framesInBuffer {
                    for channel in 0..<bufferChannels {
                        samples.append(int16Data[0][frame * stride + channel])
                    }
                }
            } else {
                for frame in 0..<framesInBuffer {
                    for channel in 0..<bufferChannels {
                        samples.append(int16Data[channel][frame])
                    }
                }
            }
        }
        guard !samples.isEmpty else { return }
        var data = Data(capacity: samples.count * 2)
        for sample in samples {
            withUnsafeBytes(of: sample.littleEndian) { data.append(contentsOf: $0) }
        }
        appendRaw(data, frameCount: framesInBuffer)
    }

    /// 冲刷并回填 WAV 头；返回按帧数换算的时长。
    func finish() -> CUAAudioCaptureSummary {
        lock.lock()
        defer { lock.unlock() }
        guard let handle else {
            return CUAAudioCaptureSummary(durationMs: 0, sampleRate: sampleRate, channels: channels)
        }
        let byteCount = UInt32(min(dataBytes, Int(UInt32.max) - 64))
        try? handle.seek(toOffset: 0)
        try? handle.write(contentsOf: Self.header(
            sampleRate: sampleRate,
            channels: channels,
            dataBytes: Int(byteCount)
        ))
        try? handle.close()
        self.handle = nil
        let durationMs = sampleRate > 0 ? Int((Double(frames) / Double(sampleRate)) * 1000) : 0
        return CUAAudioCaptureSummary(durationMs: durationMs, sampleRate: sampleRate, channels: channels)
    }

    /// 失败路径：关文件并删除半成品，避免留下 44 字节的空 WAV。
    func discard() {
        lock.lock()
        defer { lock.unlock() }
        try? handle?.close()
        handle = nil
        try? FileManager.default.removeItem(at: url)
    }

    private func appendRaw(_ data: Data, frameCount: Int) {
        lock.lock()
        defer { lock.unlock() }
        guard let handle else { return }
        do {
            try handle.write(contentsOf: data)
            dataBytes += data.count
            frames += frameCount
        } catch {
            // 写盘失败只能丢这一块；stop 会按已写帧数报告真实时长。
        }
    }

    private static func int16(_ sample: Float) -> Int16 {
        let clamped = max(-1, min(1, sample))
        return Int16(clamped * Float(Int16.max))
    }

    private static func header(sampleRate: Int, channels: Int, dataBytes: Int) -> Data {
        var data = Data()
        func appendASCII(_ text: String) { data.append(contentsOf: Array(text.utf8)) }
        func appendUInt32(_ value: UInt32) {
            withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) }
        }
        func appendUInt16(_ value: UInt16) {
            withUnsafeBytes(of: value.littleEndian) { data.append(contentsOf: $0) }
        }

        let blockAlign = UInt16(max(1, channels) * 2)
        let byteRate = UInt32(max(1, sampleRate) * Int(blockAlign))
        appendASCII("RIFF")
        appendUInt32(UInt32(36 + dataBytes))
        appendASCII("WAVE")
        appendASCII("fmt ")
        appendUInt32(16)
        appendUInt16(1) // PCM
        appendUInt16(UInt16(max(1, channels)))
        appendUInt32(UInt32(max(1, sampleRate)))
        appendUInt32(byteRate)
        appendUInt16(blockAlign)
        appendUInt16(16)
        appendASCII("data")
        appendUInt32(UInt32(dataBytes))
        return data
    }
}

// MARK: - 系统声音（ScreenCaptureKit）

/// `SCStream.capturesAudio` 的系统声音采集。需要「屏幕录制」权限——这也是
/// 系统音频在 macOS 上唯一的授权入口。
final class CUASystemAudioCapture: NSObject, SCStreamOutput, CUAAudioCapture {
    let source: CUAAudioSource = .system
    let sampleRate = 48_000
    let channels = 2

    private let queue = DispatchQueue(label: "me.shirazu.agimizar.cua.system-audio")
    private var stream: SCStream?
    private var writer: CUAAudioFileWriter?
    private let lock = NSLock()

    func start(fileURL: URL) throws {
        try CUAPermissions.requireScreenRecording()
        let content = try Self.shareableContent()
        guard let display = content.displays.first else {
            throw CUAError.captureFailed("系统声音采集找不到可用显示器")
        }
        let writer = try CUAAudioFileWriter(url: fileURL, sampleRate: sampleRate, channels: channels)
        let filter = SCContentFilter(display: display, excludingWindows: [])
        let configuration = SCStreamConfiguration()
        // 只要音频：把视频面压到最小，避免为采集声音额外编码整屏。
        configuration.width = 16
        configuration.height = 16
        configuration.showsCursor = false
        configuration.capturesAudio = true
        configuration.excludesCurrentProcessAudio = true
        configuration.sampleRate = sampleRate
        configuration.channelCount = channels

        let stream = SCStream(filter: filter, configuration: configuration, delegate: nil)
        do {
            try stream.addStreamOutput(self, type: .audio, sampleHandlerQueue: queue)
            try Self.start(stream)
        } catch {
            writer.discard()
            throw CUAError.captureFailed("系统声音采集启动失败：\(error.localizedDescription)")
        }
        self.stream = stream
        self.writer = writer
    }

    func stop() -> CUAAudioCaptureSummary {
        lock.lock()
        let stream = self.stream
        let writer = self.writer
        self.stream = nil
        self.writer = nil
        lock.unlock()
        if let stream {
            queue.sync { Self.stop(stream) }
        }
        return writer?.finish() ?? CUAAudioCaptureSummary(durationMs: 0, sampleRate: sampleRate, channels: channels)
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sampleBuffer: CMSampleBuffer,
                of outputType: SCStreamOutputType) {
        guard outputType == .audio else { return }
        lock.lock()
        let writer = self.writer
        lock.unlock()
        writer?.append(sampleBuffer)
    }

    private static func shareableContent() throws -> SCShareableContent {
        var result: Result<SCShareableContent, Error>?
        let semaphore = DispatchSemaphore(value: 0)
        let task = Task.detached {
            do {
                result = .success(try await SCShareableContent.excludingDesktopWindows(
                    false,
                    onScreenWindowsOnly: false
                ))
            } catch {
                result = .failure(error)
            }
            semaphore.signal()
        }
        if semaphore.wait(timeout: .now() + 5) == .timedOut {
            task.cancel()
            throw CUAError.timeout("枚举系统声音采集目标")
        }
        switch result {
        case .success(let content): return content
        case .failure(let error): throw CUAError.captureFailed("SCK 枚举：\(error.localizedDescription)")
        case nil: throw CUAError.timeout("枚举系统声音采集目标")
        }
    }

    private static func start(_ stream: SCStream) throws {
        let semaphore = DispatchSemaphore(value: 0)
        var failure: Error?
        stream.startCapture { error in
            failure = error
            semaphore.signal()
        }
        if semaphore.wait(timeout: .now() + 5) == .timedOut {
            throw CUAError.timeout("启动系统声音采集")
        }
        if let failure { throw failure }
    }

    private static func stop(_ stream: SCStream) {
        let semaphore = DispatchSemaphore(value: 0)
        stream.stopCapture { _ in semaphore.signal() }
        _ = semaphore.wait(timeout: .now() + 5)
    }
}

// MARK: - 麦克风（AVAudioEngine）

/// 默认输入设备回退。不主动调 `AVCaptureDevice.requestAccess`：宿主 Info.plist
/// 没有麦克风用途说明时该调用会让进程退出；这里只尝试启动引擎，失败就按
/// PERMISSION_DENIED 返回，由用户去系统设置授权。
final class CUAMicrophoneCapture: CUAAudioCapture {
    let source: CUAAudioSource = .microphone
    private(set) var sampleRate = 44_100
    private(set) var channels = 1

    private let engine = AVAudioEngine()
    private var writer: CUAAudioFileWriter?

    func start(fileURL: URL) throws {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized, .notDetermined:
            break
        case .denied, .restricted:
            throw CUAError.permissionMissing("麦克风（Microphone）")
        @unknown default:
            throw CUAError.permissionMissing("麦克风（Microphone）")
        }

        let input = engine.inputNode
        let format = input.outputFormat(forBus: 0)
        guard format.sampleRate > 0, format.channelCount > 0 else {
            throw CUAError.permissionMissing("麦克风（没有可用输入设备）")
        }
        sampleRate = Int(format.sampleRate.rounded())
        channels = Int(format.channelCount)
        let writer = try CUAAudioFileWriter(url: fileURL, sampleRate: sampleRate, channels: channels)
        input.installTap(onBus: 0, bufferSize: 4_096, format: format) { [writer] buffer, _ in
            writer.append(buffer)
        }
        do {
            engine.prepare()
            try engine.start()
        } catch {
            input.removeTap(onBus: 0)
            writer.discard()
            throw CUAError.permissionMissing("麦克风（\(error.localizedDescription)）")
        }
        self.writer = writer
    }

    func stop() -> CUAAudioCaptureSummary {
        engine.inputNode.removeTap(onBus: 0)
        engine.stop()
        return writer?.finish()
            ?? CUAAudioCaptureSummary(durationMs: 0, sampleRate: sampleRate, channels: channels)
    }
}
