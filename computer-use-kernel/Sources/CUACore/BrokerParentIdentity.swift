import Foundation
import Security
import Darwin

public struct CUAPackagedSidecarLayout: Equatable, Sendable {
    public let executable: String
    public let resources: String
    public let bundle: String
    public let expectedMainExecutable: String
    public let bundleExecutable: String
}

public struct CUACodeIdentity: Equatable, Sendable {
    public let pid: pid_t
    public let mainExecutable: String
    public let teamID: String?
    public let signingID: String?
    public let flags: UInt64
    public let developerIDValid: Bool

    public var hardenedRuntime: Bool {
        flags & 0x0001_0000 != 0
    }

    public init(
        pid: pid_t,
        mainExecutable: String,
        teamID: String?,
        signingID: String?,
        flags: UInt64,
        developerIDValid: Bool
    ) {
        self.pid = pid
        self.mainExecutable = mainExecutable
        self.teamID = teamID
        self.signingID = signingID
        self.flags = flags
        self.developerIDValid = developerIDValid
    }
}

public struct CUABrokerParentGuard: Sendable {
    public let layout: CUAPackagedSidecarLayout
    public let parentPID: pid_t
    public let teamID: String
    public let parentMainExecutable: String
}

public enum CUABrokerParentIdentityError: Error, CustomStringConvertible {
    case configuration(String)
    case unsafePath(String)
    case securityFramework(String)
    case parentIdentity(String)

    public var description: String {
        switch self {
        case .configuration(let message), .unsafePath(let message),
             .securityFramework(let message), .parentIdentity(let message):
            return message
        }
    }
}

public enum CUABrokerParentIdentityPolicy {
    public static func validate(
        expectedMainExecutable: String,
        selfIdentity: CUACodeIdentity,
        parentIdentity: CUACodeIdentity,
        parentPIDBefore: pid_t,
        parentPIDAfter: pid_t
    ) throws {
        guard parentPIDBefore > 1, parentPIDAfter > 1 else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "packaged cua-mcp is not parented by a live application process"
            )
        }
        guard parentPIDBefore == parentPIDAfter else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "parent pid changed during identity verification"
            )
        }
        guard parentIdentity.pid == parentPIDBefore else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "live parent pid does not match getppid()"
            )
        }
        guard selfIdentity.developerIDValid, parentIdentity.developerIDValid else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "Developer ID live-code requirement is not satisfied"
            )
        }
        guard selfIdentity.hardenedRuntime, parentIdentity.hardenedRuntime else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "code signature is missing the hardened runtime flag"
            )
        }
        guard let selfTeam = nonEmpty(selfIdentity.teamID),
              let parentTeam = nonEmpty(parentIdentity.teamID) else {
            throw CUABrokerParentIdentityError.parentIdentity("Team ID is missing")
        }
        guard selfTeam == parentTeam else {
            throw CUABrokerParentIdentityError.parentIdentity("parent Team ID mismatch")
        }
        guard nonEmpty(parentIdentity.signingID) != nil else {
            throw CUABrokerParentIdentityError.parentIdentity("parent signing identifier is missing")
        }
        guard canonicalPath(parentIdentity.mainExecutable)
                == canonicalPath(expectedMainExecutable) else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "parent main executable does not exactly match the .app Info.plist"
            )
        }
    }

    private static func nonEmpty(_ value: String?) -> String? {
        guard let value else { return nil }
        let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
        return trimmed.isEmpty ? nil : trimmed
    }

    private static func canonicalPath(_ path: String) -> String {
        URL(fileURLWithPath: path).resolvingSymlinksInPath().standardizedFileURL.path
    }
}

