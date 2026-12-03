import XCTest
import Carbon.HIToolbox
import Darwin
import CoreGraphics
@testable import CUACore

final class KeyParserTests: XCTestCase {
    func testCommandChord() throws {
        let chord = try CUAKeyParser.parse("super+c")
        XCTAssertTrue(chord.flags.contains(.maskCommand))
        XCTAssertEqual(chord.keyCode, CGKeyCode(kVK_ANSI_C))
        XCTAssertNil(chord.literal)
    }

    func testModifierAliases() throws {
        XCTAssertTrue(try CUAKeyParser.parse("cmd+a").flags.contains(.maskCommand))
        XCTAssertTrue(try CUAKeyParser.parse("command+a").flags.contains(.maskCommand))
        XCTAssertTrue(try CUAKeyParser.parse("ctrl+a").flags.contains(.maskControl))
        XCTAssertTrue(try CUAKeyParser.parse("opt+a").flags.contains(.maskAlternate))
        XCTAssertTrue(try CUAKeyParser.parse("shift+Tab").flags.contains(.maskShift))
    }

    func testNamedKeys() throws {
        XCTAssertEqual(try CUAKeyParser.parse("Return").keyCode, CGKeyCode(kVK_Return))
        XCTAssertEqual(try CUAKeyParser.parse("enter").keyCode, CGKeyCode(kVK_Return))
        XCTAssertEqual(try CUAKeyParser.parse("Tab").keyCode, CGKeyCode(kVK_Tab))
        XCTAssertEqual(try CUAKeyParser.parse("Up").keyCode, CGKeyCode(kVK_UpArrow))
        XCTAssertEqual(try CUAKeyParser.parse("pageup").keyCode, CGKeyCode(kVK_PageUp))
        XCTAssertEqual(try CUAKeyParser.parse("F5").keyCode, CGKeyCode(kVK_F5))
        XCTAssertEqual(try CUAKeyParser.parse("KP_0").keyCode, CGKeyCode(kVK_ANSI_Keypad0))
        XCTAssertEqual(try CUAKeyParser.parse("KP_9").keyCode, CGKeyCode(kVK_ANSI_Keypad9))
    }

    func testUnknownModifierOnlyThrows() {
        XCTAssertThrowsError(try CUAKeyParser.parse("shift+cmd"))
    }

    func testUnknownNamedKeyThrows() {
        XCTAssertThrowsError(try CUAKeyParser.parse("NotAKey"))
    }

    func testNonAsciiFallsBackToLiteral() throws {
        let chord = try CUAKeyParser.parse("中")
        XCTAssertNil(chord.keyCode)
        XCTAssertEqual(chord.literal, "中")
    }
}

final class GeometryTests: XCTestCase {
    func testCenter() {
        let rect = CUARect(x: 10, y: 20, width: 100, height: 50)
        XCTAssertEqual(rect.center.x, 60)
        XCTAssertEqual(rect.center.y, 45)
    }

    func testPixelPointRoundTrip() {
        let rect = CUARect(x: 10, y: 20, width: 100, height: 50)
        let pixels = rect.toPixels(scale: 2)
        XCTAssertEqual(pixels.width, 200)
        XCTAssertEqual(pixels.x, 20)
        let back = pixels.toPoints(scale: 2)
        XCTAssertEqual(back.x, 10)
        XCTAssertEqual(back.height, 50)
    }

    func testContains() {
        let rect = CUARect(x: 0, y: 0, width: 10, height: 10)
        XCTAssertTrue(rect.contains(CUAPoint(x: 5, y: 5)))
        XCTAssertFalse(rect.contains(CUAPoint(x: 11, y: 5)))
    }

    /// 回归：窗口不在 (0,0) 时，截图像素要先补窗口原点再除 scale。
    func testScreenPointAddsNonZeroWindowOrigin() {
        let window = CUAWindowGeometry(windowFrame: CUARect(x: 240, y: 120, width: 800, height: 600), scale: 2)
        let point = CUAGeometry.toScreenPoint(window: window, x: 200, y: 100)
        XCTAssertEqual(point.x, 340)
        XCTAssertEqual(point.y, 170)
    }

    func testScreenPointAtZeroOriginKeepsOldBehaviour() {
        let window = CUAWindowGeometry(windowFrame: CUARect(x: 0, y: 0, width: 800, height: 600), scale: 2)
        let point = CUAGeometry.toScreenPoint(window: window, x: 200, y: 100)
        XCTAssertEqual(point.x, 100)
        XCTAssertEqual(point.y, 50)
    }

    func testScreenshotPointRoundTripWithOffset() {
        let window = CUAWindowGeometry(windowFrame: CUARect(x: 64, y: 32, width: 400, height: 300), scale: 2)
        let screen = CUAGeometry.toScreenPoint(window: window, x: 100, y: 60)
        let back = CUAGeometry.toScreenshotPoint(window: window, point: screen)
        XCTAssertEqual(back.x, 100, accuracy: 0.0001)
        XCTAssertEqual(back.y, 60, accuracy: 0.0001)
    }

    func testDegenerateScaleFallsBackToOne() {
        let window = CUAWindowGeometry(windowFrame: CUARect(x: 10, y: 10, width: 10, height: 10), scale: 0)
        let point = CUAGeometry.toScreenPoint(window: window, x: 5, y: 5)
        XCTAssertEqual(point.x, 15)
        XCTAssertEqual(point.y, 15)
    }
}

