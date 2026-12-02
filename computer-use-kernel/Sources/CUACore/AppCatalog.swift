import Foundation
import AppKit
import ApplicationServices
import Darwin

/// 某个 pid 的实时应用元数据。
///
/// 它是 `NSRunningApplication` 的值快照，用来把「进程枚举」和「应用元数据」分开：
/// 进程是否存活由 libproc 的 pid 快照回答，应用信息由 `NSRunningApplication(pid:)` 回答。
public struct RunningAppSnapshot: Equatable {
    public let pid: pid_t
    public let bundleID: String?
    public let localizedName: String?
    public let activationPolicy: NSApplication.ActivationPolicy
    public let bundleURL: URL?

    public init(pid: pid_t, bundleID: String?, localizedName: String?,
                activationPolicy: NSApplication.ActivationPolicy, bundleURL: URL?) {
        self.pid = pid
        self.bundleID = bundleID
        self.localizedName = localizedName
        self.activationPolicy = activationPolicy
        self.bundleURL = bundleURL
    }

    init(_ app: NSRunningApplication) {
        self.init(pid: app.processIdentifier,
                  bundleID: app.bundleIdentifier,
                  localizedName: app.localizedName,
                  activationPolicy: app.activationPolicy,
                  bundleURL: app.bundleURL)
    }
}

/// 「当前有哪些进程在跑」的来源。
///
/// 之所以需要这个抽象：`NSWorkspace.shared.runningApplications` 维护的是一份进程内缓存，
/// 它靠主 RunLoop 上的通知刷新。broker sidecar 长期阻塞在 stdio `readLine` 上，从不跑
/// RunLoop，于是这份缓存永远停在启动那一刻——sidecar 启动后新开的 app 看不到，早就退出的
/// app 却一直显示 running。生产实现因此改用 libproc 的 pid 快照：每次调用都重新读内核进程表，
/// 再对每个存活 pid 现取 `NSRunningApplication(pid:)` 的元数据（这个构造器读的是实时信息）。
public protocol ProcessListing {
    /// 当前存活进程的 pid 快照（每次调用都重新枚举）。
    func liveProcessIDs() -> [pid_t]
    /// 该 pid 的 GUI 应用元数据；不是应用或已退出时返回 nil。
    func runningAppSnapshot(forPID pid: pid_t) -> RunningAppSnapshot?
    /// 一次性批量给出「有可见窗口的进程 pid」；不要按 pid 逐个查窗口。
    func processIDsWithOnScreenWindows() -> Set<pid_t>
}

/// 生产实现：libproc `proc_listallpids` + 逐 pid 的 `NSRunningApplication(pid:)`。
public struct LibprocProcessListing: ProcessListing {
    /// 防御性上限：单次枚举最多检查这么多 pid（正常 macOS 常驻进程约 1k 量级）。
    public static let maxProcessCount = 4096

    public init() {}

    public func liveProcessIDs() -> [pid_t] {
        // 先问内核要 pid 总数，再按这个量级分配缓冲区；两次调用之间进程数可能变化，
        // 所以缓冲区被填满时视为截断并扩容重试，保证返回的是一份完整快照。
        let hint = proc_listallpids(nil, 0)
        guard hint > 0 else { return [] }
        var capacity = min(Int(hint) + 64, Self.maxProcessCount)
        for _ in 0..<4 {
            var pids = [pid_t](repeating: 0, count: capacity)
            let count = pids.withUnsafeMutableBytes { raw -> Int32 in
                // buffersize 的单位是字节。
                proc_listallpids(raw.baseAddress, Int32(raw.count))
            }
            guard count > 0 else { return [] }
            let filled = min(Int(count), capacity)
            if Int(count) < capacity || capacity == Self.maxProcessCount {
                return pids.prefix(filled).filter { $0 > 0 }
            }
            capacity = min(capacity * 2, Self.maxProcessCount)
        }
        return []
    }

