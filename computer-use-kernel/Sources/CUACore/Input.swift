import Foundation
import AppKit
import CoreGraphics
import Carbon.HIToolbox

/// 键名解析：支持 ChatGPT 那套 `press_key` 的写法（xdotool 风格）
/// 例如 `a`、`Return`、`Tab`、`super+c`、`cmd+shift+t`、`Up`、`KP_0`、`F5`。
public enum CUAKeyParser {

    public struct Chord {
        public let flags: CGEventFlags
        public let keyCode: CGKeyCode?
        /// 无法映射成虚拟键的字符（例如中文），走 unicode 直塞。
        public let literal: String?
    }

    public static func parse(_ spec: String) throws -> Chord {
        let trimmed = spec.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { throw CUAError.invalidArgument("key 不能为空") }
        let tokens = trimmed.split(separator: "+").map { String($0).trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
        guard !tokens.isEmpty else { throw CUAError.invalidArgument("key 不能为空") }

        var flags: CGEventFlags = []
        var keyPart: String?
        for token in tokens {
            if let modifier = modifierFlag(token) {
                flags.insert(modifier)
            } else {
                keyPart = token
            }
        }
        guard let keyPart else {
            throw CUAError.invalidArgument("key 里只有修饰键，没有主键：\(spec)")
        }
        if let code = keyCode(for: keyPart) {
            return Chord(flags: flags, keyCode: code, literal: nil)
        }
        if keyPart.count == 1 {
            return Chord(flags: flags, keyCode: nil, literal: keyPart.lowercased())
        }
        throw CUAError.invalidArgument("不认识的键名：\(keyPart)")
    }

    public static func modifierFlag(_ token: String) -> CGEventFlags? {
        switch token.lowercased() {
        case "cmd", "command", "super", "meta", "win", "⌘": return .maskCommand
        case "ctrl", "control", "⌃": return .maskControl
        case "alt", "option", "opt", "⌥": return .maskAlternate
        case "shift", "⇧": return .maskShift
        case "fn", "function": return .maskSecondaryFn
        default: return nil
        }
    }

    public static func keyCode(for token: String) -> CGKeyCode? {
        let t = token.lowercased()
        switch t {
        case "return", "enter", "kp_enter": return CGKeyCode(kVK_Return)
        case "tab": return CGKeyCode(kVK_Tab)
        case "space", "spacebar": return CGKeyCode(kVK_Space)
        case "escape", "esc": return CGKeyCode(kVK_Escape)
        case "delete", "backspace", "back_space": return CGKeyCode(kVK_Delete)
        case "forwarddelete", "forward_delete", "del": return CGKeyCode(kVK_ForwardDelete)
        case "up": return CGKeyCode(kVK_UpArrow)
        case "down": return CGKeyCode(kVK_DownArrow)
        case "left": return CGKeyCode(kVK_LeftArrow)
        case "right": return CGKeyCode(kVK_RightArrow)
        case "home": return CGKeyCode(kVK_Home)
        case "end": return CGKeyCode(kVK_End)
        case "pageup", "page_up", "prior": return CGKeyCode(kVK_PageUp)
        case "pagedown", "page_down", "next": return CGKeyCode(kVK_PageDown)
        case "help", "insert": return CGKeyCode(kVK_Help)
        case "capslock", "caps_lock": return CGKeyCode(kVK_CapsLock)
        case "grave", "`": return CGKeyCode(kVK_ANSI_Grave)
        case "minus", "-": return CGKeyCode(kVK_ANSI_Minus)
        case "equal", "=": return CGKeyCode(kVK_ANSI_Equal)
        case "leftbracket", "[": return CGKeyCode(kVK_ANSI_LeftBracket)
        case "rightbracket", "]": return CGKeyCode(kVK_ANSI_RightBracket)
        case "backslash", "\\": return CGKeyCode(kVK_ANSI_Backslash)
        case "semicolon", ";": return CGKeyCode(kVK_ANSI_Semicolon)
        case "quote", "'": return CGKeyCode(kVK_ANSI_Quote)
        case "comma", ",": return CGKeyCode(kVK_ANSI_Comma)
        case "period", ".": return CGKeyCode(kVK_ANSI_Period)
        case "slash", "/": return CGKeyCode(kVK_ANSI_Slash)
        default: break
        }
        if t.hasPrefix("kp_"), t.count == 4, let digit = Int(t.suffix(1)) {
            let codes: [Int] = [kVK_ANSI_Keypad0, kVK_ANSI_Keypad1, kVK_ANSI_Keypad2, kVK_ANSI_Keypad3, kVK_ANSI_Keypad4,
                                kVK_ANSI_Keypad5, kVK_ANSI_Keypad6, kVK_ANSI_Keypad7, kVK_ANSI_Keypad8, kVK_ANSI_Keypad9]
            return CGKeyCode(codes[digit])
        }
        if t.count == 1, let scalar = t.unicodeScalars.first {
            switch scalar {
            case "a"..."z": return ansiLetter(Character(t))
            case "0"..."9": return ansiDigit(Character(t))
            default: return nil
            }
        }
        if t.count >= 2, t.hasPrefix("f"), let n = Int(t.dropFirst()), (1...20).contains(n) {
            let codes: [Int] = [kVK_F1, kVK_F2, kVK_F3, kVK_F4, kVK_F5, kVK_F6, kVK_F7, kVK_F8, kVK_F9, kVK_F10,
                                kVK_F11, kVK_F12, kVK_F13, kVK_F14, kVK_F15, kVK_F16, kVK_F17, kVK_F18, kVK_F19, kVK_F20]
            return CGKeyCode(codes[n - 1])
        }
        return nil
    }

    private static func ansiLetter(_ c: Character) -> CGKeyCode? {
        let map: [Character: Int] = [
            "a": kVK_ANSI_A, "s": kVK_ANSI_S, "d": kVK_ANSI_D, "f": kVK_ANSI_F, "h": kVK_ANSI_H,
            "g": kVK_ANSI_G, "z": kVK_ANSI_Z, "x": kVK_ANSI_X, "c": kVK_ANSI_C, "v": kVK_ANSI_V,
            "b": kVK_ANSI_B, "q": kVK_ANSI_Q, "w": kVK_ANSI_W, "e": kVK_ANSI_E, "r": kVK_ANSI_R,
            "y": kVK_ANSI_Y, "t": kVK_ANSI_T, "o": kVK_ANSI_O, "u": kVK_ANSI_U, "i": kVK_ANSI_I,
            "p": kVK_ANSI_P, "l": kVK_ANSI_L, "j": kVK_ANSI_J, "k": kVK_ANSI_K, "n": kVK_ANSI_N,
            "m": kVK_ANSI_M,
        ]
        return map[c].map { CGKeyCode($0) }
    }

    private static func ansiDigit(_ c: Character) -> CGKeyCode? {
        let map: [Character: Int] = [
            "1": kVK_ANSI_1, "2": kVK_ANSI_2, "3": kVK_ANSI_3, "4": kVK_ANSI_4, "5": kVK_ANSI_5,
            "6": kVK_ANSI_6, "7": kVK_ANSI_7, "8": kVK_ANSI_8, "9": kVK_ANSI_9, "0": kVK_ANSI_0,
        ]
        return map[c].map { CGKeyCode($0) }
    }
}

/// 输入合成：鼠标 / 键盘 / 拖拽 / 滚轮 / 按住。
///
/// 所有事件都通过注入的 `CUAEventPosting` 投递给目标进程（生产实现是
/// `CGEventPostToPid`），不写 HID tap：目标应用不需要是前台，内核也不会激活它。
/// 需要「辅助功能」权限；内核不模拟任何特权操作。
public final class CUAInput {
    public static let shared = CUAInput()

