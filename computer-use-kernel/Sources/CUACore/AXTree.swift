import Foundation
import ApplicationServices

/// frame 归一化到 4pt 网格：截图抖动/亚像素误差不该让节点「换了身份」，也不该算成变化。
/// 4pt 与 `CUAService.validate` 的过期判定阈值保持一致。
func gridKey(_ value: Double) -> Int { Int((value / 4).rounded()) }

/// 树里一个节点：既保存给模型看的文本，也保存回去操作时需要的 AX 元素。
public struct AXNodeSnapshot {
    public let index: Int
    public let role: String
    public let subrole: String?
    /// 应用自己给的稳定标识（AXIdentifier）；有它时 diff 优先用它对齐节点。
    public let identifier: String?
    public let title: String?
    public let value: String?
    public let isSecure: Bool
    public let frame: CUARect?
    public let actions: [String]
    public let enabled: Bool?
    public let focused: Bool?
    public let childCount: Int
    public let depth: Int
    public let parentIndex: Int?
    public let element: AXElement

    public init(index: Int, role: String, subrole: String? = nil, identifier: String? = nil,
                title: String? = nil, value: String? = nil,
                isSecure: Bool = false,
                frame: CUARect? = nil, actions: [String] = [], enabled: Bool? = nil, focused: Bool? = nil,
                childCount: Int = 0, depth: Int = 0, parentIndex: Int? = nil, element: AXElement) {
        self.index = index
        self.role = role
        self.subrole = subrole
        self.identifier = identifier
        self.title = title
        self.value = value
        self.isSecure = isSecure
        self.frame = frame
        self.actions = actions
        self.enabled = enabled
        self.focused = focused
        self.childCount = childCount
        self.depth = depth
        self.parentIndex = parentIndex
        self.element = element
    }

    /// 用于 diff 的「内容指纹」（不含 index，也不含 frame）：
    /// 列表插入一行时后面所有行的 frame 都会下移，但内容没变，不该算成变化。
    public var signature: String {
        var parts = [role]
        if let subrole { parts.append(subrole) }
        if let title { parts.append("t:" + title) }
        if let value { parts.append("v:" + value) }
        if isSecure { parts.append("secure") }
        if let enabled { parts.append("e:\(enabled)") }
        if !actions.isEmpty { parts.append("a:" + actions.joined(separator: "+")) }
        parts.append("c:\(childCount)")
        return parts.joined(separator: "|")
    }

    /// 给模型看的一行。
    public func line() -> String {
        var s = "[\(index)] \(role)"
        if let subrole, !subrole.isEmpty { s += "/\(subrole.replacingOccurrences(of: "AX", with: ""))" }
        if isSecure {
            s += " [secure]"
        } else if let title, !title.isEmpty {
            s += " \"\(Self.clip(title, 80))\""
        } else if let value, !value.isEmpty {
            s += " value=\"\(Self.clip(value, 120))\""
        }
        if !isSecure, let title, !title.isEmpty, let value, !value.isEmpty, value != title {
            s += " value=\"\(Self.clip(value, 80))\""
        }
        if let frame {
            s += " @\(Int(frame.x)),\(Int(frame.y)) \(Int(frame.width))x\(Int(frame.height))"
        }
        if enabled == false { s += " disabled" }
        if focused == true { s += " focused" }
        if childCount > 0 { s += " children=\(childCount)" }
        if !actions.isEmpty { s += " actions=[\(actions.joined(separator: " "))]" }
        return s
    }

    static func clip(_ s: String, _ n: Int) -> String {
        let collapsed = s.replacingOccurrences(of: "\n", with: "⏎").replacingOccurrences(of: "\t", with: " ")
        return collapsed.count <= n ? collapsed : String(collapsed.prefix(n)) + "…"
    }
}

/// 一次「应用状态」快照：整棵树 + 索引 → 元素映射 + 窗口/截图元数据。
public struct AXSnapshot {
    public let appName: String
    public let bundleID: String?
    public let pid: pid_t
    public let windowTitle: String?
    public let windowFrame: CUARect?
    public let windowNumber: Int?
    public let scale: Double
    public let nodes: [AXNodeSnapshot]
    public let capturedAt: Date
    public let screenshotPath: String?
    public let screenshotWidth: Int?
    public let screenshotHeight: Int?

    private let indexMap: [Int: AXNodeSnapshot]

