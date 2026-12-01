import XCTest
import CoreGraphics
import Carbon.HIToolbox
@testable import CUACore

/// 记录所有投递：断言事件类型、目标 pid，并充当「有没有偷偷走 HID tap」的唯一出口。
final class RecordingEventPoster: CUAEventPosting {
    struct Delivery {
        let pid: pid_t
        let type: CGEventType
        let keyCode: Int64?
    }

    private(set) var deliveries: [Delivery] = []

    func reset() { deliveries.removeAll() }

    var pids: [pid_t] { deliveries.map(\.pid) }
    var types: [CGEventType] { deliveries.map(\.type) }

    func post(_ event: CGEvent, toPid pid: pid_t) throws {
        let keyCode: Int64?
        switch event.type {
        case .keyDown, .keyUp:
            keyCode = event.getIntegerValueField(.keyboardEventKeycode)
        default:
            keyCode = nil
        }
        deliveries.append(Delivery(pid: pid, type: event.type, keyCode: keyCode))
    }
}

/// 记录显式激活。输入路径上它必须永远是空的。
final class RecordingActivator: CUAApplicationActivating {
    private(set) var activatedPids: [pid_t] = []

    @discardableResult
    func activate(pid: pid_t) -> Bool {
        activatedPids.append(pid)
        return true
    }
}

/// 可配置的焦点绑定：成功/失败都记录下来。
final class RecordingFocusBinder: CUAFocusBinding {
    struct Binding {
        let pid: pid_t
        let windowNumber: Int?
    }

    private(set) var bindings: [Binding] = []
    private(set) var elementBindings: [Binding] = []
    var failure: CUAError?
    var elementFailure: CUAError?

    func bindKeyWindow(pid: pid_t, windowNumber: Int?) throws {
        bindings.append(Binding(pid: pid, windowNumber: windowNumber))
        if let failure { throw failure }
    }

    func bindElementFocus(pid: pid_t, windowNumber: Int?, element: AXElement) throws {
        elementBindings.append(Binding(pid: pid, windowNumber: windowNumber))
        if let elementFailure { throw elementFailure }
    }
}

final class BackgroundInputTests: XCTestCase {
    private func makeInput(_ poster: RecordingEventPoster) -> CUAInput {
        CUAInput(poster: poster, accessibilityCheck: {}, delay: { _ in })
    }

    private func makeService(poster: RecordingEventPoster,
                             activator: RecordingActivator,
                             binder: RecordingFocusBinder = RecordingFocusBinder()) -> CUAService {
        CUAService(input: makeInput(poster), focusBinder: binder, activator: activator)
    }

    // MARK: - (a)(b) 坐标点击：投给目标 pid，且不激活

    func testCoordinateClickPostsToTargetPidWithoutActivating() throws {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let service = makeService(poster: poster, activator: activator)

        try service.postClick(
            pid: 4242,
            point: CUAPoint(x: 120, y: 240),
            clickCount: 1,
            button: .left,
            flags: []
        )

        XCTAssertEqual(poster.pids, [4242, 4242, 4242], "鼠标事件只能投递给目标进程")
        XCTAssertEqual(poster.types, [.mouseMoved, .leftMouseDown, .leftMouseUp])
        XCTAssertTrue(activator.activatedPids.isEmpty, "坐标点击不许激活应用/抢前台")
    }

    func testMultiClickAndRightButtonStayOnTargetPid() throws {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let service = makeService(poster: poster, activator: activator)

        try service.postClick(
            pid: 77,
            point: CUAPoint(x: 1, y: 2),
            clickCount: 2,
            button: .right,
            flags: []
        )

        XCTAssertEqual(Set(poster.pids), [77])
        XCTAssertEqual(poster.types.filter { $0 == .rightMouseDown }.count, 2)
        XCTAssertEqual(poster.types.filter { $0 == .rightMouseUp }.count, 2)
        XCTAssertTrue(activator.activatedPids.isEmpty)
    }

    // MARK: - (a)(b) 键盘：先绑进程内焦点，再投给目标 pid

