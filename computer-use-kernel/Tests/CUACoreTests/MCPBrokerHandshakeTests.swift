import Foundation
import XCTest
@testable import CUACore

final class MCPBrokerHandshakeTests: XCTestCase {
    func testBrokerRequiresMatchingFingerprintAndCapabilitiesBeforeTools() throws {
        let server = MCPServer(kernel: CUAService(brokerMode: true))
        XCTAssertNotNil(try send(server, "tools/list")["error"])

        let incomplete = try initialize(server, capabilities: [])
        XCTAssertNotNil(incomplete["error"])
        XCTAssertNotNil(try send(server, "tools/list")["error"])

        let registered = try initialize(server, capabilities: GeneratedCUAContract.sidecarCapabilities)
        XCTAssertEqual(
            registered["result"]?["_meta"]?["protocolFingerprint"]?.stringValue,
            GeneratedCUAContract.protocolFingerprint
        )
        let advertised = try XCTUnwrap(
            registered["result"]?["_meta"]?["capabilities"]?.arrayValue
        ).compactMap(\.stringValue)
        XCTAssertTrue(advertised.contains(GeneratedCUAContract.sidecarCapabilities[0]))
        XCTAssertTrue(advertised.contains(MCPServer.screenshotEvidenceCapability))
        XCTAssertNotNil(try send(server, "tools/list")["result"]?["tools"]?.arrayValue)
    }

    private func initialize(_ server: MCPServer, capabilities: [String]) throws -> JSONValue {
        try send(server, "initialize", params: .object([
            "protocolVersion": .string(MCPServer.protocolVersion),
            "_meta": .object([
                "protocolFingerprint": .string(GeneratedCUAContract.protocolFingerprint),
                "capabilities": .array(capabilities.map(JSONValue.string)),
            ]),
        ]))
    }

    private func send(_ server: MCPServer, _ method: String, params: JSONValue = .object([:])) throws -> JSONValue {
        let request = JSONValue.object([
            "jsonrpc": .string("2.0"),
            "id": .string("test-request"),
            "method": .string(method),
            "params": params,
        ])
        let response = try XCTUnwrap(server.handle(line: Data(request.encodedString().utf8)))
        return try JSONValue.parse(response)
    }
}