final class TextMatchTests: XCTestCase {
    func testUniqueMatch() {
        let ranges = CUAText.matchRanges(in: "hello world", text: "world", prefix: nil, suffix: nil)
        XCTAssertEqual(ranges.count, 1)
    }

    func testMultipleMatches() {
        let ranges = CUAText.matchRanges(in: "a b a b a", text: "a", prefix: nil, suffix: nil)
        XCTAssertEqual(ranges.count, 3)
    }

    func testPrefixDisambiguation() {
        let ranges = CUAText.matchRanges(in: "foo=1 bar=1", text: "1", prefix: "bar=", suffix: nil)
        XCTAssertEqual(ranges.count, 1)
        XCTAssertEqual(ranges.first.map { String("foo=1 bar=1"[$0]) }, "1")
    }

    func testNoMatch() {
        XCTAssertTrue(CUAText.matchRanges(in: "abc", text: "zzz", prefix: nil, suffix: nil).isEmpty)
    }
}

final class JSONValueTests: XCTestCase {
    func testParseToolCall() throws {
        let data = Data(#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"click","arguments":{"app":"Notes","element_index":"3","click_count":2}}}"#.utf8)
        let value = try JSONValue.parse(data)
        XCTAssertEqual(value["id"]?.intValue, 7)
        XCTAssertEqual(value["params"]?["name"]?.stringValue, "click")
        XCTAssertEqual(value["params"]?["arguments"]?["element_index"]?.stringValue, "3")
        XCTAssertEqual(value["params"]?["arguments"]?["click_count"]?.intValue, 2)
    }

    func testEncodeRoundTrip() throws {
        let value = JSONValue.obj(["a": .string("x"), "b": .number(1), "c": .array([.bool(true)])])
        let encoded = value.encodedString()
        let decoded = try JSONValue.parse(Data(encoded.utf8))
        XCTAssertEqual(decoded["a"]?.stringValue, "x")
        XCTAssertEqual(decoded["b"]?.intValue, 1)
        XCTAssertEqual(decoded["c"]?.arrayValue?.count, 1)
    }
}

final class MarkdownTests: XCTestCase {
    func testParagraphsAndCode() {
        let html = CUAPinboard.markdownToHTML("hello\n\n```swift\nlet x = 1\n```")
        XCTAssertTrue(html.contains("<p>hello</p>"))
        XCTAssertTrue(html.contains("<pre>"))
        XCTAssertTrue(html.contains("let x = 1"))
    }
}

final class SnapshotDiffTests: XCTestCase {
    private let dummy = AXElement(AXUIElementCreateSystemWide())

    private func node(_ index: Int, title: String, depth: Int = 0, parent: Int? = nil,
                      identifier: String? = nil, value: String? = nil,
                      frame: CUARect? = nil) -> AXNodeSnapshot {
        AXNodeSnapshot(index: index, role: "AXButton", identifier: identifier, title: title, value: value,
                       frame: frame ?? CUARect(x: 0, y: 0, width: 10, height: 10),
                       actions: ["AXPress"], enabled: true, childCount: 0, depth: depth, parentIndex: parent, element: dummy)
    }

    /// 故意不带 AXIdentifier：真实列表行大多没有，diff 只能靠标题/文本对齐。
    private func row(_ index: Int, title: String, y: Double) -> AXNodeSnapshot {
        node(index, title: title, depth: 1, parent: 0,
             frame: CUARect(x: 0, y: y, width: 200, height: 24))
    }

    private func snapshot(_ nodes: [AXNodeSnapshot]) -> AXSnapshot {
        AXSnapshot(appName: "Test", bundleID: "test", pid: 1, windowTitle: "W",
                   windowFrame: CUARect(x: 0, y: 0, width: 100, height: 100), windowNumber: 1, scale: 2, nodes: nodes)
    }

    private func diffLines(_ text: String) -> [String] {
        text.split(separator: "\n").map(String.init).filter { line in
            let trimmed = line.trimmingCharacters(in: .whitespaces)
            return trimmed.hasPrefix("+ ") || trimmed.hasPrefix("- ") || trimmed.hasPrefix("~ ")
        }
    }

    func testNoChange() {
        let a = snapshot([node(0, title: "A")])
        let b = snapshot([node(0, title: "A")])
        let diff = b.diff(against: a)
        XCTAssertEqual(diff.changed, 0)
        // 无变化时只回这一句（应用名 = 当前快照的 appName）。
        XCTAssertEqual(diff.text, "There has been no change in the accessibility tree for Test.")
        XCTAssertEqual(diff.text, AXSnapshot.noChangeMessage(appName: "Test"))
    }

    /// 标题变了 = 旧节点消失 + 新节点出现（身份 key 含 title，不再是「同一索引改了指纹」）。
    func testRenamedNodeBecomesRemoveAndAdd() {
        let a = snapshot([node(0, title: "A")])
        let b = snapshot([node(0, title: "B")])
        let diff = b.diff(against: a)
        XCTAssertEqual(diff.changed, 2)
        XCTAssertTrue(diff.text.contains("- [0] AXButton \"A\""), diff.text)
        XCTAssertTrue(diff.text.contains("+ [0] AXButton \"B\""), diff.text)
    }