    private let poster: CUAEventPosting
    private let accessibilityCheck: () throws -> Void
    private let delay: (useconds_t) -> Void

    private var heldKeys: [CGKeyCode: (flags: CGEventFlags, pid: pid_t)] = [:]
    private var heldButton: (button: CGMouseButton, pid: pid_t)?

    public init(poster: CUAEventPosting = CUAPostToProcessEvents(),
                accessibilityCheck: @escaping () throws -> Void = { try CUAPermissions.requireAccessibility() },
                delay: @escaping (useconds_t) -> Void = { usleep($0) }) {
        self.poster = poster
        self.accessibilityCheck = accessibilityCheck
        self.delay = delay
    }

    private func source() -> CGEventSource? {
        CGEventSource(stateID: .hidSystemState)
    }

    public func requireAccessibility() throws {
        try accessibilityCheck()
    }

    /// 唯一投递出口：只进目标进程，不进 HID tap。
    private func post(_ event: CGEvent, to pid: pid_t) throws {
        try poster.post(event, toPid: pid)
    }

    // MARK: - 鼠标

    public func move(to point: CUAPoint, pid: pid_t, checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        guard let event = CGEvent(mouseEventSource: source(), mouseType: .mouseMoved,
                                  mouseCursorPosition: CGPoint(x: point.x, y: point.y), mouseButton: .left) else {
            throw CUAError.internalError("无法创建鼠标移动事件")
        }
        try post(event, to: pid)
        delay(20_000)
    }

