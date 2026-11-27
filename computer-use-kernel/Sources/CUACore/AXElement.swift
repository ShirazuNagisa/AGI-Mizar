import Foundation
import ApplicationServices
import CoreGraphics

/// AX 元素（Accessibility）的薄封装：只做取值/设值/动作/子树，不含任何策略。
public final class AXElement {
    public let raw: AXUIElement

    public init(_ raw: AXUIElement) { self.raw = raw }

    public static func application(pid: pid_t) -> AXElement {
        AXElement(AXUIElementCreateApplication(pid))
    }

    public static func systemWide() -> AXElement {
        AXElement(AXUIElementCreateSystemWide())
    }

    /// 系统级当前焦点元素。
    public static func focused() -> AXElement? {
        let system = AXUIElementCreateSystemWide()
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(system, kAXFocusedUIElementAttribute as CFString, &value) == .success,
              let value, CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return AXElement(value as! AXUIElement)
    }

    // MARK: - 取值

    public func attribute(_ name: String) -> CFTypeRef? {
        var value: CFTypeRef?
        guard AXUIElementCopyAttributeValue(raw, name as CFString, &value) == .success else { return nil }
        return value
    }

    public func attributeNames() -> [String]? {
        var names: CFArray?
        guard AXUIElementCopyAttributeNames(raw, &names) == .success,
              let names = names as? [String] else {
            return nil
        }
        return names
    }

    public func string(_ name: String) -> String? {
        if let s = attribute(name) as? String { return s }
        if let n = attribute(name) as? NSNumber { return n.stringValue }
        return nil
    }

    public func number(_ name: String) -> Double? {
        if let n = attribute(name) as? NSNumber { return n.doubleValue }
        return nil
    }

    public func bool(_ name: String) -> Bool? {
        attribute(name) as? Bool
    }

    public func element(_ name: String) -> AXElement? {
        guard let value = attribute(name), CFGetTypeID(value) == AXUIElementGetTypeID() else { return nil }
        return AXElement(value as! AXUIElement)
    }

    public func elements(_ name: String) -> [AXElement] {
        guard let values = attribute(name) as? [AXUIElement] else { return [] }
        return values.map(AXElement.init)
    }

    public func children() -> [AXElement] { elements(kAXChildrenAttribute) }

    /// 父节点（向祖先方向走，用于找所属的 AXScrollArea）。
    public var parent: AXElement? { element(kAXParentAttribute) }

    /// 从当前节点向上找第一个满足条件的祖先（含自身）。
    public func firstAncestor(where predicate: (AXElement) -> Bool, limit: Int = 12) -> AXElement? {
        var current: AXElement? = self
        var depth = 0
        while let node = current, depth < limit {
            if predicate(node) { return node }
            current = node.parent
            depth += 1
        }
        return nil
    }

    // MARK: - 常用字段

    public var role: String { string(kAXRoleAttribute) ?? "AXUnknown" }
    public var subrole: String? { string(kAXSubroleAttribute) }
    public var title: String? { string(kAXTitleAttribute) }
    public var descriptionText: String? { string(kAXDescriptionAttribute) }
    public var helpText: String? { string(kAXHelpAttribute) }
    public var identifier: String? { string("AXIdentifier") }

    public func secureAssessment() -> CUASecureAssessment {
        let names = attributeNames()
        var known: [String: Bool?] = [:]
        for name in [
            "AXSecure", "AXIsSecure", "AXProtectedContent", "AXIsProtected", "AXProtected",
        ] where names?.contains(name) == true {
            if let number = attribute(name) as? NSNumber {
                known[name] = number.boolValue
            } else if let bool = attribute(name) as? Bool {
                known[name] = bool
            } else {
                known[name] = nil
            }
        }
        return CUASecureField.classify(
            role: role,
            subrole: subrole,
            attributeNames: names,
            knownAttributeValues: known
        )
    }

    public var isSecure: Bool { secureAssessment().isSecure }
    public var safeTitle: String? { isSecure ? nil : title }
    public var safeDescriptionText: String? { isSecure ? nil : descriptionText }

