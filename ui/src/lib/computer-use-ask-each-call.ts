/**
 * Copy and gating for the "ask before every Computer Use call" switch.
 *
 * Kept free of imports so the browser-free test can load it: the hook that
 * talks to the host lives in `computer-use-ask-each-call-hook.ts`.
 */

/** The switch can only be flipped while the tool itself is on. */
export function askEachCallEditable(toolEnabled: boolean, saving: boolean): boolean {
  return toolEnabled && !saving
}

/** One sentence that says what the current state means for the next call. */
export function askEachCallSummary(enabled: boolean): string {
  return enabled
    ? '已开启：每次电脑操作前都会弹窗，等你点「允许这一次」'
    : '已关闭（默认）：屏幕解锁且已登录时直接执行，不逐次弹窗'
}