    public func click(at point: CUAPoint, pid: pid_t, count: Int = 1, button: CGMouseButton = .left,
                      flags: CGEventFlags = [], checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        try move(to: point, pid: pid, checkpoint: checkpoint)
        let downType = mouseDownType(for: button)
        let upType = mouseUpType(for: button)
        let clicks = max(1, count)
        for clickIndex in 1...clicks {
            try checkpoint?()
            guard let down = CGEvent(mouseEventSource: source(), mouseType: downType,
                                     mouseCursorPosition: CGPoint(x: point.x, y: point.y), mouseButton: button),
                  let up = CGEvent(mouseEventSource: source(), mouseType: upType,
                                   mouseCursorPosition: CGPoint(x: point.x, y: point.y), mouseButton: button) else {
                throw CUAError.internalError("无法创建鼠标点击事件")
            }
            down.flags = flags
            up.flags = flags
            down.setIntegerValueField(.mouseEventClickState, value: Int64(clickIndex))
            up.setIntegerValueField(.mouseEventClickState, value: Int64(clickIndex))
            try post(down, to: pid)
            heldButton = (button, pid)
            delay(30_000)
            try post(up, to: pid)
            heldButton = nil
            try checkpoint?()
            if clickIndex < clicks { delay(90_000) }
        }
    }

    static func boundedDragParameters(steps: Int, durationMs: Int) -> (steps: Int, durationMs: Int) {
        (min(64, max(2, steps)), min(2_000, max(1, durationMs)))
    }

    public func drag(from: CUAPoint, to: CUAPoint, pid: pid_t, flags: CGEventFlags = [], steps: Int = 24,
                     durationMs: Int = 320, checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        try move(to: from, pid: pid, checkpoint: checkpoint)
        let bounded = Self.boundedDragParameters(steps: steps, durationMs: durationMs)
        guard let down = CGEvent(mouseEventSource: source(), mouseType: .leftMouseDown,
                                 mouseCursorPosition: CGPoint(x: from.x, y: from.y), mouseButton: .left) else {
            throw CUAError.internalError("无法创建拖拽按下事件")
        }
        var lastPoint = from
        defer {
            if heldButton != nil {
                if let up = CGEvent(mouseEventSource: source(), mouseType: .leftMouseUp,
                                    mouseCursorPosition: CGPoint(x: lastPoint.x, y: lastPoint.y),
                                    mouseButton: .left) {
                    up.flags = flags
                    try? post(up, to: pid)
                }
                heldButton = nil
            }
        }
        down.flags = flags
        try post(down, to: pid)
        heldButton = (.left, pid)
        let n = bounded.steps
        let sleepUs = useconds_t(bounded.durationMs * 1000 / n)
        for i in 1...n {
            try checkpoint?()
            let t = Double(i) / Double(n)
            let p = CGPoint(x: from.x + (to.x - from.x) * t, y: from.y + (to.y - from.y) * t)
            lastPoint = CUAPoint(x: p.x, y: p.y)
            guard let dragged = CGEvent(mouseEventSource: source(), mouseType: .leftMouseDragged,
                                        mouseCursorPosition: p, mouseButton: .left) else { continue }
            dragged.flags = flags
            try post(dragged, to: pid)
            delay(sleepUs)
        }
        try checkpoint?()
        lastPoint = to
        if let up = CGEvent(mouseEventSource: source(), mouseType: .leftMouseUp,
                            mouseCursorPosition: CGPoint(x: to.x, y: to.y), mouseButton: .left) {
            up.flags = flags
            try post(up, to: pid)
        }
        heldButton = nil
        try checkpoint?()
    }

    /// 滚动：`pages` 是「页」的概念，1 页 ≈ 800 像素。
    public func scroll(at point: CUAPoint?, pid: pid_t, direction: String, pages: Double,
                       checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        if let point { try move(to: point, pid: pid, checkpoint: checkpoint) }
        let amount = max(1.0, pages) * 800.0
        let dir = direction.lowercased()
        var wheel1: Int32 = 0
        var wheel2: Int32 = 0
        switch dir {
        case "up", "u": wheel1 = Int32(amount)
        case "down", "d": wheel1 = -Int32(amount)
        case "left", "l": wheel2 = Int32(amount)
        case "right", "r": wheel2 = -Int32(amount)
        default: throw CUAError.invalidArgument("direction 必须是 up/down/left/right")
        }
        guard let event = CGEvent(scrollWheelEvent2Source: source(), units: .pixel, wheelCount: 2, wheel1: wheel1, wheel2: wheel2, wheel3: 0) else {
            throw CUAError.internalError("无法创建滚轮事件")
        }
        try post(event, to: pid)
        delay(30_000)
        try checkpoint?()
    }

