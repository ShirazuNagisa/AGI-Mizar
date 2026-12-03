/**
 * The per-app approval map shown in Computer Use settings.
 *
 * The host stores `tools.computerUseAppApprovals` as a bundle id → level map;
 * this module only turns that map into rows, labels and a revoke result. Kept
 * free of imports so the browser-free test can load it: the hook that talks to
 * the host lives in `computer-use-app-approvals-hook.ts`.
 */

/** What the host remembers for one app. */
export type ComputerUseAppApprovalLevel = 'always' | 'never'

export type ComputerUseAppApprovals = Record<string, ComputerUseAppApprovalLevel>

/** App names the host could resolve, keyed by bundle id. */
export type ComputerUseAppNames = Record<string, string>

/** The empty list explains the first-run flow instead of showing nothing. */
export const APP_APPROVALS_EMPTY_TEXT = '还没有单独拒绝或撤销任何应用。开关打开后所有操作直接执行，确认由模型在对话里完成。'

/** One line under the ask-each-call switch: what the next app operation does. */
export const ASK_EACH_CALL_HINT =
  '关闭时每个应用首次询问、之后本会话放行；打开时每次都问。'

const LEVEL_LABELS: Record<ComputerUseAppApprovalLevel, string> = {
  always: '始终允许',
  never: '已拒绝',
}

/** The host answers with a string; only these two values are approvals. */
export function isAppApprovalLevel(value: unknown): value is ComputerUseAppApprovalLevel {
  return value === 'always' || value === 'never'
}

/** The authorization level as the row shows it. */
export function appApprovalLabel(level: ComputerUseAppApprovalLevel): string {
  return LEVEL_LABELS[level]
}

/**
 * The host's stored map, with blank ids and unknown levels dropped.
 *
 * A level this build does not know cannot be rendered or revoked correctly, so
 * it never becomes a row: the host stays the only writer of the real map.
 */
export function appApprovalsFromHost(raw: unknown): ComputerUseAppApprovals {
  if (raw === null || typeof raw !== 'object' || Array.isArray(raw)) return {}
  const approvals: ComputerUseAppApprovals = {}
  for (const [rawBundleId, rawLevel] of Object.entries(raw as Record<string, unknown>)) {
    const bundleId = rawBundleId.trim()
    if (bundleId === '' || !isAppApprovalLevel(rawLevel)) continue
    approvals[bundleId] = rawLevel
  }
  return approvals
}

export interface ComputerUseAppApprovalEntry {
  bundleId: string
  /** The resolved app name, or the bundle id when the host could not name it. */
  name: string
  level: ComputerUseAppApprovalLevel
  /** The level as the badge shows it. */
  label: string
}

/**
 * One row per stored approval: always-allowed first, then refused, each group
 * ordered by display name. Sorting lives here so the list cannot reorder
 * itself between renders.
 */
export function appApprovalEntries(
  approvals: ComputerUseAppApprovals,
  names: ComputerUseAppNames = {},
): ComputerUseAppApprovalEntry[] {
  return Object.entries(approvals)
    .map(([bundleId, level]) => {
      const resolved = (names[bundleId] ?? '').trim()
      return {
        bundleId,
        name: resolved === '' ? bundleId : resolved,
        level,
        label: appApprovalLabel(level),
      }
    })
    .sort((left, right) => {
      if (left.level !== right.level) return left.level === 'always' ? -1 : 1
      const leftName = left.name.toLowerCase()
      const rightName = right.name.toLowerCase()
      if (leftName !== rightName) return leftName < rightName ? -1 : 1
      if (left.bundleId === right.bundleId) return 0
      return left.bundleId < right.bundleId ? -1 : 1
    })
}

/** The map without this app; the stored object is never mutated. */
export function revokeAppApproval(
  approvals: ComputerUseAppApprovals,
  bundleId: string,
): ComputerUseAppApprovals {
  const next: ComputerUseAppApprovals = { ...approvals }
  delete next[bundleId]
  return next
}