    public init(appName: String, bundleID: String?, pid: pid_t, windowTitle: String?, windowFrame: CUARect?,
                windowNumber: Int?, scale: Double, nodes: [AXNodeSnapshot], capturedAt: Date = Date(),
                screenshotPath: String? = nil, screenshotWidth: Int? = nil, screenshotHeight: Int? = nil) {
        self.appName = appName
        self.bundleID = bundleID
        self.pid = pid
        self.windowTitle = windowTitle
        self.windowFrame = windowFrame
        self.windowNumber = windowNumber
        self.scale = scale
        self.nodes = nodes
        self.capturedAt = capturedAt
        self.screenshotPath = screenshotPath
        self.screenshotWidth = screenshotWidth
        self.screenshotHeight = screenshotHeight
        var map: [Int: AXNodeSnapshot] = [:]
        for n in nodes { map[n.index] = n }
        self.indexMap = map
    }

    public func node(_ index: Int) -> AXNodeSnapshot? { indexMap[index] }

    public func element(_ index: Int) -> AXElement? { indexMap[index]?.element }

    public func text(maxDepth: Int = 30, maxChars: Int = 80_000) -> String {
        var out: [String] = []
        var size = 0
        for node in nodes where node.depth <= maxDepth {
            let line = String(repeating: "  ", count: min(node.depth, 20)) + node.line()
            if size + line.count > maxChars {
                out.append("…（文本超过 \(maxChars) 字符，已截断；用 query 参数缩小范围）")
                break
            }
            out.append(line)
            size += line.count + 1
        }
        return out.joined(separator: "\n")
    }

    /// 无变化时给模型看的固定一句话（照契约文案）。
    public static func noChangeMessage(appName: String) -> String {
        "There has been no change in the accessibility tree for \(appName)."
    }

    /// 节点身份 key（只用于 diff 对齐，不参与元素索引——索引每次快照重新分配）。
    /// 优先级：AXIdentifier → (role,subrole,title) → 归一化 frame → (role,文本,深度路径)。
    /// 有标题时不再把 frame 拼进 key：插入一行会让后面各行的 frame 平移，但身份没变。
    /// 没有标题可用时（图标按钮这类）才用归一化到 4pt 的 frame 兜底，容忍亚像素抖动。
    public func identityKey(for node: AXNodeSnapshot) -> String {
        if let identifier = node.identifier?.trimmingCharacters(in: .whitespaces), !identifier.isEmpty {
            return "id:\(identifier)"
        }
        let title = node.title ?? ""
        if !title.isEmpty {
            return "t:\(node.role)|\(node.subrole ?? "")|\(title)"
        }
        if let frame = node.frame, !frame.isEmpty {
            let f = "\(gridKey(frame.x)),\(gridKey(frame.y)),\(gridKey(frame.width)),\(gridKey(frame.height))"
            return "k:\(node.role)|\(node.subrole ?? "")|\(f)"
        }
        let text = node.value ?? ""
        return "p:\(node.role)|\(AXNodeSnapshot.clip(text, 60))|\(depthPath(of: node))"
    }

    /// 从根到该节点的祖先角色链（不含自身），第三级 key 用它区分结构位置。
    private func depthPath(of node: AXNodeSnapshot) -> String {
        var parts: [String] = []
        var cursor = node.parentIndex
        var guardCount = 0
        while let index = cursor, guardCount < 64, let parent = indexMap[index] {
            parts.append(parent.role)
            cursor = parent.parentIndex
            guardCount += 1
        }
        return parts.reversed().joined(separator: ">")
    }

