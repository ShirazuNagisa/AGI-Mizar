import AVFoundation
import XCTest
@testable import CUACore

/// 假采集通道：不碰 TCC/硬件，只验证 CUAService 的生命周期与工具契约。
private final class FakeAudioCapture: CUAAudioCapture {
    let source: CUAAudioSource
    let sampleRate = 48_000
    let channels = 2
    private(set) var started = false
    private(set) var stopped = false
    private let summaryDurationMs: Int

    init(source: CUAAudioSource = .system, durationMs: Int = 1_234) {
        self.source = source
        self.summaryDurationMs = durationMs
    }

    func start(fileURL: URL) throws {
        FileManager.default.createFile(atPath: fileURL.path, contents: Data())
        started = true
    }

    func stop() -> CUAAudioCaptureSummary {
        stopped = true
        return CUAAudioCaptureSummary(
            durationMs: summaryDurationMs,
            sampleRate: sampleRate,
            channels: channels
        )
    }
}

final class AudioRecordingTests: XCTestCase {
    private var directory: URL!
    private var capture: FakeAudioCapture!

    override func setUpWithError() throws {
        directory = FileManager.default.temporaryDirectory
            .appendingPathComponent("cua-audio-\(UUID().uuidString)", isDirectory: true)
        try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)
        capture = FakeAudioCapture()
    }

    override func tearDownWithError() throws {
        if let directory { try? FileManager.default.removeItem(at: directory) }
    }

    private func makeKernel() -> CUAService {
        let fake = capture!
        return CUAService(
            audioDirectory: directory.path,
            audioCaptureFactory: { _ in fake }
        )
    }

    private func tool(_ name: String) -> ToolDefinition {
        ToolRegistry.all().first { $0.name == name }!
    }

    func test_start_stop_lifecycle_writes_a_contract_shaped_result() throws {
        let kernel = makeKernel()
        let start = try tool("start_audio_recording").handler(kernel, [:])
        XCTAssertEqual(start.structured?["started"]?.boolValue, true)
        XCTAssertEqual(start.structured?["maxDurationMs"]?.intValue, 60_000)
        XCTAssertEqual(start.structured?["source"]?.stringValue, "system")
        XCTAssertTrue(capture.started, "capture=\(ObjectIdentifier(capture!)) started=\(capture.started)")

        let stop = try tool("stop_audio_recording").handler(kernel, [:])
        XCTAssertEqual(stop.structured?["present"]?.boolValue, true)
        XCTAssertEqual(stop.structured?["durationMs"]?.intValue, 1_234)
        XCTAssertEqual(stop.structured?["sampleRate"]?.intValue, 48_000)
        XCTAssertEqual(stop.structured?["channels"]?.intValue, 2)
        XCTAssertEqual(stop.structured?["source"]?.stringValue, "system")
        guard let fileUrl = stop.structured?["fileUrl"]?.stringValue else {
            return XCTFail("fileUrl must be a string")
        }
        XCTAssertTrue(fileUrl.hasPrefix("file://"))
        XCTAssertTrue(fileUrl.hasSuffix(".wav"))
        XCTAssertTrue(capture.stopped, "capture=\(ObjectIdentifier(capture!)) stopped=\(capture.stopped) started=\(capture.started)")
    }

    func test_start_twice_is_invalid_argument() throws {
        let kernel = makeKernel()
        _ = try kernel.startAudioRecording(maxDurationMs: 1_000)
        defer { _ = try? kernel.stopAudioRecording() }
        XCTAssertThrowsError(try kernel.startAudioRecording(maxDurationMs: 1_000)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INVALID_ARGUMENT")
        }
    }

    func test_oversized_max_duration_is_invalid_argument() {
        let kernel = makeKernel()
        XCTAssertThrowsError(try kernel.startAudioRecording(maxDurationMs: 300_001)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INVALID_ARGUMENT")
        }
        XCTAssertThrowsError(try kernel.startAudioRecording(maxDurationMs: 0)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INVALID_ARGUMENT")
        }
        XCTAssertFalse(capture.started)
    }

    func test_stop_without_start_is_invalid_argument() {
        let kernel = makeKernel()
        XCTAssertThrowsError(try kernel.stopAudioRecording()) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INVALID_ARGUMENT")
        }
    }

    func test_auto_stop_returns_the_recorded_file_to_a_late_stop() throws {
        let kernel = makeKernel()
        _ = try kernel.startAudioRecording(maxDurationMs: 30)
        let deadline = Date().addingTimeInterval(2)
        while Date() < deadline && !capture.stopped {
            usleep(20_000)
        }
        XCTAssertTrue(capture.stopped, "maxDuration must stop the capture without an explicit stop: capture=\(ObjectIdentifier(capture!)) started=\(capture.started)")

        let lateStop = try kernel.stopAudioRecording()
        XCTAssertEqual(lateStop.durationMs, 1_234)
        XCTAssertTrue(lateStop.present)
        XCTAssertEqual(lateStop.source, .system)
        // 结果只交付一次：再 stop 就没有可返回的录制了。
        XCTAssertThrowsError(try kernel.stopAudioRecording()) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INVALID_ARGUMENT")
        }
    }

    func test_microphone_fallback_is_reported_in_the_result() throws {
        let mic = FakeAudioCapture(source: .microphone)
        let kernel = CUAService(
            audioDirectory: directory.path,
            audioCaptureFactory: { _ in mic }
        )
        let start = try tool("start_audio_recording").handler(kernel, ["max_duration_ms": .number(2_000)])
        XCTAssertEqual(start.structured?["maxDurationMs"]?.intValue, 2_000)
        XCTAssertEqual(start.structured?["source"]?.stringValue, "microphone")
        let stop = try tool("stop_audio_recording").handler(kernel, [:])
        XCTAssertEqual(stop.structured?["source"]?.stringValue, "microphone")
    }

    /// 真机通道（需要屏幕录制权限）。默认跳过，避免 CI/无 TCC 环境抖动：
    /// `CUA_AUDIO_LIVE=1 swift test --filter test_live_system_audio_capture`
    func test_live_system_audio_capture() throws {
        guard ProcessInfo.processInfo.environment["CUA_AUDIO_LIVE"] == "1" else {
            throw XCTSkip("set CUA_AUDIO_LIVE=1 to exercise the real capture path")
        }
        let kernel = CUAService()
        let started = try kernel.startAudioRecording(maxDurationMs: 5_000)
        XCTAssertEqual(started.source, .system, "screen recording is granted, so system audio must win")
        Thread.sleep(forTimeInterval: 0.8)
        let result = try kernel.stopAudioRecording()
        XCTAssertTrue(result.present, "WAV must exist at \(result.fileURL.path)")
        XCTAssertEqual(result.source, .system)
        XCTAssertEqual(result.sampleRate, 48_000)
        XCTAssertEqual(result.channels, 2)
        XCTAssertGreaterThan(result.durationMs, 0)
        try? FileManager.default.removeItem(at: result.fileURL)
    }

    func test_wav_writer_writes_a_readable_pcm_header() throws {
        let url = directory.appendingPathComponent("probe.wav")
        let writer = try CUAAudioFileWriter(url: url, sampleRate: 48_000, channels: 2)
        let format = AVAudioFormat(standardFormatWithSampleRate: 48_000, channels: 2)!
        let buffer = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 480)!
        buffer.frameLength = 480
        for channel in 0..<2 {
            for frame in 0..<480 {
                buffer.floatChannelData![channel][frame] = 0.5
            }
        }
        writer.append(buffer)
        let summary = writer.finish()
        XCTAssertEqual(summary.durationMs, 10)
        XCTAssertEqual(summary.channels, 2)
        XCTAssertEqual(summary.sampleRate, 48_000)

        let data = try Data(contentsOf: url)
        XCTAssertEqual(data.count, 44 + 480 * 2 * 2)
        XCTAssertEqual(String(data: data[0..<4], encoding: .ascii), "RIFF")
        XCTAssertEqual(String(data: data[8..<12], encoding: .ascii), "WAVE")
        func uint16(_ offset: Int) -> UInt16 {
            data[offset..<offset + 2].withUnsafeBytes { $0.load(as: UInt16.self) }
        }
        func uint32(_ offset: Int) -> UInt32 {
            data[offset..<offset + 4].withUnsafeBytes { $0.load(as: UInt32.self) }
        }
        XCTAssertEqual(uint16(20), 1, "PCM format")
        XCTAssertEqual(uint16(22), 2, "stereo")
        XCTAssertEqual(uint32(24), 48_000)
        XCTAssertEqual(uint32(40), UInt32(480 * 2 * 2), "data chunk size")
    }
}
