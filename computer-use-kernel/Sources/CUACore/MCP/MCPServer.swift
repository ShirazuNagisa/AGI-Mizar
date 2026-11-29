import Foundation

/// 最小 MCP 服务端：换行分隔的 JSON-RPC 2.0，stdin/stdout。
/// 只实现 tools 能力（initialize / tools/list / tools/call / ping），够 DSH、Codex、Claude 直接接。
public final class MCPServer {
    public static let protocolVersion = "2025-03-26"
    /// 加法能力：broker 模式下声明「get_app_state 能返回绑定窗口的截图证据」。
    /// Rust broker 只在握手看到该声明时才放行 includeScreenshot；旧内核不声明即失败关闭。
    public static let screenshotEvidenceCapability = "screenshot-evidence"

    private let kernel: CUAService
    private let tools: [ToolDefinition]
    private let toolsByName: [String: ToolDefinition]
    private let writer: (Data) -> Void
    private let log: (String) -> Void
    private let eventWriter: SidecarEventWriter?
    private var brokerInitialized = false

    public init(kernel: CUAService, writer: @escaping (Data) -> Void = { FileHandle.standardOutput.write($0) },
                log: @escaping (String) -> Void = { _ in },
                eventWriter: SidecarEventWriter? = nil) {
        self.kernel = kernel
        self.tools = ToolRegistry.all()
        self.toolsByName = Dictionary(uniqueKeysWithValues: tools.map { ($0.name, $0) })
        self.writer = writer
        self.log = log
        self.eventWriter = eventWriter
    }

    /// 处理一行请求，返回要写回的 JSON（可能为空，例如通知）。
    public func handle(line: Data) -> Data? {
        guard let value = try? JSONValue.parse(line) else {
            return encode(errorResponse(id: .null, code: -32700, message: "JSON 解析失败"))
        }
        guard case .object(let obj) = value else {
            return encode(errorResponse(id: .null, code: -32600, message: "请求必须是对象"))
        }
        let id = obj["id"] ?? .null
        guard let method = obj["method"]?.stringValue else {
            return encode(errorResponse(id: id, code: -32600, message: "缺少 method"))
        }
        let params = obj["params"] ?? .object([:])

        if kernel.brokerMode, method != "initialize", !brokerInitialized {
            return encode(errorResponse(id: id, code: -32010, message: "Broker handshake required"))
        }

        switch method {
        case "initialize":
            let clientVersion = params["protocolVersion"]?.stringValue ?? Self.protocolVersion
            var result: [String: JSONValue] = [
                "protocolVersion": .string(clientVersion),
                "capabilities": .object(["tools": .object(["listChanged": .bool(false)])]),
                "serverInfo": .object(["name": .string("cua-kernel"), "version": .string(CUAKernel.version)]),
                "instructions": .string(Self.instructions),
            ]
            if kernel.brokerMode {
                brokerInitialized = false
                let metadata = params["_meta"]
                let capabilityValues = metadata?["capabilities"]?.arrayValue ?? []
                let capabilities = capabilityValues.compactMap(\.stringValue)
                guard params["protocolVersion"]?.stringValue == Self.protocolVersion,
                      capabilities.count == capabilityValues.count,
                      GeneratedCUAContract.validateSidecarPeer(
                        protocolFingerprint: metadata?["protocolFingerprint"]?.stringValue,
                        capabilities: capabilities
                      ) == nil else {
                    return encode(errorResponse(id: id, code: -32010, message: "Broker protocol mismatch"))
                }
                result["_meta"] = .object([
                    "protocolFingerprint": .string(GeneratedCUAContract.protocolFingerprint),
                    "capabilities": .array(
                        (GeneratedCUAContract.sidecarCapabilities + [Self.screenshotEvidenceCapability])
                            .map(JSONValue.string)
                    ),
                ])
                do {
                    try eventWriter?.connect()
                } catch {
                    log("broker sidecar event connection failed: \(String(describing: error))")
                    return encode(errorResponse(
                        id: id,
                        code: -32010,
                        message: "Broker sidecar event connection failed"
                    ))
                }
                brokerInitialized = true
            }
            return encode(successResponse(id: id, result: .object(result)))

        case "notifications/initialized", "notifications/cancelled":
            return nil

        case "ping":
            return encode(successResponse(id: id, result: .object([:])))

        case "tools/list":
            let list = tools.map { tool in
                JSONValue.object([
                    "name": .string(tool.name),
                    "description": .string(tool.description),
                    "inputSchema": tool.inputSchema,
                ])
            }
            return encode(successResponse(id: id, result: .object(["tools": .array(list)])))

        case "tools/call":
            guard let name = params["name"]?.stringValue else {
                return encode(errorResponse(id: id, code: -32602, message: "tools/call 缺少 name"))
            }
            guard let tool = toolsByName[name] else {
                return encode(errorResponse(id: id, code: -32602, message: "未知工具：\(name)"))
            }
            let arguments = params["arguments"]?.objectValue ?? [:]
            if kernel.brokerMode, let eventWriter, let windowId = positiveWindowId(arguments),
               let requestID = numericRequestId(id) {
                kernel.notePreviewWindow(windowId: windowId, requestID: requestID, sender: eventWriter)
            }
            var progressStarted = false
            if let eventWriter {
                do {
                    try eventWriter.sendToolProgress(
                        toolName: tool.name,
                        requestIdJSON: id.encodedString(),
                        phase: .begin
                    )
                    progressStarted = true
                } catch {
                    log("sidecar event begin progress failed: \(String(describing: error))")
                    let result = ToolResult(
                        text: "ERROR SIDECAR_UNAVAILABLE: sidecar event channel unavailable",
                        isError: true,
                        structured: [
                            "code": .string("SIDECAR_UNAVAILABLE"),
                            "message": .string("sidecar event channel unavailable"),
                        ]
                    )
                    return encode(successResponse(id: id, result: result.toJSON()))
                }
            }
            do {
                let result = try tool.handler(kernel, arguments)
                if progressStarted {
                    sendBestEffortEndProgress(
                        toolName: tool.name,
                        requestIdJSON: id.encodedString()
                    )
                }
                return encode(successResponse(id: id, result: result.toJSON()))
            } catch let error as CUAError {
                if progressStarted {
                    sendBestEffortEndProgress(
                        toolName: tool.name,
                        requestIdJSON: id.encodedString()
                    )
                }
                var structured: [String: JSONValue] = [
                    "code": .string(error.code),
                    "message": .string(error.message),
                ]
                if let hint = error.hint { structured["hint"] = .string(hint) }
                let text = "ERROR \(error.code): \(error.message)" + (error.hint.map { " — \($0)" } ?? "")
                let result = ToolResult(text: text, isError: true, structured: structured)
                return encode(successResponse(id: id, result: result.toJSON()))
            } catch {
                if progressStarted {
                    sendBestEffortEndProgress(
                        toolName: tool.name,
                        requestIdJSON: id.encodedString()
                    )
                }
                let result = ToolResult(text: "ERROR INTERNAL: \(error.localizedDescription)", isError: true)
                return encode(successResponse(id: id, result: result.toJSON()))
            }

        case "shutdown":
            return encode(successResponse(id: id, result: .object([:])))

        default:
            return encode(errorResponse(id: id, code: -32601, message: "不支持的方法：\(method)"))
        }
    }