    /// 最长公共子序列：返回按新下标升序的 (旧下标, 新下标) 对。
    public static func longestCommonSubsequence(_ a: [String], _ b: [String]) -> [(old: Int, new: Int)] {
        guard !a.isEmpty, !b.isEmpty else { return [] }
        // 3000×3000 的 DP 表约 36 MB；超大快照退回「同下标同 key」的保守对齐。
        if a.count * b.count > 4_000_000 {
            return (0..<min(a.count, b.count)).compactMap { i in a[i] == b[i] ? (i, i) : nil }
        }
        let width = b.count + 1
        var table = [Int32](repeating: 0, count: (a.count + 1) * width)
        for i in stride(from: a.count - 1, through: 0, by: -1) {
            for j in stride(from: b.count - 1, through: 0, by: -1) {
                table[i * width + j] = a[i] == b[j]
                    ? table[(i + 1) * width + j + 1] + 1
                    : max(table[(i + 1) * width + j], table[i * width + j + 1])
            }
        }
        var pairs: [(old: Int, new: Int)] = []
        var i = 0
        var j = 0
        while i < a.count, j < b.count {
            if a[i] == b[j] {
                pairs.append((i, j))
                i += 1
                j += 1
            } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
                i += 1
            } else {
                j += 1
            }
        }
        return pairs
    }

    /// 只输出变化的部分，按节点身份（LCS）对齐：`+` 新增 / `-` 删除 / `~` 同一节点内容变了。
    /// 上一帧为 nil 时输出全量。
    public func diff(against previous: AXSnapshot?, maxDepth: Int = 30) -> (text: String, changed: Int) {
        guard let previous else { return (text(maxDepth: maxDepth), nodes.count) }

        let oldKeys = previous.nodes.map { previous.identityKey(for: $0) }
        let newKeys = nodes.map { identityKey(for: $0) }
        let matches = Self.longestCommonSubsequence(oldKeys, newKeys)

        var lines: [String] = []
        var changed = 0
        var unchanged = 0

        func indent(_ depth: Int) -> String { String(repeating: "  ", count: min(depth, 20)) }
        func emitRemoved(_ node: AXNodeSnapshot) {
            guard node.depth <= maxDepth else { return }
            lines.append(indent(node.depth) + "- " + node.line())
            changed += 1
        }
        func emitAdded(_ node: AXNodeSnapshot) {
            guard node.depth <= maxDepth else { return }
            lines.append(indent(node.depth) + "+ " + node.line())
            changed += 1
        }

        var matchIndex = 0
        var oldCursor = 0
        for (newIndex, node) in nodes.enumerated() {
            let match = matchIndex < matches.count && matches[matchIndex].new == newIndex ? matches[matchIndex] : nil
            // 下一个匹配点之前的旧节点都是「被删掉的」；没有更多匹配时才一路扫到旧树末尾。
            let oldBoundary = matchIndex < matches.count ? matches[matchIndex].old : previous.nodes.count
            // 新树这个位置之前、没被 LCS 匹配上的旧节点 = 被删掉的。
            while oldCursor < oldBoundary {
                emitRemoved(previous.nodes[oldCursor])
                oldCursor += 1
            }
            if let match {
                oldCursor = match.old + 1
                matchIndex += 1
                if previous.nodes[match.old].signature != node.signature {
                    guard node.depth <= maxDepth else { continue }
                    lines.append(indent(node.depth) + "~ " + node.line())
                    changed += 1
                } else {
                    unchanged += 1
                }
            } else {
                emitAdded(node)
            }
        }
        // 新树末尾之后剩下的旧节点 = 被删掉的。
        while oldCursor < previous.nodes.count {
            emitRemoved(previous.nodes[oldCursor])
            oldCursor += 1
        }

        guard changed > 0 else { return (Self.noChangeMessage(appName: appName), 0) }
        var text = lines.joined(separator: "\n")
        if unchanged > 0 { text += "\n…（另有 \(unchanged) 个节点未变化）" }
        return (text, changed)
    }
}

/// 把一棵 AX 树采样成快照：
/// 1) 递归收集受深度/节点数限制的原始树；
/// 2) 后序剪枝，只保留「有意义」的节点（有标题/值/动作/交互角色，或有被保留的孩子）；
/// 3) 前序分配连续索引，记录 parent。
public struct AXTreeBuilder {
    public var maxDepth: Int
    public var maxNodes: Int
    public var query: String?
    /// 只保留窗口可见矩形内的节点（滚出视口的行会从树里消失，和截图保持一致）。
    public var visibleOnly: Bool
    public var checkpoint: CUACheckpoint?

    public init(maxDepth: Int = 40, maxNodes: Int = 3000, query: String? = nil,
                visibleOnly: Bool = true, checkpoint: CUACheckpoint? = nil) {
        self.maxDepth = maxDepth
        self.maxNodes = maxNodes
        self.query = query
        self.visibleOnly = visibleOnly
        self.checkpoint = checkpoint
    }

    private final class RawNode {
        let element: AXElement
        let depth: Int
        let security: CUASecureAssessment
        let safeTitle: String?
        let safeValue: String?
        var children: [RawNode] = []
        init(element: AXElement, depth: Int) {
            self.element = element
            self.depth = depth
            let security = element.secureAssessment()
            self.security = security
            self.safeTitle = security.isSecure ? nil : element.title
            self.safeValue = security.isSecure ? "[secure]" : element.valueString
        }
    }