    // MARK: - 键盘

    public func press(_ keySpec: String, pid: pid_t, durationMs: Int = 40, flags extraFlags: CGEventFlags = [],
                      checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        let chord = try CUAKeyParser.parse(keySpec)
        let flags = chord.flags.union(extraFlags)
        if let keyCode = chord.keyCode {
            guard let down = CGEvent(keyboardEventSource: source(), virtualKey: keyCode, keyDown: true),
                  let up = CGEvent(keyboardEventSource: source(), virtualKey: keyCode, keyDown: false) else {
                throw CUAError.internalError("无法创建键盘事件")
            }
            down.flags = flags
            up.flags = flags
            try post(down, to: pid)
            delay(useconds_t(max(1, durationMs) * 1000))
            try post(up, to: pid)
        } else if let literal = chord.literal {
            try type(literal, pid: pid, flags: flags, checkpoint: checkpoint)
        } else {
            throw CUAError.invalidArgument("无法解析按键：\(keySpec)")
        }
        delay(20_000)
        try checkpoint?()
    }

    public func keyDown(_ keySpec: String, pid: pid_t, checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        let chord = try CUAKeyParser.parse(keySpec)
        guard let keyCode = chord.keyCode else { throw CUAError.invalidArgument("按住键只支持虚拟键：\(keySpec)") }
        heldKeys[keyCode] = (chord.flags, pid)
        guard let down = CGEvent(keyboardEventSource: source(), virtualKey: keyCode, keyDown: true) else {
            throw CUAError.internalError("无法创建键盘按下事件")
        }
        down.flags = chord.flags
        try post(down, to: pid)
    }

    public func keyUp(_ keySpec: String, pid: pid_t, checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        let chord = try CUAKeyParser.parse(keySpec)
        guard let keyCode = chord.keyCode else { throw CUAError.invalidArgument("松开键只支持虚拟键：\(keySpec)") }
        heldKeys.removeValue(forKey: keyCode)
        guard let up = CGEvent(keyboardEventSource: source(), virtualKey: keyCode, keyDown: false) else {
            throw CUAError.internalError("无法创建键盘松开事件")
        }
        up.flags = chord.flags
        try post(up, to: pid)
    }

    /// 直接输入文本（unicode 直塞，绕过输入法；中文可用，但不会出现候选词）。
    public func type(_ text: String, pid: pid_t, flags: CGEventFlags = [], checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try requireAccessibility()
        guard !text.isEmpty else { return }
        var buffer = Array(text)
        while !buffer.isEmpty {
            try checkpoint?()
            let chunk = Array(buffer.prefix(16))
            buffer.removeFirst(chunk.count)
            let piece = String(chunk)
            guard let down = CGEvent(keyboardEventSource: source(), virtualKey: 0, keyDown: true),
                  let up = CGEvent(keyboardEventSource: source(), virtualKey: 0, keyDown: false) else {
                throw CUAError.internalError("无法创建文本输入事件")
            }
            var units = Array(piece.utf16)
            down.flags = flags
            up.flags = flags
            down.keyboardSetUnicodeString(stringLength: units.count, unicodeString: &units)
            try post(down, to: pid)
            delay(8_000)
            try post(up, to: pid)
            delay(6_000)
            try checkpoint?()
        }
    }

    // MARK: - 释放

    /// 松开所有仍按住的键和鼠标键（异常中断时兜底）。投递目标就是当初按下的进程。
    public func releaseAll() {
        for (keyCode, held) in heldKeys {
            if let up = CGEvent(keyboardEventSource: source(), virtualKey: keyCode, keyDown: false) {
                up.flags = held.flags
                try? poster.post(up, toPid: held.pid)
            }
        }
        heldKeys.removeAll()
        if let heldButton {
            if let location = CGEvent(source: nil)?.location,
               let up = CGEvent(mouseEventSource: source(), mouseType: mouseUpType(for: heldButton.button),
                                mouseCursorPosition: location, mouseButton: heldButton.button) {
                try? poster.post(up, toPid: heldButton.pid)
            }
            self.heldButton = nil
        }
    }

    private func mouseDownType(for button: CGMouseButton) -> CGEventType {
        switch button {
        case .right: return .rightMouseDown
        case .center: return .otherMouseDown
        default: return .leftMouseDown
        }
    }

    private func mouseUpType(for button: CGMouseButton) -> CGEventType {
        switch button {
        case .right: return .rightMouseUp
        case .center: return .otherMouseUp
        default: return .leftMouseUp
        }
    }
}