    /// 同一节点（身份 key 相同）状态变了：`~`。
    func testChangedNodeStateIsTilde() {
        let a = snapshot([node(0, title: "A", identifier: "switch-1", value: "0")])
        let b = snapshot([node(0, title: "A", identifier: "switch-1", value: "1")])
        let diff = b.diff(against: a)
        XCTAssertEqual(diff.changed, 1)
        let lines = diffLines(diff.text)
        XCTAssertEqual(lines.count, 1)
        XCTAssertTrue(lines[0].hasPrefix("~ [0] AXButton"), lines[0])
        XCTAssertTrue(lines[0].contains("value=\"1\""), lines[0])
    }

    /// 缺陷回归：在列表中间插入一行，后续索引整体后移，但只应报一行 `+`。
    func testInsertedRowOnlyReportsPlus() {
        let before = snapshot([
            node(0, title: "list", identifier: "list"),
            row(1, title: "r1", y: 0), row(2, title: "r2", y: 24), row(3, title: "r3", y: 48),
        ])
        let after = snapshot([
            node(0, title: "list", identifier: "list"),
            row(1, title: "r1", y: 0), row(2, title: "rNew", y: 24),
            row(3, title: "r2", y: 48), row(4, title: "r3", y: 72),
        ])
        let diff = after.diff(against: before)
        XCTAssertEqual(diff.changed, 1)
        let lines = diffLines(diff.text)
        XCTAssertEqual(lines.count, 1, diff.text)
        XCTAssertTrue(lines[0].trimmingCharacters(in: .whitespaces).hasPrefix("+ [2] AXButton \"rNew\""), lines[0])
        XCTAssertFalse(diff.text.contains("- ["))
        XCTAssertFalse(diff.text.contains("\"r2\""))
        XCTAssertFalse(diff.text.contains("\"r3\""))
    }

    /// 删除一行同样只报一行 `-`，后面的节点索引前移不算变化。
    func testRemovedRowOnlyReportsMinus() {
        let before = snapshot([
            node(0, title: "list", identifier: "list"),
            row(1, title: "r1", y: 0), row(2, title: "r2", y: 24), row(3, title: "r3", y: 48),
        ])
        let after = snapshot([
            node(0, title: "list", identifier: "list"),
            row(1, title: "r1", y: 0), row(2, title: "r3", y: 24),
        ])
        let diff = after.diff(against: before)
        XCTAssertEqual(diff.changed, 1)
        let lines = diffLines(diff.text)
        XCTAssertEqual(lines.count, 1, diff.text)
        XCTAssertTrue(lines[0].trimmingCharacters(in: .whitespaces).hasPrefix("- [2] AXButton \"r2\""), lines[0])
        XCTAssertFalse(diff.text.contains("+ ["))
    }

    /// 没有 AXIdentifier、也没有标题时，用归一化到 4pt 的 frame 兜底对齐（容忍亚像素抖动）。
    func testFrameIdentityToleratesSubPixelJitter() {
        let a = snapshot([node(0, title: "", frame: CUARect(x: 10, y: 10, width: 100, height: 20))])
        let b = snapshot([node(0, title: "", frame: CUARect(x: 11.5, y: 10.5, width: 100, height: 20))])
        XCTAssertEqual(b.diff(against: a).changed, 0)
    }

    func testFullTextHasIndent() {
        let s = snapshot([node(0, title: "A"), node(1, title: "child", depth: 1, parent: 0)])
        XCTAssertTrue(s.text().contains("\n  [1]"))
    }
}

final class BrokerTargetTests: XCTestCase {
    private func window(id: Int = 42, pid: pid_t = 123, onScreen: Bool = true) -> WindowInfo {
        WindowInfo(
            id: id,
            ownerPID: pid,
            ownerName: "Test",
            title: "Window",
            frame: CUARect(x: 10, y: 20, width: 300, height: 200),
            layer: 0,
            isOnScreen: onScreen
        )
    }

    func testExactBundleAndWindowBinding() throws {
        let target = try CUABrokerTargetValidator.resolve(
            appBundleId: "com.example.Test",
            windowId: 42,
            bundleIdsByPID: [123: "com.example.Test"],
            windows: [window()]
        )
        XCTAssertEqual(target.appBundleId, "com.example.Test")
        XCTAssertEqual(target.appPid, 123)
        XCTAssertEqual(target.window.id, 42)
    }

    func testBundleIdentityIsCaseSensitive() {
        XCTAssertThrowsError(try CUABrokerTargetValidator.resolve(
            appBundleId: "com.example.test",
            windowId: 42,
            bundleIdsByPID: [123: "com.example.Test"],
            windows: [window()]
        )) { error in
            XCTAssertEqual((error as? CUAError)?.code, "APP_DENIED")
        }
    }

