import Foundation
import AppKit
import ApplicationServices

public enum TextSelectionMode: String {
    case text
    case cursorBefore = "cursor_before"
    case cursorAfter = "cursor_after"
}

/// 文本类操作：设值、按文本选中、粘贴。
public enum CUAText {
    public static let maxPasteUTF8Bytes = 1_048_576

    /// 直接写 AXValue；控件不支持写值时，退回「聚焦 + 全选 + 输入」。
    /// 退化路径的合成键同样只投递给 `pid`，不会激活应用；`prepareKeyboard` 在退化
    /// 路径第一次投递按键前调用（内核用它建立目标进程的 key window）。
    public static func setValue(element: AXElement, value: String, pid: pid_t,
                                input: CUAInput = .shared,
                                prepareKeyboard: (() throws -> Void)? = nil,
                                checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try CUASecureField.requireMutable(element: element, operation: "set_value")
        if element.set(kAXValueAttribute, value as CFString) { return }
        try checkpoint?()
        guard element.focus() else {
            throw CUAError.actionUnsupported("setValue", role: element.role)
        }
        usleep(80_000)
        try checkpoint?()
        try prepareKeyboard?()
        try input.press("cmd+a", pid: pid, checkpoint: checkpoint)
        try input.type(value, pid: pid, checkpoint: checkpoint)
        try checkpoint?()
    }

    /// 在元素里选中一段文本（或把光标放到它前面/后面）。
    /// `text` 必须与 AX 树里看到的完全一致；不唯一时用 prefix/suffix 消歧。
    @discardableResult
    public static func selectText(element: AXElement, text: String, prefix: String? = nil,
                                  suffix: String? = nil, mode: TextSelectionMode = .text,
                                  checkpoint: CUACheckpoint? = nil) throws -> CFRange {
        try checkpoint?()
        try CUASecureField.requireMutable(element: element, operation: "select_text")
        guard let value = element.valueString else {
            throw CUAError.actionUnsupported("selectText", role: element.role)
        }
        let candidates = matchRanges(in: value, text: text, prefix: prefix, suffix: suffix)
        guard let first = candidates.first else {
            throw CUAError.invalidArgument("元素文本里找不到要选中的片段（可能被截断或换了行）")
        }
        if candidates.count > 1 {
            throw CUAError.invalidArgument("文本里有 \(candidates.count) 处匹配，请用 prefix/suffix 指定唯一位置")
        }
        let utf16Range = NSRange(first, in: value)
        var cfRange = CFRange(location: utf16Range.location, length: utf16Range.length)
        switch mode {
        case .text:
            break
        case .cursorBefore:
            cfRange = CFRange(location: utf16Range.location, length: 0)
        case .cursorAfter:
            cfRange = CFRange(location: utf16Range.location + utf16Range.length, length: 0)
        }
        try checkpoint?()
        guard element.focus() else { throw CUAError.actionUnsupported("focus", role: element.role) }
        guard let axValue = CUAGeometry.axValue(cfRange),
              element.set(kAXSelectedTextRangeAttribute, axValue) else {
            throw CUAError.actionUnsupported("AXSelectedTextRange", role: element.role)
        }
        try checkpoint?()
        return cfRange
    }

    /// 粘贴：先把文本放进剪贴板，再按 Cmd+V；默认恢复原剪贴板内容。
    /// 合成键只投递给 `pid`，不会激活应用。
    public static func paste(element: AXElement, text: String, pid: pid_t,
                             format: PasteFormat = .text,
                             restoreClipboard: Bool = true,
                             input: CUAInput = .shared,
                             prepare: (() throws -> Void)? = nil,
                             checkpoint: CUACheckpoint? = nil) throws {
        try checkpoint?()
        try CUASecureField.requireMutable(element: element, operation: "paste")
        guard text.utf8.count <= maxPasteUTF8Bytes else {
            throw CUAError.invalidArgument("paste 文本超过 \(maxPasteUTF8Bytes) UTF-8 bytes 上限")
        }
        let backup = restoreClipboard ? CUAPinboard.snapshot() : []
        var ownedChangeCount: Int?
        defer {
            if restoreClipboard {
                // The target app consumes the pasteboard asynchronously. This
                // defer is the only restore path, including cancellation/error.
                usleep(250_000)
                if let ownedChangeCount,
                   CUAPasteboardRestorePolicy.shouldRestore(
                       restoreRequested: true,
                       ownedChangeCount: ownedChangeCount,
                       currentChangeCount: CUAPinboard.changeCount
                   ) {
                    CUAPinboard.restore(backup)
                }
            }
        }
        guard CUAPinboard.write(text: text, format: format) else {
            throw CUAError.internalError("写剪贴板失败")
        }
        ownedChangeCount = CUAPinboard.changeCount
        try checkpoint?()
        // 有些控件不能被 focused，那就直接对当前焦点粘贴
        _ = element.focus()
        usleep(60_000)
        // 焦点回读确认：粘贴前必须确认焦点真的在这个元素上，否则失败关闭。
        try prepare?()
        try checkpoint?()
        try input.press("cmd+v", pid: pid, checkpoint: checkpoint)
        try checkpoint?()
    }

    /// 在字符串里找所有完整匹配，带 prefix/suffix 消歧。
    public static func matchRanges(in haystack: String, text: String, prefix: String?, suffix: String?) -> [Range<String.Index>] {
        guard !text.isEmpty else { return [] }
        var result: [Range<String.Index>] = []
        var searchStart = haystack.startIndex
        while let found = haystack.range(of: text, range: searchStart..<haystack.endIndex) {
            var ok = true
            if let prefix, !prefix.isEmpty {
                let windowStart = haystack.index(found.lowerBound, offsetBy: -prefix.count, limitedBy: haystack.startIndex) ?? haystack.startIndex
                let before = haystack[windowStart..<found.lowerBound]
                ok = ok && before.hasSuffix(prefix)
            }
            if ok, let suffix, !suffix.isEmpty {
                let windowEnd = haystack.index(found.upperBound, offsetBy: suffix.count, limitedBy: haystack.endIndex) ?? haystack.endIndex
                let after = haystack[found.upperBound..<windowEnd]
                ok = ok && after.hasPrefix(suffix)
            }
            if ok { result.append(found) }
            searchStart = found.upperBound
        }
        return result
    }
}
