import XCTest
import AppKit
import Darwin
@testable import CUACore

/// 可变的进程枚举替身：模拟长期 broker 里「两次 list_apps 之间进程表发生变化」。
final class MutableProcessListing: ProcessListing {
    var pids: [pid_t]
    var snapshots: [pid_t: RunningAppSnapshot]
    var windowOwnerPIDs: Set<pid_t>

    private(set) var liveProcessIDCalls = 0
    private(set) var windowQueryCalls = 0
    private(set) var snapshotLookups: [pid_t] = []

    init(pids: [pid_t] = [],
         snapshots: [pid_t: RunningAppSnapshot] = [:],
         windowOwnerPIDs: Set<pid_t> = []) {
        self.pids = pids
        self.snapshots = snapshots
        self.windowOwnerPIDs = windowOwnerPIDs
    }

    func liveProcessIDs() -> [pid_t] {
        liveProcessIDCalls += 1
        return pids
    }

    func runningAppSnapshot(forPID pid: pid_t) -> RunningAppSnapshot? {
        snapshotLookups.append(pid)
        return snapshots[pid]
    }

    func processIDsWithOnScreenWindows() -> Set<pid_t> {
        windowQueryCalls += 1
        return windowOwnerPIDs
    }

    func add(_ snapshot: RunningAppSnapshot) {
        pids.append(snapshot.pid)
        snapshots[snapshot.pid] = snapshot
    }

    func remove(pid: pid_t) {
        pids.removeAll { $0 == pid }
        snapshots[pid] = nil
        windowOwnerPIDs.remove(pid)
    }
}

private func fakeApp(_ pid: pid_t,
                     _ bundleID: String?,
                     policy: NSApplication.ActivationPolicy = .regular) -> RunningAppSnapshot {
    RunningAppSnapshot(
        pid: pid,
        bundleID: bundleID,
        localizedName: "App \(pid)",
        activationPolicy: policy,
        bundleURL: URL(fileURLWithPath: "/Applications/App\(pid).app")
    )
}

final class AppCatalogProcessListingTests: XCTestCase {
    // (a) 首次调用之后新出现的 pid 必须能在下一次调用里看到。
    //     这正是长期 sidecar 里 NSWorkspace 缓存做不到的事。
    func testNewProcessIsVisibleOnTheNextCall() {
        let listing = MutableProcessListing()
        for pid in pid_t(10_000)..<pid_t(10_100) {
            listing.add(fakeApp(pid, "com.example.app\(pid)"))
        }

        let first = AppCatalog.runningAppSnapshots(using: listing)
        XCTAssertEqual(first.count, 100)
        XCTAssertFalse(first.contains { $0.pid == 10_100 })
        XCTAssertEqual(listing.snapshotLookups.count, 100)

        // sidecar 存活期间用户新启动了一个 app。
        listing.add(fakeApp(10_100, "com.example.newcomer"))

        let second = AppCatalog.runningAppSnapshots(using: listing)
        XCTAssertEqual(second.count, 101)
        XCTAssertTrue(second.contains { $0.pid == 10_100 && $0.bundleID == "com.example.newcomer" })
        XCTAssertTrue(second.contains { $0.pid == 10_000 })

        // 每次调用都重新读进程表；窗口归属每次只做一次批量查询，不是逐 pid 查。
        XCTAssertEqual(listing.liveProcessIDCalls, 2)
        XCTAssertEqual(listing.windowQueryCalls, 2)
        XCTAssertEqual(listing.snapshotLookups.count, 100 + 101)
    }

    // (b) 已退出的 pid 不再返回。
    func testExitedProcessDisappears() {
        let listing = MutableProcessListing()
        for pid: pid_t in [10_001, 10_002, 10_003] {
            listing.add(fakeApp(pid, "com.example.\(pid)"))
        }
        XCTAssertEqual(AppCatalog.runningAppSnapshots(using: listing).count, 3)

        listing.remove(pid: 10_002)

        let after = AppCatalog.runningAppSnapshots(using: listing)
        XCTAssertEqual(after.map(\.pid), [10_001, 10_003])
        XCTAssertFalse(after.contains { $0.pid == 10_002 })
    }

    // (c) 过滤规则与旧实现保持一致：.regular 全收、.accessory 必须有可见窗口、helper 排除。
    func testFilteringRulesMatchPreviousBehavior() {
        let listing = MutableProcessListing()
        listing.add(fakeApp(10_010, "com.example.regular"))                              // 收
        listing.add(fakeApp(10_011, nil))                                                // 无 bundle id：不收
        listing.add(fakeApp(10_012, "com.example.accessory-visible", policy: .accessory)) // 有窗口：收
        listing.add(fakeApp(10_013, "com.example.accessory-hidden", policy: .accessory))  // 无窗口：不收
        listing.add(fakeApp(10_014, "com.example.prohibited", policy: .prohibited))       // 不收
        listing.add(fakeApp(10_015, "com.apple.dock"))                                    // helper：不收
        listing.pids.append(10_016)                                                       // 非 GUI 进程：无非 nil 元数据
        listing.windowOwnerPIDs = [10_012]

        let pids = Set(AppCatalog.runningAppSnapshots(using: listing).map(\.pid))
        XCTAssertEqual(pids, [10_010, 10_012])
    }

    // 生产实现的自检：libproc 枚举必须反映真实进程表（新起的能看到，退出的看不到）。
    func testLibprocListingReflectsLiveProcesses() throws {
        let listing = LibprocProcessListing()

        let before = listing.liveProcessIDs()
        XCTAssertTrue(before.contains(getpid()))
        XCTAssertTrue(before.allSatisfy { $0 > 0 })
        XCTAssertEqual(Set(before).count, before.count)

        let child = Process()
        child.executableURL = URL(fileURLWithPath: "/bin/sleep")
        child.arguments = ["30"]
        try child.run()
        defer { if child.isRunning { child.terminate() } }
        let childPID = child.processIdentifier

        // 新起的进程下一次枚举就能看到（NSWorkspace 的长生命周期缓存会漏掉它）。
        XCTAssertTrue(waitUntil(timeout: 5) { listing.liveProcessIDs().contains(childPID) })

        child.terminate()
        child.waitUntilExit()

        // 退出并回收后不再出现在枚举里。
        XCTAssertTrue(waitUntil(timeout: 5) { !listing.liveProcessIDs().contains(childPID) })
        XCTAssertNil(listing.runningAppSnapshot(forPID: childPID))
    }

    private func waitUntil(timeout: TimeInterval, _ condition: () -> Bool) -> Bool {
        let deadline = Date().addingTimeInterval(timeout)
        while Date() < deadline {
            if condition() { return true }
            usleep(50_000)
        }
        return false
    }
}
