import XCTest
import ApplicationServices
@testable import CUACore

/// 焦点绑定 / 输入自校验的纯逻辑与失败关闭路径。
final class InputFocusTests: XCTestCase {

    private func node(index: Int, role: String, frame: CUARect?, focused: Bool = false,
                      secure: Bool = false, element: AXElement = AXElement.systemWide()) -> AXNodeSnapshot {
        AXNodeSnapshot(
            index: index, role: role, value: nil, isSecure: secure, frame: frame,
            focused: focused, element: element
        )
    }

    private func snapshot(_ nodes: [AXNodeSnapshot]) -> AXSnapshot {
        AXSnapshot(
            appName: "Test", bundleID: nil, pid: 1, windowTitle: nil, windowFrame: nil,
            windowNumber: nil, scale: 2, nodes: nodes
        )
    }

    // MARK: - 可编辑角色

    func testEditableRolesIncludeTextInputsOnly() {
        for role in ["AXTextField", "AXTextArea", "AXSearchField", "AXComboBox"] {
            XCTAssertTrue(CUAInputRole.isEditable(role), role)
        }
        for role in ["AXButton", "AXWindow", "AXStaticText", "AXRow", "AXUnknown"] {
            XCTAssertFalse(CUAInputRole.isEditable(role), role)
        }
    }

    // MARK: - 目标解析

    func testBestEditableNodePicksLargestTextArea() {
        let smallField = node(index: 1, role: "AXTextField", frame: CUARect(x: 0, y: 0, width: 80, height: 20))
        let area = node(index: 2, role: "AXTextArea", frame: CUARect(x: 0, y: 40, width: 600, height: 300))
        let button = node(index: 3, role: "AXButton", frame: CUARect(x: 0, y: 0, width: 900, height: 900))
        let secureField = node(index: 4, role: "AXTextField", frame: CUARect(x: 0, y: 0, width: 900, height: 300), secure: true)
        let resolved = CUAInputTargetResolver.bestEditableNode(
            in: snapshot([smallField, button, area, secureField])
        )
        XCTAssertEqual(resolved?.index, 2, "应选面积最大的非 secure 可编辑元素")
    }

    func testBestEditableNodeIgnoresNonEditableOnly() {
        let button = node(index: 1, role: "AXButton", frame: CUARect(x: 0, y: 0, width: 100, height: 100))
        XCTAssertNil(CUAInputTargetResolver.bestEditableNode(in: snapshot([button])))
    }

    func testResolveRejectsSecureFocusedNode() {
        let secureNode = node(index: 1, role: "AXTextField", frame: CUARect(x: 0, y: 0, width: 100, height: 20),
                              focused: true, secure: true)
        XCTAssertThrowsError(
            try CUAInputTargetResolver.resolve(
                pid: getpid(), snapshot: snapshot([secureNode]), explicit: nil,
                forText: true, operation: "type_text"
            )
        ) { error in
            XCTAssertEqual((error as? CUAError)?.code, "APP_DENIED")
        }
    }

    func testResolvePrefersExplicitElement() throws {
        let explicit = AXElement.systemWide()
        let resolved = try CUAInputTargetResolver.resolve(
            pid: getpid(), snapshot: nil, explicit: explicit,
            forText: true, operation: "paste"
        )
        XCTAssertEqual(resolved, explicit)
    }

    // MARK: - 自校验

    func testSelfCheckDetectsMarkerApplied() {
        let result = CUAInputSelfCheck.evaluate(baseline: "hello", current: "hello WORLD", marker: "WORLD")
        XCTAssertTrue(result.markerPresent)
        XCTAssertTrue(result.changed)
        XCTAssertEqual(CUAInputSelfCheck.decide(baseline: "hello", current: "hello WORLD", marker: "WORLD"), .applied)
    }

    func testSelfCheckRetriesWhenValueUnchanged() {
        XCTAssertEqual(CUAInputSelfCheck.decide(baseline: "hello", current: "hello", marker: "WORLD"), .retry)
    }

    func testSelfCheckFailsClosedOnPartialApplication() {
        XCTAssertEqual(CUAInputSelfCheck.decide(baseline: "hello", current: "hello WOR", marker: "WORLD"), .notApplied)
    }

    func testSelfCheckTreatsUnreadableValueAsRetry() {
        XCTAssertEqual(CUAInputSelfCheck.decide(baseline: nil, current: nil, marker: "WORLD"), .retry)
    }

    func testSmartSubstitutionDetectsAutocapitalizationAndQuotes() {
        XCTAssertTrue(CUAInputSelfCheck.isSmartSubstitution(
            of: " broker-smoke-abc", " Broker-smoke-abc"))
        XCTAssertTrue(CUAInputSelfCheck.isSmartSubstitution(
            of: "say \"hi\" -- now", "say \u{201C}hi\u{201D} \u{2014} now"))
        XCTAssertFalse(CUAInputSelfCheck.isSmartSubstitution(of: "abc", "xyz"))
        XCTAssertFalse(CUAInputSelfCheck.isSmartSubstitution(of: "abc", "abcd"))
    }

    func testSelfCheckWithoutMarkerAlwaysApplies() {
        XCTAssertEqual(CUAInputSelfCheck.decide(baseline: "a", current: "a", marker: nil), .applied)
        XCTAssertEqual(CUAInputSelfCheck.decide(baseline: "a", current: "a", marker: ""), .applied)
    }

    // MARK: - 投递自校验 + 有界重试

    func testDeliverRetriesOnceThenFailsClosedWithoutMarker() {
        let binder = RecordingFocusBinder()
        let service = CUAService(
            input: CUAInput(poster: RecordingEventPoster(), accessibilityCheck: {}, delay: { _ in }),
            focusBinder: binder
        )
        var deliveries = 0
        XCTAssertThrowsError(
            try service.deliverTextInput(
                operation: "type_text", pid: getpid(), windowNumber: 7,
                target: AXElement.systemWide(), marker: "MARKER", verifyTimeoutMs: 0
            ) {
                deliveries += 1
            }
        ) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INPUT_NOT_APPLIED")
        }
        XCTAssertEqual(deliveries, 2, "没落地时有界重试一次，最多两次投递")
        XCTAssertEqual(binder.elementBindings.count, 2, "每次投递前都重新绑定元素焦点")
    }

    func testDeliverFailsClosedWhenFocusCannotBeBound() {
        let binder = RecordingFocusBinder()
        binder.elementFailure = CUAError.inputFocusUnavailable("test")
        let service = CUAService(
            input: CUAInput(poster: RecordingEventPoster(), accessibilityCheck: {}, delay: { _ in }),
            focusBinder: binder
        )
        var deliveries = 0
        XCTAssertThrowsError(
            try service.deliverTextInput(
                operation: "type_text", pid: getpid(), windowNumber: 7,
                target: AXElement.systemWide(), marker: "MARKER", verifyTimeoutMs: 0
            ) {
                deliveries += 1
            }
        ) { error in
            XCTAssertEqual((error as? CUAError)?.code, "INPUT_FOCUS_UNAVAILABLE")
        }
        XCTAssertEqual(deliveries, 0, "焦点绑定失败时绝不投递")
        XCTAssertEqual(binder.elementBindings.count, 1)
    }

    // MARK: - 焦点回读判定

    func testFocusReadbackUsesElementFocusedAttribute() {
        // 当前进程没有真实 focused UI 元素；systemWide 也不会报告 focused，
        // 因此这里必须返回 false（失败关闭侧的判定）。
        XCTAssertFalse(CUAAXFocusBinder.focusReadbackMatches(element: AXElement.systemWide(), pid: getpid()))
    }
}