    public func runningAppSnapshot(forPID pid: pid_t) -> RunningAppSnapshot? {
        guard pid > 0, let app = NSRunningApplication(processIdentifier: pid) else { return nil }
        // pid 可能被复用，而 LS 里还留着旧应用的句柄；已标记退出的不当作运行中。
        guard !app.isTerminated else { return nil }
        return RunningAppSnapshot(app)
    }

    public func processIDsWithOnScreenWindows() -> Set<pid_t> {
        Set(CGWindowCatalog.onScreen().map { $0.ownerPID })
    }
}

/// 应用目录：正在运行的应用 + 已安装的应用（扫描标准 .app 目录）。
/// ChatGPT 的 `list_apps` 返回「正在运行 + 最近 14 天用过」；这里换成「正在运行 + 已安装」，
/// 信息量不减少（模型按名字/bundle id/路径都能选中），实现不需要 LaunchServices 私有库。
public enum AppCatalog {
    public static let installDirs: [String] = [
        "/Applications",
        "/Applications/Utilities",
        "/System/Applications",
        "/System/Applications/Utilities",
        NSHomeDirectory() + "/Applications",
    ]

    /// 系统壳/辅助进程（通知中心、菜单栏代理、WebKit 子进程）不算「可操作的应用」。
    public static let helperBundleIDs: Set<String> = [
        "com.apple.notificationcenterui",
        "com.apple.MenuBarAgent",
        "com.apple.controlcenter",
        "com.apple.WebKit.GPU",
        "com.apple.WebKit.Networking",
        "com.apple.WindowManager",
        "com.apple.dock",
    ]

    /// 单次 `runningApps()` 最多检查的 pid 数；`proc_listallpids` 一次拿全量，逐 pid 只建一个句柄。
    static let maxRunningAppsToInspect = LibprocProcessListing.maxProcessCount

    /// 当前运行中的可操作应用。每次调用都走 libproc 的实时 pid 快照，不使用
    /// `NSWorkspace.shared.runningApplications` 的进程内缓存（在长期 broker 里会陈旧）。
    public static func runningApps() -> [NSRunningApplication] {
        runningApps(using: LibprocProcessListing())
    }

    /// 可注入版本：过滤规则与无参版本完全一致。
    public static func runningApps(using listing: ProcessListing) -> [NSRunningApplication] {
        runningAppSnapshots(using: listing).compactMap { snapshot in
            NSRunningApplication(processIdentifier: snapshot.pid)
        }
    }

    /// 按当前过滤规则选出运行中应用（纯逻辑，便于用替身测试）：
    /// 排除 helper 与无 bundle id 的进程；`.regular` 全收；`.accessory` 只在有可见窗口时收。
    static func runningAppSnapshots(using listing: ProcessListing) -> [RunningAppSnapshot] {
        // 窗口归属只做一次批量查询；单个 app 的窗口明细仍然留到 `windows(for:)` 里按需计算。
        let pidsWithWindows = listing.processIDsWithOnScreenWindows()
        let pids = listing.liveProcessIDs()
        var result: [RunningAppSnapshot] = []
        result.reserveCapacity(min(pids.count, 256))
        for pid in pids.prefix(maxRunningAppsToInspect) {
            guard pid > 0, let app = listing.runningAppSnapshot(forPID: pid) else { continue }
            guard let bundleID = app.bundleID, !helperBundleIDs.contains(bundleID) else { continue }
            switch app.activationPolicy {
            case .regular:
                result.append(app)
            case .accessory:
                // 菜单栏应用只有在真的有可见窗口时才算（否则会污染列表）
                if pidsWithWindows.contains(pid) { result.append(app) }
            default:
                continue
            }
        }
        return result
    }

    /// 实时全量运行中应用（不做 helper / activationPolicy 过滤）。
    /// 供 broker 的「bundleID ↔ pid」解析使用：那里需要完整视图，同样不能吃 NSWorkspace 的陈旧缓存。
    public static func liveRunningApplications() -> [NSRunningApplication] {
        LibprocProcessListing().liveProcessIDs()
            .prefix(maxRunningAppsToInspect)
            .compactMap { NSRunningApplication(processIdentifier: $0) }
    }

