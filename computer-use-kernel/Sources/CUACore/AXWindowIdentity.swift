import Foundation
import ApplicationServices
import CoreGraphics

/// 把 AX 窗口元素映射回它真正的 CGWindowID，并把「同一个窗口」的判定收敛到一处。
///
/// 为什么不能只读 `AXWindowNumber`：这个属性由 AppKit 的 accessibility 实现提供，
/// 并不是 AX 协议保证的。`com.apple.TextEdit` 的窗口对它直接返回
/// `kAXErrorAttributeUnsupported (-25205)`，连属性名都不出现。只看这个属性时，
/// 一个明显存在的窗口会被判成 `WINDOW_GONE`。
///
/// 这里的顺序是「先精确、再精确」：
/// 1. `AXWindowNumber`（有就用，权威）；
/// 2. HIServices 的 `_AXUIElementGetWindow`（Chrome 等应用长期使用的窗口号 SPI），
///    通过 dlsym 取，符号不存在时只是拿不到 id，绝不让 sidecar 启动失败。
///
/// 两路都拿不到 id 时返回 nil，由调用方失败关闭（或退回唯一 frame/title 匹配）。
public enum CUAAXWindowIdentity {
    private typealias GetWindowFunction =
        @convention(c) (AXUIElement, UnsafeMutablePointer<CGWindowID>) -> AXError

    /// `RTLD_DEFAULT`（`(void *)-2`）：在已加载镜像里找符号，不额外 dlopen 框架。
    private static let getWindowSymbol: GetWindowFunction? = {
        guard let symbol = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "_AXUIElementGetWindow") else {
            return nil
        }
        return unsafeBitCast(symbol, to: GetWindowFunction.self)
    }()

    /// 该 AX 窗口元素对应的 CGWindowID；拿不到就是 nil。
    public static func windowNumber(of element: AXElement) -> Int? {
        if let number = element.number("AXWindowNumber"), number > 0 {
            return Int(number)
        }
        guard let getWindowSymbol else { return nil }
        var windowID: CGWindowID = 0
        guard getWindowSymbol(element.raw, &windowID) == .success, windowID != 0 else {
            return nil
        }
        return Int(windowID)
    }
}

/// AX 窗口候选：只在纯逻辑层出现，方便单测。
public struct CUAAXWindowCandidate: Equatable, Sendable {
    public let index: Int
    public let windowNumber: Int?
    public let title: String?
    public let frame: CUARect?

    public init(index: Int, windowNumber: Int?, title: String?, frame: CUARect?) {
        self.index = index
        self.windowNumber = windowNumber
        self.title = title
        self.frame = frame
    }
}

/// 在进程的 AX 窗口列表里唯一定位 broker 批准的那个 CGWindowID。
///
/// 语义是「宁可失败也不猜」：
/// - 只要有一个候选能报出窗口号，窗口号就是权威的：必须精确命中且唯一，
///   没命中就是 nil（不能拿几何去挑另一个已知不同号的窗口）；
/// - 所有候选都报不出窗口号时（TextEdit 这类），退回「frame 与 CGWindow
///   边界一致」且 title 一致的唯一候选。容差 10pt 是因为 AX frame 与
///   CGWindow bounds 差一圈窗口边框/阴影（实测 TextEdit 差 4/3/8/6pt）；
/// - 候选不唯一 / 几何不符 / 标题不符都返回 nil。
public enum CUAAXWindowMatcher {
    public static func uniqueMatch(windowId: Int,
                                   frame: CUARect,
                                   title: String?,
                                   candidates: [CUAAXWindowCandidate],
                                   tolerance: Double = 10) -> Int? {
        guard windowId > 0 else { return nil }
        let identified = candidates.filter { $0.windowNumber != nil }
        if !identified.isEmpty {
            let exact = identified.filter { $0.windowNumber == windowId }
            return exact.count == 1 ? exact[0].index : nil
        }

        let byFrame = candidates.filter { candidate in
            guard let candidateFrame = candidate.frame else { return false }
            guard approximatelyEqual(candidateFrame.x, frame.x, tolerance),
                  approximatelyEqual(candidateFrame.y, frame.y, tolerance),
                  approximatelyEqual(candidateFrame.width, frame.width, tolerance),
                  approximatelyEqual(candidateFrame.height, frame.height, tolerance) else {
                return false
            }
            guard let title, !title.isEmpty else { return true }
            return candidate.title == title
        }
        return byFrame.count == 1 ? byFrame[0].index : nil
    }

    private static func approximatelyEqual(_ lhs: Double, _ rhs: Double, _ tolerance: Double) -> Bool {
        abs(lhs - rhs) <= tolerance
    }
}
