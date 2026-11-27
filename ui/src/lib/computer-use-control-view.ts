import type {
  ComputerUseApprovalSummary,
  ComputerUseAuditRecord,
  ComputerUseControlView,
  ComputerUsePhase,
} from './computer-use-desktop'

const PHASE_LABELS: Record<ComputerUsePhase, string> = {
  unavailable: '不可用',
  needs_permissions: '需要权限',
  ready: '就绪',
  awaiting_approval: '等待审批',
  running: '运行中',
  paused: '已暂停',
  takeover: '用户接管',
  recovering: '恢复中',
  stopped: '已停止',
  failed: '失败',
}

export function phaseLabel(phase: ComputerUsePhase | null): string {
  return phase === null ? '未读取' : PHASE_LABELS[phase]
}

export function controlFailureReason(
  view: ComputerUseControlView | null,
  profile: string,
): string | null {
  if (profile.trim() === '') return '请在上方选择并读取 DSH profile'
  if (view === null) return '尚未读取 broker 状态'
  if (!view.status.running) return 'Computer Use broker 未运行'
  if (view.profile !== profile) return 'broker 返回的 profile 与所选 profile 不匹配'
  return null
}

export function approvalSummary(approval: ComputerUseApprovalSummary): string {
  const target = [approval.appBundleId, approval.windowId].filter(Boolean).join(' / ')
  const digest = approval.actionDigest.slice(0, 12)
  return [
    approval.tool,
    target === '' ? '未知目标' : target,
    `#${approval.approvalId}`,
    digest === '' ? '' : digest,
  ]
    .filter(Boolean)
    .join(' · ')
}

export function auditSummary(record: ComputerUseAuditRecord): string {
  const actor = [record.clientId, record.sessionId].filter(Boolean).join(' / ')
  const action = [record.kind, record.tool, record.result].filter(Boolean).join(' · ')
  return actor === '' ? action : `${action} · ${actor}`
}

export function timestampLabel(unixMs: number | null): string {
  if (unixMs === null || !Number.isFinite(unixMs)) return '—'
  return new Date(unixMs).toLocaleString('zh-CN', {
    month: '2-digit',
    day: '2-digit',
    hour: '2-digit',
    minute: '2-digit',
    second: '2-digit',
    hour12: false,
  })
}