    public static func appInfo(for running: NSRunningApplication) -> AppInfo {
        let pid = running.processIdentifier
        let windows = windows(for: pid)
        return AppInfo(name: running.localizedName ?? running.bundleIdentifier ?? "?",
                       bundleID: running.bundleIdentifier,
                       path: running.bundleURL?.path,
                       pid: pid,
                       isRunning: true,
                       windowCount: windows.count,
                       windows: windows)
    }

    public static func windows(for pid: pid_t) -> [WindowInfo] {
        let cg = CGWindowCatalog.onScreen().filter { $0.ownerPID == pid }
        if !cg.isEmpty { return cg.sorted { $0.frame.area > $1.frame.area } }
        // 应用在别的 Space（例如宿主应用正处于全屏）时，`onScreen` 一张都看不到，
        // 但窗口依然存在。先查全量 CG 列表——注意它也会列出**没有对应 AX 窗口**的
        // 幽灵窗口（隐藏/辅助窗口），拿这种窗口号去做 AX 操作会失败关闭，所以必须
        // 与 AX 的窗口号求交集，只接受两边都认的。
        let axWindows = AXElement.application(pid: pid).elements(kAXWindowsAttribute)
        let axNumbers = Set(
            axWindows.compactMap { CUAAXWindowIdentity.windowNumber(of: $0) }.filter { $0 > 0 }
        )
        let offSpace = CGWindowCatalog.all().filter { window in
            window.ownerPID == pid && (axNumbers.isEmpty || axNumbers.contains(window.id))
        }
        if !offSpace.isEmpty { return offSpace.sorted { $0.frame.area > $1.frame.area } }
        // 窗口不在当前 Space / 刚启动还没进 CG 列表时，退回 AX 的 kAXWindows。
        // 关键：id 必须是真实的 CGWindowID。AX 列表下标从 0 开始，直接拿来当
        // windowId 会让后续工具收到 0 而被协议层拒绝（"windowId must be >= 1"），
        // 或者把用户绑定到不存在的窗口。优先用 AXWindowNumber / _AXUIElementGetWindow。
        let identified = axWindows.compactMap { el -> WindowInfo? in
            guard let number = CUAAXWindowIdentity.windowNumber(of: el), number > 0 else { return nil }
            let frame = el.frame() ?? CUARect(x: 0, y: 0, width: 0, height: 0)
            return WindowInfo(id: number, ownerPID: pid, ownerName: "", title: el.title,
                              frame: frame, layer: 0, isOnScreen: false)
        }
        if !identified.isEmpty { return identified }
        // 连窗口号都拿不到：保留可用的候选，但 id 从 1 开始（0 永远不是合法窗口号）。
        return axWindows.enumerated().map { idx, el in
            let frame = el.frame() ?? CUARect(x: 0, y: 0, width: 0, height: 0)
            return WindowInfo(id: idx + 1, ownerPID: pid, ownerName: "", title: el.title,
                              frame: frame, layer: 0, isOnScreen: false)
        }
    }

    /// 列表：运行中在前（窗口多的在前），其余按名字排序。可用 `includeBackground` 决定是否列出未运行的已安装应用。
    public static func list(includeInstalled: Bool = true, limit: Int = 200) -> [AppInfo] {
        var result: [AppInfo] = []
        var seen = Set<String>()

        for running in runningApps().sorted(by: { $0.localizedName ?? "" < $1.localizedName ?? "" }) {
            let info = appInfo(for: running)
            result.append(info)
            if let bid = info.bundleID { seen.insert(bid) }
        }
        result.sort { a, b in
            if a.isRunning != b.isRunning { return a.isRunning }
            if a.windowCount != b.windowCount { return a.windowCount > b.windowCount }
            return a.name.lowercased() < b.name.lowercased()
        }

        guard includeInstalled else { return Array(result.prefix(limit)) }

        for info in installedApps() where !seen.contains(info.bundleID ?? "") {
            result.append(info)
            if let bid = info.bundleID { seen.insert(bid) }
        }
        return Array(result.prefix(limit))
    }

