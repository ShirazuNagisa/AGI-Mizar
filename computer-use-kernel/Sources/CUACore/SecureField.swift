import Foundation

public struct CUASecureAssessment: Equatable, Sendable {
    public let isSecure: Bool
    public let reason: String?

    public init(isSecure: Bool, reason: String? = nil) {
        self.isSecure = isSecure
        self.reason = reason
    }

    public static let safe = CUASecureAssessment(isSecure: false)
}

public enum CUASecureField {
    private static let sensitiveTokens = [
        "secure", "protected", "password", "passcode", "passphrase", "keychain",
    ]

    private static let knownSecureAttributes: Set<String> = [
        "AXSecure",
        "AXIsSecure",
        "AXProtectedContent",
        "AXIsProtected",
        "AXProtected",
    ]

    private static let valueBearingRoles: Set<String> = [
        "AXTextField",
        "AXTextArea",
        "AXSearchField",
        "AXComboBox",
        "AXSecureTextField",
    ]

    /// Pure classifier used before reading `AXValue`. A missing attribute list
    /// is fail-closed for value-bearing roles because secure state is unknown.
    public static func classify(
        role: String,
        subrole: String?,
        attributeNames: [String]?,
        knownAttributeValues: [String: Bool?] = [:]
    ) -> CUASecureAssessment {
        if containsSensitiveToken(role) {
            return CUASecureAssessment(isSecure: true, reason: "role")
        }
        if let subrole, containsSensitiveToken(subrole) {
            return CUASecureAssessment(isSecure: true, reason: "subrole")
        }

        if let attributeNames {
            if let attribute = attributeNames.first(where: containsSensitiveToken) {
                return CUASecureAssessment(isSecure: true, reason: "attribute:\(attribute)")
            }
            for name in knownSecureAttributes where attributeNames.contains(name) {
                if let value = knownAttributeValues[name], value == true {
                    return CUASecureAssessment(isSecure: true, reason: "attribute:\(name)")
                }
                if let value = knownAttributeValues[name], value == false {
                    continue
                }
                // Present but unreadable/unknown: fail closed.
                return CUASecureAssessment(isSecure: true, reason: "attribute:\(name)")
            }
        } else if valueBearingRoles.contains(role) {
            return CUASecureAssessment(isSecure: true, reason: "security-attributes-unavailable")
        }

        return .safe
    }

    public static func requireMutable(element: AXElement, operation: String) throws {
        let assessment = element.secureAssessment()
        if assessment.isSecure {
            throw CUAError.appDenied("[secure] \(operation)")
        }
    }

    public static func requireMutable(assessment: CUASecureAssessment, operation: String) throws {
        if assessment.isSecure {
            throw CUAError.appDenied("[secure] \(operation)")
        }
    }

    private static func containsSensitiveToken(_ value: String) -> Bool {
        let lower = value.lowercased()
        return sensitiveTokens.contains { lower.contains($0) }
    }
}