    func testKeyboardPostsToTargetPidAfterBindingKeyWindow() throws {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let binder = RecordingFocusBinder()
        let service = makeService(poster: poster, activator: activator, binder: binder)

        try service.postKey(pid: 5150, key: "super+c", windowNumber: 77)

        XCTAssertEqual(binder.bindings.count, 1)
        XCTAssertEqual(binder.bindings.first?.pid, 5150)
        XCTAssertEqual(binder.bindings.first?.windowNumber, 77)
        XCTAssertEqual(poster.pids, [5150, 5150])
        XCTAssertEqual(poster.types, [.keyDown, .keyUp])
        XCTAssertEqual(poster.deliveries.first?.keyCode, Int64(kVK_ANSI_C))
        XCTAssertTrue(activator.activatedPids.isEmpty, "键盘输入不许激活应用/抢前台")
    }

    func testTypeTextPostsToTargetPid() throws {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let binder = RecordingFocusBinder()
        let service = makeService(poster: poster, activator: activator, binder: binder)

        try service.postType(pid: 9001, text: "hi", windowNumber: 5)

        XCTAssertEqual(binder.bindings.first?.windowNumber, 5)
        XCTAssertEqual(Set(poster.pids), [9001])
        XCTAssertEqual(poster.types, [.keyDown, .keyUp])
        XCTAssertTrue(activator.activatedPids.isEmpty)
    }

    // MARK: - (b) 拖拽 / 滚轮同样只投给目标 pid

    func testDragAndScrollPostToTargetPid() throws {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let service = makeService(poster: poster, activator: activator)

        try service.postDrag(
            pid: 31337,
            from: CUAPoint(x: 10, y: 10),
            to: CUAPoint(x: 50, y: 60),
            flags: []
        )
        XCTAssertEqual(Set(poster.pids), [31337])
        XCTAssertTrue(poster.types.contains(.leftMouseDown))
        XCTAssertTrue(poster.types.contains(.leftMouseDragged))
        XCTAssertEqual(poster.types.last, .leftMouseUp)
        XCTAssertTrue(activator.activatedPids.isEmpty, "拖拽不许激活应用/抢前台")

        poster.reset()
        try service.postScroll(pid: 31337, at: CUAPoint(x: 20, y: 20), direction: "down", pages: 1)
        XCTAssertEqual(Set(poster.pids), [31337])
        XCTAssertEqual(poster.types.last, .scrollWheel)
        XCTAssertTrue(activator.activatedPids.isEmpty, "滚轮不许激活应用/抢前台")
    }

    // MARK: - (c) 无法建立进程内 key window：失败关闭，不退化成抢前台

    func testKeyboardFailsClosedWhenKeyWindowCannotBeBound() {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let binder = RecordingFocusBinder()
        binder.failure = CUAError.inputFocusUnavailable("目标窗口拒绝成为 key window")
        let service = makeService(poster: poster, activator: activator, binder: binder)

        XCTAssertThrowsError(try service.postKey(pid: 4242, key: "a", windowNumber: 12)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INPUT_FOCUS_UNAVAILABLE")
        }
        XCTAssertTrue(poster.deliveries.isEmpty, "焦点建立失败时不许投递键盘事件")
        XCTAssertTrue(activator.activatedPids.isEmpty, "失败关闭，不许退化成激活应用/抢前台")
        XCTAssertEqual(binder.bindings.first?.pid, 4242)
    }

    func testTypeFailsClosedWhenKeyWindowCannotBeBound() {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let binder = RecordingFocusBinder()
        binder.failure = CUAError.inputFocusUnavailable("没有 key window")
        let service = makeService(poster: poster, activator: activator, binder: binder)

        XCTAssertThrowsError(try service.postType(pid: 4242, text: "x", windowNumber: nil)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INPUT_FOCUS_UNAVAILABLE")
        }
        XCTAssertTrue(poster.deliveries.isEmpty)
        XCTAssertTrue(activator.activatedPids.isEmpty)
    }

    func testInvalidPidIsRejectedBeforeFocusOrPosting() {
        let poster = RecordingEventPoster()
        let activator = RecordingActivator()
        let binder = RecordingFocusBinder()
        let service = makeService(poster: poster, activator: activator, binder: binder)

        XCTAssertThrowsError(try service.requireKeyWindow(pid: 0, windowNumber: 1)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INPUT_FOCUS_UNAVAILABLE")
        }
        XCTAssertTrue(binder.bindings.isEmpty)
        XCTAssertTrue(poster.deliveries.isEmpty)
        XCTAssertTrue(activator.activatedPids.isEmpty)
    }