    func testOffscreenOrMissingWindowFailsClosed() {
        XCTAssertThrowsError(try CUABrokerTargetValidator.resolve(
            appBundleId: "com.example.Test",
            windowId: 42,
            bundleIdsByPID: [123: "com.example.Test"],
            windows: [window(onScreen: false)]
        )) { error in
            XCTAssertEqual((error as? CUAError)?.code, "WINDOW_GONE")
        }

        XCTAssertThrowsError(try CUABrokerTargetValidator.resolve(
            appBundleId: "com.example.Test",
            windowId: 99,
            bundleIdsByPID: [123: "com.example.Test"],
            windows: [window()]
        )) { error in
            XCTAssertEqual((error as? CUAError)?.code, "WINDOW_GONE")
        }
    }
}

final class BrokerModeTests: XCTestCase {
    func testBrokerModeForcesNoFramesOnDiskAndSensitiveDeny() throws {
        let service = CUAService(brokerMode: true, saveScreenshotsToDisk: true)
        XCTAssertFalse(service.saveScreenshotsToDisk)

        let sensitive = AppInfo(
            name: "1Password",
            bundleID: "com.1password.1password",
            path: "/Applications/1Password.app",
            pid: 12,
            isRunning: true,
            windowCount: 1,
            windows: []
        )
        XCTAssertThrowsError(try service.policy.check(sensitive)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "APP_DENIED")
        }
    }

    func testBrokerModeRejectsFuzzyStateRequestsBeforeTCC() {
        let service = CUAService(brokerMode: true)
        XCTAssertThrowsError(try service.getAppState(app: "Notes")) { error in
            XCTAssertEqual((error as? CUAError)?.code, "PROTOCOL_MISMATCH")
        }
    }

    func testStructuredStateIsMachineReadableAndNotTextDerived() throws {
        let rect = CUARect(x: 10, y: 20, width: 300, height: 200)
        let state = AppStateResult(
            appName: "Test",
            bundleID: "com.example.Test",
            pid: 123,
            windowID: 42,
            windowTitle: "Window",
            windowFrame: rect,
            scale: 2,
            stateEpoch: 8,
            snapshotId: "snapshot-8",
            text: "formatted text that runtime must not parse",
            elementCount: 17,
            changedCount: 3,
            screenshotPNG: Data([1, 2, 3]),
            screenshotPath: nil,
            screenshotWidth: 600,
            screenshotHeight: 400,
            notes: []
        )
        let structured = ToolRegistry.structuredState(state)
        XCTAssertEqual(structured["app"]?["bundleId"]?.stringValue, "com.example.Test")
        XCTAssertEqual(structured["app"]?["pid"]?.intValue, 123)
        XCTAssertEqual(structured["window"]?["id"]?.intValue, 42)
        XCTAssertEqual(structured["window"]?["pid"]?.intValue, 123)
        XCTAssertEqual(structured["stateEpoch"]?.intValue, 8)
        XCTAssertEqual(structured["snapshotId"]?.stringValue, "snapshot-8")
        XCTAssertEqual(structured["screenshot"]?["present"]?.boolValue, true)
        XCTAssertEqual(structured["screenshot"]?["width"]?.intValue, 600)
        XCTAssertEqual(structured["elements"]?["count"]?.intValue, 17)
    }

    func testStructuredAppListExposesExactWindowIds() {
        let window = WindowInfo(
            id: 42,
            ownerPID: 123,
            ownerName: "Test",
            title: "Window",
            frame: CUARect(x: 1, y: 2, width: 3, height: 4),
            layer: 0,
            isOnScreen: true
        )
        let app = AppInfo(
            name: "Test",
            bundleID: "com.example.Test",
            path: "/Applications/Test.app",
            pid: 123,
            isRunning: true,
            windowCount: 1,
            windows: [window]
        )
        let structured = ToolRegistry.structuredApps([app])
        XCTAssertEqual(structured["apps"]?.arrayValue?.count, 1)
        XCTAssertEqual(
            structured["apps"]?.arrayValue?.first?["bundleId"]?.stringValue,
            "com.example.Test"
        )
        XCTAssertEqual(
            structured["apps"]?.arrayValue?.first?["windows"]?.arrayValue?.first?["id"]?.intValue,
            42
        )
    }
}

final class ScreenshotEvidenceTests: XCTestCase {
    private func session(
        screenshotAvailable: Bool,
        screenshotScale: Double? = 2,
        windowID: Int? = 42,
        windowNumber: Int? = 42,
        frame: CUARect = CUARect(x: 10, y: 20, width: 100, height: 50),
        scale: Double = 2,
        screenshotWidth: Int? = 200,
        screenshotHeight: Int? = 100
    ) -> AppSession {
        let snapshot = AXSnapshot(
            appName: "Test",
            bundleID: "com.example.Test",
            pid: 123,
            windowTitle: "Window",
            windowFrame: frame,
            windowNumber: windowNumber,
            scale: scale,
            nodes: [],
            screenshotWidth: screenshotWidth,
            screenshotHeight: screenshotHeight
        )
        let info = AppInfo(
            name: "Test",
            bundleID: "com.example.Test",
            path: "/Applications/Test.app",
            pid: 123,
            isRunning: true,
            windowCount: 1,
            windows: []
        )
        return AppSession(
            key: "broker|com.example.Test|42",
            info: info,
            snapshot: snapshot,
            appBundleId: "com.example.Test",
            windowID: windowID,
            stateEpoch: 3,
            snapshotId: "snapshot-3",
            screenshotAvailable: screenshotAvailable,
            screenshotScale: screenshotScale
        )
    }

    func testBrokerDefaultScreenshotRequestIsNotRejectedBeforeTargetResolution() {
        // Default includeScreenshot is true. Broker mode must no longer reject
        // the request up front; it resolves the exact window first and fails
        // there (window does not exist) instead of returning
        // SCREENSHOT_UNAVAILABLE before any target check.
        let service = CUAService(brokerMode: true)
        XCTAssertThrowsError(try service.getAppState(
            appBundleId: "not.a.real.bundle",
            windowId: 1
        )) { error in
            let error = error as? CUAError
            XCTAssertEqual(error?.code, "WINDOW_GONE")
            XCTAssertFalse(error?.message.hasPrefix("SCREENSHOT_UNAVAILABLE:") == true)
        }
    }

