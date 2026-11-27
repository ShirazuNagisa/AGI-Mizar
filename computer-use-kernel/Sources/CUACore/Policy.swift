import Foundation

/// 策略：决定哪些应用允许被操作。内核只做判断，不做 UI；
/// 宿主（AGI Mizar / DSH）可以在 `onApp` 里接自己的审批流。
public struct CUAPolicy {
    /// 永不允许（优先于 allow）。
    public var deniedBundleIDs: Set<String>
    /// 非 nil 时表示白名单模式，只允许这些。
    public var allowedBundleIDs: Set<String>?
    /// 默认拒绝的敏感应用（密码管理器、钥匙串、系统设置）。
    public var denySensitiveApps: Bool

    public static let sensitiveBundleIDs: Set<String> = [
        "com.1password.1password",
        "com.agilebits.onepassword7",
        "com.bitwarden.desktop",
        "org.keepassxc.keepassxc",
        "com.apple.keychainaccess",
        "com.apple.systempreferences",
        "com.apple.SystemSettings",
        "com.apple.loginwindow",
        "com.apple.SecurityAgent",
    ]

    public init(deniedBundleIDs: Set<String> = [], allowedBundleIDs: Set<String>? = nil, denySensitiveApps: Bool = true) {
        self.deniedBundleIDs = deniedBundleIDs
        self.allowedBundleIDs = allowedBundleIDs
        self.denySensitiveApps = denySensitiveApps
    }

    public static let `default` = CUAPolicy()

    public func check(_ app: AppInfo) throws {
        guard let bundleID = app.bundleID else { return }
        if deniedBundleIDs.contains(bundleID) { throw CUAError.appDenied(app.name) }
        if denySensitiveApps, Self.sensitiveBundleIDs.contains(bundleID) { throw CUAError.appDenied(app.name) }
        if let allowed = allowedBundleIDs, !allowed.contains(bundleID) { throw CUAError.appDenied(app.name) }
    }

    /// 从 JSON 文件加载（宿主可以在设置里改这个文件）。
    public static func load(from path: String) throws -> CUAPolicy {
        let data = try Data(contentsOf: URL(fileURLWithPath: path))
        struct Raw: Decodable {
            var deniedBundleIDs: [String]?
            var allowedBundleIDs: [String]?
            var denySensitiveApps: Bool?
        }
        let raw = try JSONDecoder().decode(Raw.self, from: data)
        return CUAPolicy(deniedBundleIDs: Set(raw.deniedBundleIDs ?? []),
                         allowedBundleIDs: raw.allowedBundleIDs.map(Set.init),
                         denySensitiveApps: raw.denySensitiveApps ?? true)
    }
}

/// 审批接口：宿主实现它（弹窗、手机确认、DSH approval 都行）。默认放行。
public protocol CUAApprovalProvider {
    func approve(app: AppInfo, reason: String) throws
}

public struct AllowAllApproval: CUAApprovalProvider {
    public init() {}
    public func approve(app: AppInfo, reason: String) throws {}
}

public struct DenyAllApproval: CUAApprovalProvider {
    public init() {}
    public func approve(app: AppInfo, reason: String) throws {
        throw CUAError.approvalRequired(app.name)
    }
}

/// 每个应用只在第一次使用（或每次调用 `requirePerCall` 时）走审批。
public final class OncePerSessionApproval: CUAApprovalProvider {
    private let inner: CUAApprovalProvider
    private let requirePerCall: Bool
    private var approved = Set<String>()

    public init(inner: CUAApprovalProvider, requirePerCall: Bool = false) {
        self.inner = inner
        self.requirePerCall = requirePerCall
    }

    public func approve(app: AppInfo, reason: String) throws {
        let key = app.bundleID ?? app.name
        if !requirePerCall, approved.contains(key) { return }
        try inner.approve(app: app, reason: reason)
        approved.insert(key)
    }
}