    // MARK: - 兜底释放也回到原来的目标进程

    func testReleaseAllPostsKeyUpToHeldPid() throws {
        let poster = RecordingEventPoster()
        let input = makeInput(poster)
        try input.keyDown("a", pid: 777)
        input.releaseAll()

        XCTAssertEqual(poster.types, [.keyDown, .keyUp])
        XCTAssertEqual(Set(poster.pids), [777])
    }

    // MARK: - 生产投递器不会接受非法目标

    func testProductionPosterRejectsInvalidPid() throws {
        let poster = CUAPostToProcessEvents()
        let event = try XCTUnwrap(CGEvent(keyboardEventSource: nil, virtualKey: CGKeyCode(kVK_ANSI_A), keyDown: true))
        XCTAssertThrowsError(try poster.post(event, toPid: 0)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INVALID_ARGUMENT")
        }
    }
}

// MARK: - 键盘前台闸门

/// 前台判定的测试替身：只由测试驱动，不碰真实窗口服务器。
final class StubFrontmostProbe: CUAFrontmostProbing {
    var pid: pid_t?

    init(pid: pid_t?) { self.pid = pid }

    func frontmostPID() -> pid_t? { pid }
}

/// 激活替身：记录调用，并可模拟「激活后目标真的到了前台/没到前台」。
final class ProbeActivatingStub: CUAApplicationActivating {
    let probe: StubFrontmostProbe
    var succeeds = true
    private(set) var activatedPids: [pid_t] = []

    init(probe: StubFrontmostProbe) { self.probe = probe }

    @discardableResult
    func activate(pid: pid_t) -> Bool {
        activatedPids.append(pid)
        if succeeds { probe.pid = pid }
        return succeeds
    }
}

final class KeyboardForegroundGateTests: XCTestCase {
    func testRejectsKeyboardWhenTargetIsNotFrontAndAutoActivateIsOff() {
        let probe = StubFrontmostProbe(pid: 999)
        let activator = ProbeActivatingStub(probe: probe)
        let service = CUAService(
            activator: activator,
            frontmostProbe: probe,
            autoActivateKeyboardTarget: false
        )

        XCTAssertThrowsError(try service.ensureKeyboardTarget(pid: 42, appName: "Notes")) { error in
            XCTAssertEqual((error as? CUAError)?.code, "WINDOW_NOT_FRONT")
        }
        XCTAssertTrue(activator.activatedPids.isEmpty, "关闭自动激活时不得偷偷切前台")
    }

    func testActivatesThroughTheSingleActivationChannel() throws {
        let probe = StubFrontmostProbe(pid: 999)
        let activator = ProbeActivatingStub(probe: probe)
        let service = CUAService(
            activator: activator,
            frontmostProbe: probe,
            autoActivateKeyboardTarget: true
        )

        try service.ensureKeyboardTarget(pid: 42, appName: "Notes")
        XCTAssertEqual(activator.activatedPids, [42])
        XCTAssertEqual(probe.pid, 42)
    }

    func testFailsClosedWhenActivationCannotBringTargetToFront() {
        let probe = StubFrontmostProbe(pid: 999)
        let activator = ProbeActivatingStub(probe: probe)
        activator.succeeds = false
        let service = CUAService(
            activator: activator,
            frontmostProbe: probe,
            autoActivateKeyboardTarget: true
        )

        XCTAssertThrowsError(try service.ensureKeyboardTarget(pid: 42, appName: "Notes")) { error in
            XCTAssertEqual((error as? CUAError)?.code, "WINDOW_NOT_FRONT")
        }
        XCTAssertEqual(activator.activatedPids, [42])
    }

    func testInvalidPidFailsAsWindowNotFound() {
        let service = CUAService(autoActivateKeyboardTarget: false)
        XCTAssertThrowsError(try service.ensureKeyboardTarget(pid: 0, appName: "Notes")) { error in
            XCTAssertEqual((error as? CUAError)?.code, "WINDOW_NOT_FOUND")
        }
    }
}