    func testCoordinateRequiresCurrentScreenshotEvidence() {
        let service = CUAService(brokerMode: true)
        let session = session(screenshotAvailable: false, screenshotScale: nil)
        XCTAssertThrowsError(try service.requireCoordinateScreenshotEvidence(
            session,
            operation: "click",
            expectedWindowID: 42
        )) { error in
            let error = error as? CUAError
            XCTAssertEqual(error?.code, "SIDECAR_UNAVAILABLE")
            XCTAssertTrue(error?.message.hasPrefix("SCREENSHOT_UNAVAILABLE:") == true)
        }
    }

    func testCoordinateWithMatchingScreenshotIsAllowed() throws {
        let service = CUAService(brokerMode: true)
        let frame = CUARect(x: 10, y: 20, width: 100, height: 50)
        let session = session(screenshotAvailable: true, frame: frame)
        let scale = try service.requireCoordinateScreenshotEvidence(
            session,
            operation: "drag",
            expectedWindowID: 42,
            currentWindowFrame: frame,
            currentWindowScale: 2
        )
        XCTAssertEqual(scale, 2, accuracy: 0.0001)
    }

    /// 坐标换算的唯一入口：几何必须来自会话快照的窗口原点，而不是 (0,0)。
    func testWindowGeometryUsesSnapshotWindowOrigin() {
        let service = CUAService(brokerMode: true)
        let frame = CUARect(x: 240, y: 120, width: 100, height: 50)
        let session = session(screenshotAvailable: true, frame: frame)
        let geometry = service.windowGeometry(for: session, scale: 2)
        XCTAssertEqual(geometry.origin.x, 240)
        XCTAssertEqual(geometry.origin.y, 120)
        let point = CUAGeometry.toScreenPoint(window: geometry, x: 200, y: 100)
        XCTAssertEqual(point.x, 340)
        XCTAssertEqual(point.y, 170)
    }

    func testCoordinateRejectsWindowAndScaleMismatch() {
        let service = CUAService(brokerMode: true)
        let frame = CUARect(x: 10, y: 20, width: 100, height: 50)
        let session = session(screenshotAvailable: true, frame: frame)

        XCTAssertThrowsError(try service.requireCoordinateScreenshotEvidence(
            session,
            operation: "click",
            expectedWindowID: 99,
            currentWindowFrame: frame,
            currentWindowScale: 2
        ))
        XCTAssertThrowsError(try service.requireCoordinateScreenshotEvidence(
            session,
            operation: "click",
            expectedWindowID: 42,
            currentWindowFrame: CUARect(x: 20, y: 20, width: 100, height: 50),
            currentWindowScale: 2
        ))
        XCTAssertThrowsError(try service.requireCoordinateScreenshotEvidence(
            session,
            operation: "drag",
            expectedWindowID: 42,
            currentWindowFrame: frame,
            currentWindowScale: 1
        ))
    }
}

final class CancellationTests: XCTestCase {
    func testCheckpointFailsClosedUntilExplicitReset() throws {
        let cancellation = CUACancellationController()
        try cancellation.checkpoint("before")
        cancellation.request()
        XCTAssertThrowsError(try cancellation.checkpoint("during")) { error in
            XCTAssertEqual((error as? CUAError)?.code, "CANCELLED")
        }
        XCTAssertThrowsError(try cancellation.checkpoint("queued-next-action")) { error in
            XCTAssertEqual((error as? CUAError)?.code, "CANCELLED")
        }
        cancellation.reset()
        try cancellation.checkpoint("after-stop")
    }

    func testSignalHandlerOnlyFlipsSharedState() {
        let cancellation = CUACancellationController()
        cancellation.installSignalHandler()
        kill(getpid(), SIGUSR1)
        let deadline = Date().addingTimeInterval(1)
        while !cancellation.isCancelled && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.01)
        }
        XCTAssertTrue(cancellation.isCancelled)
        cancellation.reset()
        XCTAssertFalse(cancellation.isCancelled)
    }

    func testActionChecksCancellationBeforeAppResolution() {
        let service = CUAService(brokerMode: true)
        service.cancellation.request()
        XCTAssertThrowsError(try service.typeText(app: "not.bundle", text: "x")) { error in
            XCTAssertEqual((error as? CUAError)?.code, "CANCELLED")
        }
    }

    func testStopIsCleanupAndResetBoundary() throws {
        let service = CUAService(brokerMode: true)
        service.cancellation.request()
        XCTAssertTrue(service.cancellation.isCancelled)
        _ = try service.stop()
        XCTAssertFalse(service.cancellation.isCancelled)
    }

    func testBrokerScreenshotIsOffBeforeTCC() {
        let service = CUAService(brokerMode: true)
        XCTAssertThrowsError(try service.capture(fullScreen: true)) { error in
            XCTAssertEqual((error as? CUAError)?.code, "CAPTURE_FAILED")
        }
    }

    func testDragAndPasteHaveHardBounds() {
        let drag = CUAInput.boundedDragParameters(steps: 10_000, durationMs: 99_999)
        XCTAssertEqual(drag.steps, 64)
        XCTAssertEqual(drag.durationMs, 2_000)
        XCTAssertEqual(CUAText.maxPasteUTF8Bytes, 1_048_576)
    }
}

