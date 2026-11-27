import Foundation

/// 极简 JSON 值：MCP 的消息体只需要这些形态，用不到第三方库。
public enum JSONValue: Codable {
    case null
    case bool(Bool)
    case number(Double)
    case string(String)
    case array([JSONValue])
    case object([String: JSONValue])

    public init(from decoder: Decoder) throws {
        let container = try decoder.singleValueContainer()
        if container.decodeNil() { self = .null; return }
        if let b = try? container.decode(Bool.self) { self = .bool(b); return }
        if let n = try? container.decode(Double.self) { self = .number(n); return }
        if let s = try? container.decode(String.self) { self = .string(s); return }
        if let a = try? container.decode([JSONValue].self) { self = .array(a); return }
        if let o = try? container.decode([String: JSONValue].self) { self = .object(o); return }
        throw DecodingError.dataCorruptedError(in: container, debugDescription: "不支持的 JSON 值")
    }

    public func encode(to encoder: Encoder) throws {
        var container = encoder.singleValueContainer()
        switch self {
        case .null: try container.encodeNil()
        case .bool(let b): try container.encode(b)
        case .number(let n): try container.encode(n)
        case .string(let s): try container.encode(s)
        case .array(let a): try container.encode(a)
        case .object(let o): try container.encode(o)
        }
    }

    public subscript(key: String) -> JSONValue? {
        if case .object(let o) = self { return o[key] }
        return nil
    }

    public var stringValue: String? {
        if case .string(let s) = self { return s }
        if case .number(let n) = self { return n == n.rounded() ? String(Int(n)) : String(n) }
        return nil
    }

    public var numberValue: Double? {
        if case .number(let n) = self { return n }
        if case .string(let s) = self { return Double(s) }
        return nil
    }

    public var intValue: Int? { numberValue.map { Int($0) } }

    public var boolValue: Bool? {
        if case .bool(let b) = self { return b }
        return nil
    }

    public var arrayValue: [JSONValue]? {
        if case .array(let a) = self { return a }
        return nil
    }

    public var objectValue: [String: JSONValue]? {
        if case .object(let o) = self { return o }
        return nil
    }

    public func encodedString() -> String {
        let encoder = JSONEncoder()
        encoder.outputFormatting = [.withoutEscapingSlashes, .sortedKeys]
        guard let data = try? encoder.encode(self) else { return "null" }
        return String(data: data, encoding: .utf8) ?? "null"
    }

    public static func parse(_ data: Data) throws -> JSONValue {
        try JSONDecoder().decode(JSONValue.self, from: data)
    }

    /// 便捷构造
    public static func obj(_ pairs: [String: JSONValue]) -> JSONValue { .object(pairs) }
    public static func arr(_ items: [JSONValue]) -> JSONValue { .array(items) }
}

/// 统一的工具结果：文本 + 可选图片 + 结构化字段；用 `isError` 区分失败。
public struct ToolResult {
    public var text: String
    public var imagePNG: Data?
    public var isError: Bool
    public var structured: [String: JSONValue]?

    public init(text: String, imagePNG: Data? = nil, isError: Bool = false, structured: [String: JSONValue]? = nil) {
        self.text = text
        self.imagePNG = imagePNG
        self.isError = isError
        self.structured = structured
    }

    public func toJSON() -> JSONValue {
        var content: [JSONValue] = [JSONValue.obj(["type": .string("text"), "text": .string(text)])]
        if let imagePNG {
            content.append(.obj([
                "type": .string("image"),
                "data": .string(imagePNG.base64EncodedString()),
                "mimeType": .string("image/png"),
            ]))
        }
        var result: [String: JSONValue] = [
            "content": .array(content),
            "isError": .bool(isError),
        ]
        if let structured { result["structuredContent"] = .object(structured) }
        return .object(result)
    }
}
