import type { EngineId, EngineStatus } from '@/api'

/**
 * What an engine is, in one word.
 *
 * `connected` is deliberately not used here: it is the send gate ("can a prompt
 * go through"), and Claude Code / Codex answer true whenever they are
 * installed. `engaged` is the bridge answer — DSH while its plugin is attached,
 * Codex while its app-server is alive, Claude while its hooks, shim and hook
 * endpoint are in place. It does not depend on a turn running.
 */
export type EnginePhase = 'unknown' | 'missing' | 'unconfigured' | 'live' | 'idle'

/**
 * The phase of an engine.
 *
 * `assumeInstalled` is for surfaces that must not flash「本机未安装」on the
 * first paint before the snapshot arrives (the sidebar's lamp has always made
 * that call); without it a missing status is `unknown`.
 */
export function enginePhase(status: EngineStatus | undefined, assumeInstalled = false): EnginePhase {
  if (status === undefined) return assumeInstalled ? 'idle' : 'unknown'
  if (status.available === false) return 'missing'
  if (status.configured === false) return 'unconfigured'
  return status.engaged ? 'live' : 'idle'
}

/**
 * The phase as a person reads it.
 *
 * All three agents answer the same question now: is the bridge there, so the
 * operator can start a conversation? A turn running is not part of the label.
 */
export function enginePhaseLabel(phase: EnginePhase, _engine: EngineId): string {
  switch (phase) {
    case 'missing':
      return '本机未安装'
    case 'unconfigured':
      return '尚未配置'
    case 'live':
      return '已连接'
    case 'idle':
      return '未连接'
    default:
      return '未连接'
  }
}

/** The lamp's shape for a phase; `absent` is the dashed ring. */
export function enginePhaseDot(phase: EnginePhase): 'on' | 'off' | 'absent' {
  if (phase === 'live') return 'on'
  if (phase === 'missing') return 'absent'
  return 'off'
}