final class SecureFieldTests: XCTestCase {
    func testRoleSubroleAndAttributeDetection() {
        XCTAssertTrue(CUASecureField.classify(
            role: "AXSecureTextField",
            subrole: nil,
            attributeNames: []
        ).isSecure)
        XCTAssertTrue(CUASecureField.classify(
            role: "AXTextField",
            subrole: "AXSecureTextField",
            attributeNames: []
        ).isSecure)
        XCTAssertTrue(CUASecureField.classify(
            role: "AXTextField",
            subrole: nil,
            attributeNames: ["AXValue", "AXProtectedContent"]
        ).isSecure)
        XCTAssertFalse(CUASecureField.classify(
            role: "AXButton",
            subrole: nil,
            attributeNames: ["AXTitle", "AXValue"]
        ).isSecure)
    }

    func testMissingSecurityAttributesFailClosedForValueBearingRoles() {
        let assessment = CUASecureField.classify(
            role: "AXTextField",
            subrole: nil,
            attributeNames: nil
        )
        XCTAssertTrue(assessment.isSecure)
        XCTAssertEqual(assessment.reason, "security-attributes-unavailable")
    }

    func testSecureNodeLineNeverFormatsTitleOrValue() {
        let node = AXNodeSnapshot(
            index: 2,
            role: "AXTextField",
            subrole: "AXSecureTextField",
            title: "Password",
            value: "super-secret",
            isSecure: true,
            frame: CUARect(x: 1, y: 2, width: 3, height: 4),
            element: AXElement(AXUIElementCreateSystemWide())
        )
        let line = node.line()
        XCTAssertTrue(line.contains("[secure]"))
        XCTAssertFalse(line.contains("super-secret"))
        XCTAssertFalse(line.contains("Password"))
    }

    func testMutationPolicyRejectsSecureTarget() throws {
        try CUASecureField.requireMutable(assessment: .safe, operation: "set_value")
        XCTAssertThrowsError(try CUASecureField.requireMutable(
            assessment: CUASecureAssessment(isSecure: true, reason: "role"),
            operation: "set_value"
        )) { error in
            XCTAssertEqual((error as? CUAError)?.code, "APP_DENIED")
        }
    }
}

final class ScreenshotRedactionTests: XCTestCase {
    func testPointToPixelMaskAndClipping() throws {
        let plan = try CUAScreenshotRedaction.makePlan(
            windowFrame: CUARect(x: 10, y: 20, width: 200, height: 150),
            scale: 2,
            imageWidth: 400,
            imageHeight: 300,
            secureFrames: [
                CUARect(x: 20, y: 30, width: 50, height: 40),
                CUARect(x: 200, y: 20, width: 30, height: 20),
            ],
            secureFieldScanComplete: true
        )
        XCTAssertEqual(plan.secureRectsPixels[0].x, 20)
        XCTAssertEqual(plan.secureRectsPixels[0].y, 20)
        XCTAssertEqual(plan.secureRectsPixels[0].width, 100)
        XCTAssertEqual(plan.secureRectsPixels[0].height, 80)
        XCTAssertEqual(plan.secureRectsPixels[1].x, 380)
        XCTAssertEqual(plan.secureRectsPixels[1].width, 20)
    }

    func testIncompleteSecureScanAndUnknownGeometryFailClosed() {
        XCTAssertThrowsError(try CUAScreenshotRedaction.makePlan(
            windowFrame: CUARect(x: 0, y: 0, width: 100, height: 100),
            scale: 2,
            imageWidth: 200,
            imageHeight: 200,
            secureFrames: [],
            secureFieldScanComplete: false
        ))
        XCTAssertThrowsError(try CUAScreenshotRedaction.makePlan(
            windowFrame: CUARect(x: 0, y: 0, width: 100, height: 100),
            scale: 2,
            imageWidth: 200,
            imageHeight: 200,
            secureFrames: [CUARect(x: 1, y: 1, width: 0, height: 5)],
            secureFieldScanComplete: true
        ))
    }

    func testBoundedLongEdgeAndJPEGQuality() throws {
        let size = CUAScreenshotRedaction.boundedOutputSize(width: 3200, height: 2000)
        XCTAssertEqual(size.width, 1600)
        XCTAssertEqual(size.height, 1000)
        XCTAssertEqual(CUAScreenshotRedaction.maxLongEdge, 1600)
        XCTAssertEqual(CUAScreenshotRedaction.jpegQuality, 0.8, accuracy: 0.0001)

        let context = try XCTUnwrap(CGContext(
            data: nil,
            width: 20,
            height: 20,
            bitsPerComponent: 8,
            bytesPerRow: 0,
            space: CGColorSpaceCreateDeviceRGB(),
            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue
        ))
        context.setFillColor(CGColor(gray: 1, alpha: 1))
        context.fill(CGRect(x: 0, y: 0, width: 20, height: 20))
        let image = try XCTUnwrap(context.makeImage())
        let plan = try CUAScreenshotRedaction.makePlan(
            windowFrame: CUARect(x: 0, y: 0, width: 10, height: 10),
            scale: 2,
            imageWidth: 20,
            imageHeight: 20,
            secureFrames: [CUARect(x: 1, y: 1, width: 2, height: 2)],
            secureFieldScanComplete: true
        )
        let redacted = try XCTUnwrap(CUAScreenshotRedaction.redact(image, plan: plan))
        let jpeg = try CUAScreenshotRedaction.encodeJPEG(redacted)
        XCTAssertFalse(jpeg.isEmpty)
    }
}