    private func positiveWindowId(_ arguments: [String: JSONValue]) -> Int? {
        guard let number = arguments["window_id"]?.numberValue,
              number.isFinite, number.rounded() == number, number > 0, number <= Double(Int32.max) else {
            return nil
        }
        return Int(number)
    }

    private func numericRequestId(_ id: JSONValue) -> String? {
        guard let number = id.numberValue, number.isFinite, number.rounded() == number, number >= 0 else {
            return nil
        }
        return String(UInt64(number))
    }

    private func sendBestEffortEndProgress(toolName: String, requestIdJSON: String) {
        guard let eventWriter else { return }
        do {
            try eventWriter.sendToolProgress(
                toolName: toolName,
                requestIdJSON: requestIdJSON,
                phase: .end
            )
        } catch {
            log("sidecar event end progress failed: \(String(describing: error))")
        }
    }

    /// 阻塞循环：读 stdin 的每一行 → 处理 → 写一行 JSON 回 stdout。
    public func run() {
        while true {
            guard let line = readLine(strippingNewline: true) else { break }
            let trimmed = line.trimmingCharacters(in: .whitespacesAndNewlines)
            if trimmed.isEmpty { continue }
            guard let data = trimmed.data(using: .utf8) else { continue }
            if let response = handle(line: data) {
                writer(response)
                writer(Data("\n".utf8))
            }
        }
    }

    // MARK: - JSON-RPC 封装

    private func successResponse(id: JSONValue, result: JSONValue) -> JSONValue {
        .object(["jsonrpc": .string("2.0"), "id": id, "result": result])
    }

    private func errorResponse(id: JSONValue, code: Int, message: String) -> JSONValue {
        .object([
            "jsonrpc": .string("2.0"),
            "id": id,
            "error": .object(["code": .number(Double(code)), "message": .string(message)]),
        ])
    }

    private func encode(_ value: JSONValue) -> Data {
        Data(value.encodedString().utf8)
    }

    public static let instructions = """
    Computer use kernel. Call get_app_state once per assistant turn for the app you want to drive, then use the
    element indices it returns (or screenshot pixel coordinates) with click / set_value / select_text / scroll /
    press_key / paste. Indices become stale when the UI changes; re-read state instead of guessing.
    """
}

public enum CUAKernel {
    public static let version = "0.1.0"
}
