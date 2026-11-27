/**
 * Copy and gating for the "stop asking inside this session" switch.
 *
 * Kept free of imports so the browser-free test can load it: the hook that
 * talks to the host lives in `computer-use-session-approval-hook.ts`.
 */

/** The switch can only be flipped while the tool itself is on. */
export function sessionApprovalEditable(toolEnabled: boolean, saving: boolean): boolean {
  return toolEnabled && !saving
}

/** One sentence that says what the current state means for the next call. */
export function sessionApprovalSummary(enabled: boolean): string {
  return enabled
    ? '已开启：同一会话首次批准后，本次运行内的后续调用不再弹窗'
    : '已关闭：每次工具调用都会弹窗确认'
}