    private func rawValueString() -> String? {
        guard let value = attribute(kAXValueAttribute) else { return nil }
        if let s = value as? String { return s }
        if let n = value as? NSNumber { return n.stringValue }
        if let a = value as? [Any] {
            let parts = a.compactMap { item -> String? in
                if let s = item as? String { return s }
                if let n = item as? NSNumber { return n.stringValue }
                return nil
            }
            return parts.isEmpty ? nil : parts.joined(separator: ",")
        }
        return nil
    }

    /// 文本/控件的值。先判定 secure，再读取 AXValue；secure 节点固定返回 `[secure]`。
    public var valueString: String? {
        if isSecure { return "[secure]" }
        return rawValueString()
    }

    public var isEnabled: Bool? { bool(kAXEnabledAttribute) }
    public var isFocused: Bool? { bool(kAXFocusedAttribute) }
    public var isSelected: Bool? { bool(kAXSelectedAttribute) }
    public var isHidden: Bool? { bool(kAXHiddenAttribute) }

    /// 屏幕坐标（point），左上角原点。
    public func frame() -> CUARect? {
        let p = CUAGeometry.point(from: attribute(kAXPositionAttribute))
        let s = CUAGeometry.size(from: attribute(kAXSizeAttribute))
        guard let p, let s else { return nil }
        return CUARect(x: Double(p.x), y: Double(p.y), width: Double(s.width), height: Double(s.height))
    }

    public func actions() -> [String] {
        var names: CFArray?
        guard AXUIElementCopyActionNames(raw, &names) == .success, let names = names as? [String] else { return [] }
        // 有些应用把 ObjC 调试串塞进 action 名（"Name:… Target:0x0 Selector:(null)"），
        // 这类东西对模型只是噪音，过滤掉。
        var seen = Set<String>()
        return names.filter { name in
            guard !name.contains("Target:"), name.count <= 48 else { return false }
            return seen.insert(name).inserted
        }
    }

    // MARK: - 操作

    @discardableResult
    public func perform(_ action: String) -> Bool {
        AXUIElementPerformAction(raw, action as CFString) == .success
    }

    @discardableResult
    public func set(_ name: String, _ value: CFTypeRef) -> Bool {
        AXUIElementSetAttributeValue(raw, name as CFString, value) == .success
    }

    public func focus() -> Bool {
        if set(kAXFocusedAttribute, kCFBooleanTrue) { return true }
        return perform(kAXRaiseAction)
    }

    public func raise() -> Bool { perform(kAXRaiseAction) }

    /// 元素是否值得出现在给模型看的树里（过滤纯装饰、零尺寸节点）。
    public func isInteresting() -> Bool {
        if isHidden == true { return false }
        if let f = frame(), f.isEmpty { return false }
        if isSecure { return true }
        if title?.isEmpty == false || valueString?.isEmpty == false || descriptionText?.isEmpty == false { return true }
        if !actions().isEmpty { return true }
        switch role {
        case "AXButton", "AXTextField", "AXTextArea", "AXStaticText", "AXLink", "AXCheckBox", "AXRadioButton",
             "AXPopUpButton", "AXMenuItem", "AXRow", "AXCell", "AXTab", "AXSlider", "AXComboBox", "AXSearchField",
             "AXImage", "AXList", "AXTable", "AXOutline", "AXScrollArea", "AXWindow", "AXSheet", "AXDialog":
            return true
        default:
            return false
        }
    }

    /// 元素的可访问名（用于日志/匹配）：标题 → 描述 → 值 → 角色。
    public var displayName: String {
        if isSecure { return "[secure]" }
        for candidate in [title, descriptionText, valueString] {
            if let candidate, !candidate.isEmpty { return candidate }
        }
        return role
    }
}

extension AXElement: Hashable {
    public static func == (lhs: AXElement, rhs: AXElement) -> Bool {
        CFEqual(lhs.raw, rhs.raw)
    }
    public func hash(into hasher: inout Hasher) {
        hasher.combine(CFHash(raw))
    }
}