public enum CUABrokerParentIdentity {
    public static func packagedLayout(for executablePath: String) throws -> CUAPackagedSidecarLayout? {
        let executableURL = URL(fileURLWithPath: executablePath).standardizedFileURL
        guard executableURL.lastPathComponent == "cua-mcp" else { return nil }

        let resourcesURL = executableURL.deletingLastPathComponent()
        let contentsURL = resourcesURL.deletingLastPathComponent()
        let bundleURL = contentsURL.deletingLastPathComponent()
        guard resourcesURL.lastPathComponent == "Resources",
              contentsURL.lastPathComponent == "Contents",
              bundleURL.pathExtension == "app" else {
            return nil
        }

        try requireRegularNonSymlinkFile(executableURL.path, label: "cua-mcp")
        try requireNonSymlinkDirectory(bundleURL.path, label: "bundle")
        try requireNonSymlinkDirectory(contentsURL.path, label: "Contents")
        try requireNonSymlinkDirectory(resourcesURL.path, label: "Resources")

        let canonicalBundle = canonicalURL(bundleURL)
        let canonicalContents = canonicalURL(contentsURL)
        let canonicalResources = canonicalURL(resourcesURL)
        let canonicalExecutable = canonicalURL(executableURL)
        guard canonicalContents == canonicalBundle.appendingPathComponent("Contents"),
              canonicalResources == canonicalContents.appendingPathComponent("Resources"),
              canonicalExecutable == canonicalResources.appendingPathComponent("cua-mcp") else {
            throw CUABrokerParentIdentityError.unsafePath(
                "cua-mcp canonical path escapes its .app Resources directory"
            )
        }

        let infoPath = canonicalContents.appendingPathComponent("Info.plist").path
        try requireRegularNonSymlinkFile(infoPath, label: "Info.plist")
        let infoData = try Data(contentsOf: URL(fileURLWithPath: infoPath))
        let info = try PropertyListSerialization.propertyList(from: infoData, format: nil)
        guard let dictionary = info as? [String: Any],
              let bundleExecutable = dictionary["CFBundleExecutable"] as? String,
              !bundleExecutable.isEmpty,
              !bundleExecutable.contains("/"),
              bundleExecutable != ".",
              bundleExecutable != ".." else {
            throw CUABrokerParentIdentityError.configuration(
                "Info.plist CFBundleExecutable is missing or unsafe"
            )
        }

        let mainURL = canonicalContents
            .appendingPathComponent("MacOS")
            .appendingPathComponent(bundleExecutable)
        try requireRegularNonSymlinkFile(mainURL.path, label: "main executable")

        return CUAPackagedSidecarLayout(
            executable: canonicalExecutable.path,
            resources: canonicalResources.path,
            bundle: canonicalBundle.path,
            expectedMainExecutable: canonicalURL(mainURL).path,
            bundleExecutable: bundleExecutable
        )
    }