    /// 扫描标准目录里的 .app（不递归进 .app 内部）。
    public static func installedApps() -> [AppInfo] {
        var result: [AppInfo] = []
        let fm = FileManager.default
        for dir in installDirs {
            guard let children = try? fm.contentsOfDirectory(atPath: dir) else { continue }
            for child in children where child.hasSuffix(".app") {
                let path = dir + "/" + child
                guard let bundle = Bundle(path: path) else { continue }
                let name = (bundle.object(forInfoDictionaryKey: "CFBundleDisplayName") as? String)
                    ?? (bundle.object(forInfoDictionaryKey: "CFBundleName") as? String)
                    ?? String(child.dropLast(4))
                result.append(AppInfo(name: name,
                                      bundleID: bundle.bundleIdentifier,
                                      path: path,
                                      pid: nil,
                                      isRunning: false,
                                      windowCount: 0,
                                      windows: []))
            }
        }
        return result.sorted { $0.name.lowercased() < $1.name.lowercased() }
    }

    /// 按「bundle id / 路径 / 名字（大小写不敏感，包含匹配）」解析应用。运行中的优先。
    public static func resolve(_ query: String) -> AppInfo? {
        let q = query.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !q.isEmpty else { return nil }
        let lower = q.lowercased()

        let running = runningApps()
        if let exact = running.first(where: { $0.bundleIdentifier?.lowercased() == lower }) {
            return appInfo(for: exact)
        }
        if let byPath = running.first(where: { $0.bundleURL?.path.lowercased() == lower }) {
            return appInfo(for: byPath)
        }
        if let byName = running.first(where: { ($0.localizedName ?? "").lowercased() == lower }) {
            return appInfo(for: byName)
        }
        if let fuzzy = running.first(where: {
            ($0.localizedName ?? "").lowercased().contains(lower) || ($0.bundleIdentifier ?? "").lowercased().contains(lower)
        }) {
            return appInfo(for: fuzzy)
        }
        if let installed = installedApps().first(where: {
            ($0.bundleID ?? "").lowercased() == lower || $0.name.lowercased() == lower || ($0.path ?? "").lowercased().hasSuffix("/" + lower + ".app")
        }) {
            return installed
        }
        if let fuzzyInstalled = installedApps().first(where: {
            $0.name.lowercased().contains(lower) || ($0.bundleID ?? "").lowercased().contains(lower)
        }) {
            return fuzzyInstalled
        }
        return nil
    }

    /// 启动应用（不走 shell），返回其 pid（可能稍后才就绪）。
    @discardableResult
    public static func launch(_ info: AppInfo) throws -> pid_t {
        guard let path = info.path else { throw CUAError.appNotFound(info.name) }
        let url = URL(fileURLWithPath: path)
        let config = NSWorkspace.OpenConfiguration()
        // 启动不等于抢前台：后台操作只需要进程和窗口存在，不需要激活。
        // 用户确实想切到前台，走显式的 activate_window。
        config.activates = false
        var pid: pid_t = 0
        let sem = DispatchSemaphore(value: 0)
        var failure: Error?
        NSWorkspace.shared.openApplication(at: url, configuration: config) { app, error in
            if let error { failure = error }
            pid = app?.processIdentifier ?? 0
            sem.signal()
        }
        _ = sem.wait(timeout: .now() + 10)
        if let failure { throw CUAError.appNotFound("\(info.name): \(failure.localizedDescription)") }
        return pid
    }

    /// 等待进程出现窗口（启动应用后立刻操作会拿不到 key window）。
    public static func waitForWindow(pid: pid_t, timeout: TimeInterval = 6) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if CGWindowCatalog.biggestWindow(pid: pid) != nil { return true }
            usleep(150_000)
        }
        return false
    }
}