final class ClipboardOwnershipTests: XCTestCase {
    func testRestoreOnlyWhenPasteboardChangeCountIsStillOurs() {
        XCTAssertTrue(CUAPasteboardRestorePolicy.shouldRestore(
            restoreRequested: true,
            ownedChangeCount: 17,
            currentChangeCount: 17
        ))
        XCTAssertFalse(CUAPasteboardRestorePolicy.shouldRestore(
            restoreRequested: true,
            ownedChangeCount: 17,
            currentChangeCount: 18
        ))
        XCTAssertFalse(CUAPasteboardRestorePolicy.shouldRestore(
            restoreRequested: false,
            ownedChangeCount: 17,
            currentChangeCount: 17
        ))
    }

    func testBrokerModeRejectsClipboardOwnershipBypassBeforeAppResolution() {
        let service = CUAService(brokerMode: true)
        XCTAssertThrowsError(try service.paste(
            app: "not.bundle",
            text: "x",
            restoreClipboard: false
        )) { error in
            XCTAssertEqual((error as? CUAError)?.code, "PROTOCOL_MISMATCH")
        }
    }
}

final class BrokerParentIdentityTests: XCTestCase {
    private func identity(
        pid: pid_t = 700,
        main: String = "/Applications/AGI Mizar.app/Contents/MacOS/AGI Mizar",
        team: String? = "TEAM123",
        signing: String? = "me.shirazu.agimizar",
        flags: UInt64 = 0x0001_0000,
        developerID: Bool = true
    ) -> CUACodeIdentity {
        CUACodeIdentity(
            pid: pid,
            mainExecutable: main,
            teamID: team,
            signingID: signing,
            flags: flags,
            developerIDValid: developerID
        )
    }

    func testPolicyAcceptsExactSameTeamLiveHardenedParent() throws {
        let parent = identity()
        try CUABrokerParentIdentityPolicy.validate(
            expectedMainExecutable: parent.mainExecutable,
            selfIdentity: identity(pid: 701),
            parentIdentity: parent,
            parentPIDBefore: 700,
            parentPIDAfter: 700
        )
    }

    func testPolicyRejectsTeamPathRuntimeAndParentChanges() {
        let parent = identity()
        XCTAssertThrowsError(try CUABrokerParentIdentityPolicy.validate(
            expectedMainExecutable: parent.mainExecutable,
            selfIdentity: identity(pid: 701, team: "OTHER"),
            parentIdentity: parent,
            parentPIDBefore: 700,
            parentPIDAfter: 700
        ))
        XCTAssertThrowsError(try CUABrokerParentIdentityPolicy.validate(
            expectedMainExecutable: parent.mainExecutable,
            selfIdentity: identity(pid: 701),
            parentIdentity: parent,
            parentPIDBefore: 700,
            parentPIDAfter: 701
        ))
        XCTAssertThrowsError(try CUABrokerParentIdentityPolicy.validate(
            expectedMainExecutable: parent.mainExecutable,
            selfIdentity: identity(pid: 701),
            parentIdentity: identity(flags: 0),
            parentPIDBefore: 700,
            parentPIDAfter: 700
        ))
        XCTAssertThrowsError(try CUABrokerParentIdentityPolicy.validate(
            expectedMainExecutable: parent.mainExecutable,
            selfIdentity: identity(pid: 701),
            parentIdentity: identity(main: "/Applications/Other.app/Contents/MacOS/Other"),
            parentPIDBefore: 700,
            parentPIDAfter: 700
        ))
    }

    func testPackagedLayoutUsesInfoPlistMainExecutable() throws {
        let root = FileManager.default.temporaryDirectory
            .appendingPathComponent("cua-parent-\(UUID().uuidString).app", isDirectory: true)
        defer { try? FileManager.default.removeItem(at: root) }
        let contents = root.appendingPathComponent("Contents", isDirectory: true)
        let resources = contents.appendingPathComponent("Resources", isDirectory: true)
        let macos = contents.appendingPathComponent("MacOS", isDirectory: true)
        try FileManager.default.createDirectory(at: resources, withIntermediateDirectories: true)
        try FileManager.default.createDirectory(at: macos, withIntermediateDirectories: true)

        let sidecar = resources.appendingPathComponent("cua-mcp")
        let main = macos.appendingPathComponent("AGI Mizar")
        XCTAssertTrue(FileManager.default.createFile(atPath: sidecar.path, contents: Data()))
        XCTAssertTrue(FileManager.default.createFile(atPath: main.path, contents: Data()))
        let info: [String: Any] = ["CFBundleExecutable": "AGI Mizar"]
        let infoData = try PropertyListSerialization.data(
            fromPropertyList: info,
            format: .xml,
            options: 0
        )
        try infoData.write(to: contents.appendingPathComponent("Info.plist"))

        let layout = try XCTUnwrap(CUABrokerParentIdentity.packagedLayout(for: sidecar.path))
        XCTAssertEqual(layout.bundleExecutable, "AGI Mizar")
        XCTAssertEqual(
            URL(fileURLWithPath: layout.expectedMainExecutable).resolvingSymlinksInPath(),
            main.resolvingSymlinksInPath()
        )
    }