    public static func verifyParent(layout: CUAPackagedSidecarLayout) throws -> CUABrokerParentGuard {
        let parentPIDBefore = getppid()
        guard parentPIDBefore > 1 else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "packaged cua-mcp is not parented by a live application process"
            )
        }

        let selfIdentity = try loadSelfIdentity()
        let selfMain = URL(fileURLWithPath: selfIdentity.mainExecutable)
            .resolvingSymlinksInPath()
            .standardizedFileURL
        let expectedSelf = URL(fileURLWithPath: layout.executable)
            .resolvingSymlinksInPath()
            .standardizedFileURL
        guard selfMain == expectedSelf else {
            throw CUABrokerParentIdentityError.parentIdentity(
                "cua-mcp live main executable does not match its canonical .app path"
            )
        }
        let parentIdentity = try loadParentIdentity(pid: parentPIDBefore)
        let parentPIDAfter = getppid()
        try CUABrokerParentIdentityPolicy.validate(
            expectedMainExecutable: layout.expectedMainExecutable,
            selfIdentity: selfIdentity,
            parentIdentity: parentIdentity,
            parentPIDBefore: parentPIDBefore,
            parentPIDAfter: parentPIDAfter
        )
        guard let teamID = selfIdentity.teamID, !teamID.isEmpty else {
            throw CUABrokerParentIdentityError.parentIdentity("self Team ID is missing")
        }
        return CUABrokerParentGuard(
            layout: layout,
            parentPID: parentPIDBefore,
            teamID: teamID,
            parentMainExecutable: parentIdentity.mainExecutable
        )
    }

    private static let developerIDRequirement = """
        anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists
        """

    private static func loadSelfIdentity() throws -> CUACodeIdentity {
        var code: SecCode?
        let copyStatus = SecCodeCopySelf([], &code)
        guard copyStatus == errSecSuccess, let code else {
            throw CUABrokerParentIdentityError.securityFramework(
                "SecCodeCopySelf failed: \(copyStatus)"
            )
        }
        return try loadIdentity(code: code, pid: getpid())
    }

    private static func loadParentIdentity(pid: pid_t) throws -> CUACodeIdentity {
        var parentCode: SecCode?
        let attributes = [kSecGuestAttributePid as String: NSNumber(value: pid)] as CFDictionary
        let copyStatus = SecCodeCopyGuestWithAttributes(nil, attributes, [], &parentCode)
        guard copyStatus == errSecSuccess, let parentCode else {
            throw CUABrokerParentIdentityError.securityFramework(
                "SecCodeCopyGuestWithAttributes(parent pid) failed: \(copyStatus)"
            )
        }
        return try loadIdentity(code: parentCode, pid: pid)
    }

    private static func loadIdentity(code: SecCode, pid: pid_t) throws -> CUACodeIdentity {
        var requirement: SecRequirement?
        let requirementStatus = SecRequirementCreateWithString(
            developerIDRequirement as CFString,
            [],
            &requirement
        )
        guard requirementStatus == errSecSuccess, let requirement else {
            throw CUABrokerParentIdentityError.securityFramework(
                "SecRequirementCreateWithString failed: \(requirementStatus)"
            )
        }
        let validityStatus = SecCodeCheckValidity(code, [], requirement)
        let developerIDValid = validityStatus == errSecSuccess

        var staticCode: SecStaticCode?
        let staticStatus = SecCodeCopyStaticCode(code, [], &staticCode)
        guard staticStatus == errSecSuccess, let staticCode else {
            throw CUABrokerParentIdentityError.securityFramework(
                "SecCodeCopyStaticCode failed: \(staticStatus)"
            )
        }

        var information: CFDictionary?
        let infoStatus = SecCodeCopySigningInformation(
            staticCode,
            SecCSFlags(rawValue: SecCSFlags.RawValue(1 << 1 | 1 << 2)),
            &information
        )
        guard infoStatus == errSecSuccess, let information else {
            throw CUABrokerParentIdentityError.securityFramework(
                "SecCodeCopySigningInformation failed: \(infoStatus)"
            )
        }
        let dictionary = information as NSDictionary
        let teamID = dictionary[kSecCodeInfoTeamIdentifier] as? String
        let signingID = dictionary[kSecCodeInfoIdentifier] as? String
        let flags = (dictionary[kSecCodeInfoFlags] as? NSNumber)?.uint64Value ?? 0
        let mainExecutable = try signingInfoPath(dictionary[kSecCodeInfoMainExecutable])

        return CUACodeIdentity(
            pid: pid,
            mainExecutable: mainExecutable,
            teamID: teamID,
            signingID: signingID,
            flags: flags,
            developerIDValid: developerIDValid
        )
    }

    private static func signingInfoPath(_ raw: Any?) throws -> String {
        if let url = raw as? URL {
            return canonicalURL(url).path
        }
        if let url = raw as? NSURL {
            return canonicalURL(url as URL).path
        }
        if let path = raw as? String {
            return canonicalURL(URL(fileURLWithPath: path)).path
        }
        throw CUABrokerParentIdentityError.securityFramework(
            "signing information has no main executable path"
        )
    }

    private static func canonicalURL(_ url: URL) -> URL {
        url.resolvingSymlinksInPath().standardizedFileURL
    }

    private static func requireRegularNonSymlinkFile(_ path: String, label: String) throws {
        var info = stat()
        guard lstat(path, &info) == 0 else {
            throw CUABrokerParentIdentityError.unsafePath("cannot inspect \(label)")
        }
        guard (info.st_mode & S_IFMT) != S_IFLNK else {
            throw CUABrokerParentIdentityError.unsafePath("\(label) must not be a symlink")
        }
        guard (info.st_mode & S_IFMT) == S_IFREG else {
            throw CUABrokerParentIdentityError.unsafePath("\(label) must be a regular file")
        }
    }

    private static func requireNonSymlinkDirectory(_ path: String, label: String) throws {
        var info = stat()
        guard lstat(path, &info) == 0 else {
            throw CUABrokerParentIdentityError.unsafePath("cannot inspect \(label)")
        }
        guard (info.st_mode & S_IFMT) != S_IFLNK else {
            throw CUABrokerParentIdentityError.unsafePath("\(label) must not be a symlink")
        }
        guard (info.st_mode & S_IFMT) == S_IFDIR else {
            throw CUABrokerParentIdentityError.unsafePath("\(label) must be a directory")
        }
    }
}
