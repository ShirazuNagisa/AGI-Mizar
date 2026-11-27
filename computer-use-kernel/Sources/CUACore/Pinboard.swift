import Foundation
import AppKit

public enum PasteFormat: String {
    case text
    case markdown
    case html
}

public enum CUAPasteboardRestorePolicy {
    /// Restore only if the pasteboard still has the exact changeCount produced
    /// by our write. Any user/other-app write advances changeCount and wins.
    public static func shouldRestore(
        restoreRequested: Bool,
        ownedChangeCount: Int,
        currentChangeCount: Int
    ) -> Bool {
        restoreRequested && ownedChangeCount == currentChangeCount
    }
}

/// 剪贴板：写入时同时给出多种表示（纯文本 / Markdown / HTML），
/// 让目标应用自己挑（跟 ChatGPT 的 `paste(text, {format})` 一致）。
public enum CUAPinboard {

    public typealias Snapshot = [[NSPasteboard.PasteboardType: Data]]

    public static func readText() -> String? {
        NSPasteboard.general.string(forType: .string)
    }

    public static var changeCount: Int {
        NSPasteboard.general.changeCount
    }

    public static func readHTML() -> String? {
        guard let data = NSPasteboard.general.data(forType: .html) else { return nil }
        return String(data: data, encoding: .utf8)
    }

    /// 把文本放进剪贴板。markdown 时同时提供 HTML（简单转换：段落 + 代码块），
    /// 目标应用支持富文本就会贴成富文本，否则退回纯文本。
    @discardableResult
    public static func write(text: String, format: PasteFormat = .text) -> Bool {
        let pb = NSPasteboard.general
        pb.clearContents()
        pb.setString(text, forType: .string)
        switch format {
        case .text:
            return true
        case .markdown:
            let html = markdownToHTML(text)
            pb.setString(html, forType: .html)
            return true
        case .html:
            pb.setString(text, forType: .html)
            return true
        }
    }

    /// 备份当前剪贴板（只备份文本/HTML 两种常见类型）。
    public static func snapshot() -> Snapshot {
        let pb = NSPasteboard.general
        var items: Snapshot = []
        for type in [NSPasteboard.PasteboardType.string, .html] {
            if let data = pb.data(forType: type) { items.append([type: data]) }
        }
        return items
    }

    public static func restore(_ snapshot: Snapshot) {
        let pb = NSPasteboard.general
        pb.clearContents()
        guard !snapshot.isEmpty else { return }
        let types = snapshot.flatMap { $0.keys }
        guard !types.isEmpty else { return }
        pb.declareTypes(types, owner: nil)
        for item in snapshot {
            for (type, data) in item { pb.setData(data, forType: type) }
        }
    }

    /// 极简 Markdown → HTML：只处理段落/换行/代码块/行内代码，够粘贴用。
    public static func markdownToHTML(_ markdown: String) -> String {
        let escaped = markdown
            .replacingOccurrences(of: "&", with: "&amp;")
            .replacingOccurrences(of: "<", with: "&lt;")
            .replacingOccurrences(of: ">", with: "&gt;")
        var html = "<html><body>"
        var inCode = false
        for line in escaped.components(separatedBy: "\n") {
            if line.hasPrefix("```") {
                html += inCode ? "</pre>" : "<pre>"
                inCode.toggle()
                continue
            }
            if inCode {
                html += line + "\n"
            } else if line.trimmingCharacters(in: .whitespaces).isEmpty {
                html += "<p></p>"
            } else {
                html += "<p>" + inlineCode(line) + "</p>"
            }
        }
        if inCode { html += "</pre>" }
        html += "</body></html>"
        return html
    }

    private static func inlineCode(_ line: String) -> String {
        var result = ""
        var rest = Substring(line)
        while let start = rest.firstIndex(of: "`"), let end = rest[start...].dropFirst().firstIndex(of: "`") {
            result += rest[..<start]
            let code = rest[rest.index(after: start)..<end]
            result += "<code>" + code + "</code>"
            rest = rest[rest.index(after: end)...]
        }
        result += rest
        return result
    }
}