    public func build(window: AXElement, appName: String, bundleID: String?, pid: pid_t, scale: Double,
                      windowNumber: Int?, screenshotPath: String? = nil,
                      screenshotWidth: Int? = nil, screenshotHeight: Int? = nil) throws -> AXSnapshot {
        try checkpoint?()
        var budget = maxNodes
        let needle = query?.lowercased()
        let windowFrame = window.frame()

        func collect(_ el: AXElement, depth: Int) throws -> RawNode? {
            try checkpoint?()
            if depth > maxDepth || budget <= 0 { return nil }
            if el.isHidden == true { return nil }
            budget -= 1
            let node = RawNode(element: el, depth: depth)
            if depth < maxDepth {
                for child in el.children() {
                    if let c = try collect(child, depth: depth + 1) { node.children.append(c) }
                }
            }
            return node
        }

        func matches(_ el: AXElement) -> Bool {
            guard let needle, !needle.isEmpty else { return true }
            let security = el.secureAssessment()
            let hay = [
                security.isSecure ? nil : el.title,
                security.isSecure ? "[secure]" : el.valueString,
                security.isSecure ? nil : el.descriptionText,
                el.role,
                el.subrole,
            ]
                .compactMap { $0 }.joined(separator: " ").lowercased()
            return hay.contains(needle)
        }

        func prune(_ node: RawNode) throws -> RawNode? {
            try checkpoint?()
            if visibleOnly, let windowFrame, let frame = node.element.frame(), !frame.isEmpty,
               !windowFrame.cgRect.insetBy(dx: -2, dy: -2).intersects(frame.cgRect) {
                return nil
            }
            var kept: [RawNode] = []
            for child in node.children {
                if let c = try prune(child) { kept.append(c) }
            }
            node.children = kept
            // 把「没有名字、没有动作、只有一个孩子」的包装层折叠掉（WebKit/Electron 常见），
            // 否则树里一半节点是纯容器。
            if kept.count == 1, !node.security.isSecure, !node.element.isInteresting(),
               (node.safeTitle ?? "").isEmpty, (node.safeValue ?? "").isEmpty,
               node.element.actions().isEmpty {
                return kept[0]
            }
            let interesting = node.security.isSecure || node.element.isInteresting() || !kept.isEmpty
            guard interesting else { return nil }
            guard matches(node.element) || !kept.isEmpty else { return nil }
            return node
        }

        guard let rawRoot = try collect(window, depth: 0), let root = try prune(rawRoot) else {
            return AXSnapshot(appName: appName, bundleID: bundleID, pid: pid,
                              windowTitle: window.title, windowFrame: window.frame(),
                              windowNumber: windowNumber, scale: scale, nodes: [],
                              screenshotPath: screenshotPath,
                              screenshotWidth: screenshotWidth, screenshotHeight: screenshotHeight)
        }

        var nodes: [AXNodeSnapshot] = []
        var counter = 0
        func flatten(_ node: RawNode, parent: Int?) throws {
            try checkpoint?()
            let index = counter
            counter += 1
            let el = node.element
            nodes.append(AXNodeSnapshot(
                index: index,
                role: el.role,
                subrole: el.subrole,
                // secure 元素不把标识写进快照：标识可能暗示字段用途，diff 改用 frame 兜底。
                identifier: node.security.isSecure ? nil : el.identifier,
                title: node.safeTitle,
                value: node.safeValue,
                isSecure: node.security.isSecure,
                frame: el.frame(),
                actions: el.actions(),
                enabled: el.isEnabled,
                focused: el.isFocused,
                childCount: node.children.count,
                depth: node.depth,
                parentIndex: parent,
                element: el
            ))
            for child in node.children { try flatten(child, parent: index) }
        }
        try flatten(root, parent: nil)
        try checkpoint?()

        return AXSnapshot(appName: appName, bundleID: bundleID, pid: pid,
                          windowTitle: window.title, windowFrame: window.frame(),
                          windowNumber: windowNumber, scale: scale, nodes: nodes,
                          screenshotPath: screenshotPath,
                          screenshotWidth: screenshotWidth, screenshotHeight: screenshotHeight)
    }
}