    func testScratchBrokerPathIsNotTreatedAsPackaged() throws {
        XCTAssertNil(try CUABrokerParentIdentity.packagedLayout(
            for: "/tmp/.build/debug/cua-mcp"
        ))
    }
}

/// broker 批准后的窗口重解析：TextEdit 不提供 AXWindowNumber，
/// 必须靠精确窗口号 SPI 或唯一 frame/title 匹配，且任何歧义都失败关闭。
final class AXWindowMatcherTests: XCTestCase {
    private let frame = CUARect(x: 100, y: 200, width: 600, height: 400)

    func testExactWindowNumberWinsEvenWhenFrameMoved() {
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: 7, title: "other",
                                 frame: CUARect(x: 0, y: 0, width: 10, height: 10)),
            CUAAXWindowCandidate(index: 1, windowNumber: 42, title: "doc",
                                 frame: CUARect(x: 900, y: 900, width: 10, height: 10)),
        ]
        XCTAssertEqual(CUAAXWindowMatcher.uniqueMatch(
            windowId: 42, frame: frame, title: "doc", candidates: candidates), 1)
    }

    func testTextEditStyleFallbackByUniqueFrameAndTitle() {
        // TextEdit 对 AXWindowNumber 返回 -25205，两个窗口都没有窗口号。
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: nil, title: "restored",
                                 frame: CUARect(x: 182, y: 87, width: 656, height: 422)),
            CUAAXWindowCandidate(index: 1, windowNumber: nil, title: "broker-smoke",
                                 frame: frame),
        ]
        XCTAssertEqual(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18741, frame: frame, title: "broker-smoke", candidates: candidates), 1)
    }

    func testFallbackAcceptsSmallGeometryNoise() {
        let moved = CUARect(x: 100.5, y: 199.5, width: 600.5, height: 400.5)
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: nil, title: "doc", frame: moved),
        ]
        XCTAssertEqual(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18741, frame: frame, title: "doc", candidates: candidates), 0)
    }

    func testIdenticalFramesWithoutWindowNumberAreRejected() {
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: nil, title: "a", frame: frame),
            CUAAXWindowCandidate(index: 1, windowNumber: nil, title: "b", frame: frame),
        ]
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18741, frame: frame, title: nil, candidates: candidates))
    }

    func testTitleMismatchIsRejected() {
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: nil, title: "not-it", frame: frame),
        ]
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18741, frame: frame, title: "broker-smoke", candidates: candidates))
        // 目标窗口本来没有标题时，只按几何判断，不去猜标题。
        XCTAssertEqual(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18741, frame: frame, title: nil, candidates: candidates), 0)
    }

    func testDuplicateExactWindowNumbersAreRejected() {
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: 42, title: "a", frame: frame),
            CUAAXWindowCandidate(index: 1, windowNumber: 42, title: "a", frame: frame),
        ]
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 42, frame: frame, title: "a", candidates: candidates))
    }

    func testMissingOrZeroGeometryIsNotGuessed() {
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: nil, title: "broker-smoke", frame: nil),
        ]
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18741, frame: frame, title: "broker-smoke", candidates: candidates))
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 0, frame: frame, title: "broker-smoke", candidates: candidates))
    }

    func testExactNumberPreferredOverFrameMatchOfAnotherWindow() {
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: 9, title: "broker-smoke", frame: frame),
            CUAAXWindowCandidate(index: 1, windowNumber: 42, title: "broker-smoke",
                                 frame: CUARect(x: 5, y: 6, width: 7, height: 8)),
        ]
        XCTAssertEqual(CUAAXWindowMatcher.uniqueMatch(
            windowId: 42, frame: frame, title: "broker-smoke", candidates: candidates), 1)
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 43, frame: frame, title: "broker-smoke", candidates: candidates))
    }
}

/// 实测 TextEdit 的 AX frame 和 CGWindow bounds 差一圈边框（4/3/8/6pt），
/// 退路匹配必须容忍这点，否则「没有窗口号」的 App 永远匹配不上。
final class AXWindowGeometryToleranceTests: XCTestCase {
    func testTextEditStyleShadowOffsetStillMatches() {
        let target = CUARect(x: 244, y: 148, width: 648, height: 416)   // CGWindow bounds
        let axFrame = CUARect(x: 240, y: 145, width: 656, height: 422)  // AX frame
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: nil, title: "broker-smoke", frame: axFrame),
        ]
        XCTAssertEqual(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18931, frame: target, title: "broker-smoke", candidates: candidates), 0)
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18931, frame: target, title: "other-window", candidates: candidates))
    }

    func testFarAwayWindowIsNotAccepted() {
        let target = CUARect(x: 244, y: 148, width: 648, height: 416)
        let candidates = [
            CUAAXWindowCandidate(index: 0, windowNumber: nil, title: "broker-smoke",
                                 frame: CUARect(x: 300, y: 200, width: 648, height: 416)),
        ]
        XCTAssertNil(CUAAXWindowMatcher.uniqueMatch(
            windowId: 18931, frame: target, title: "broker-smoke", candidates: candidates))
    }
}
