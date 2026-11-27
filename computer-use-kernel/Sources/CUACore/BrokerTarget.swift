import Foundation

/// The exact app process and CGWindow selected by the broker.
public struct CUABrokerTarget: Equatable, Sendable {
    public let appBundleId: String
    public let appPid: pid_t
    public let window: WindowInfo

    public init(appBundleId: String, appPid: pid_t, window: WindowInfo) {
        self.appBundleId = appBundleId
        self.appPid = appPid
        self.window = window
    }
}

/// Pure validation used by broker mode and tests. It never resolves app names,
/// paths, or fuzzy bundle ids.
public enum CUABrokerTargetValidator {
    public static func resolve(
        appBundleId: String,
        windowId: Int,
        bundleIdsByPID: [pid_t: String],
        windows: [WindowInfo]
    ) throws -> CUABrokerTarget {
        guard !appBundleId.isEmpty,
              appBundleId.trimmingCharacters(in: .whitespacesAndNewlines) == appBundleId,
              !appBundleId.contains("/") else {
            throw CUAError.appDenied(appBundleId)
        }
        guard windowId > 0 else {
            throw CUAError.protocolViolation("windowId must be a positive CGWindowID")
        }

        let matches = windows.filter { $0.id == windowId }
        guard matches.count == 1, let window = matches.first else {
            throw CUAError.windowGone("CGWindowID \(windowId) is not a unique layer-0 window")
        }
        guard window.ownerPID > 0,
              bundleIdsByPID[window.ownerPID] == appBundleId else {
            throw CUAError.appDenied(
                "CGWindowID \(windowId) belongs to pid \(window.ownerPID) "
                + "(\(bundleIdsByPID[window.ownerPID] ?? "unknown bundle")), not \(appBundleId)"
            )
        }
        guard window.layer == 0, window.isOnScreen else {
            throw CUAError.windowGone(
                "CGWindowID \(windowId) is not an on-screen layer-0 window "
                + "(layer \(window.layer), onScreen \(window.isOnScreen))"
            )
        }

        return CUABrokerTarget(appBundleId: appBundleId, appPid: window.ownerPID, window: window)
    }
}
