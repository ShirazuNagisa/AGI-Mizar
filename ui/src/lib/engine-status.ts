import type { EngineId, EngineStatus } from '@/api'

/**
 * What an engine is, in one word.
 *
 * `connected` is deliberately not used here: it is the send gate ("can a prompt
 * go through"), and Claude Code / Codex answer true whenever they are
 * installed, so it cannot tell a running turn from an idle one. `engaged` is
 * the live answer — DSH while its plugin is attached, the host engines only
 * while a turn runs.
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
 * Only DSH calls its idle state「未连接」: it is the one engine with a standing
 * connection to lose. Claude Code and Codex are「运行中」during a turn and
 *「空闲」between, because there is nothing to be disconnected from.
 */
export function enginePhaseLabel(phase: EnginePhase, engine: EngineId): string {
  switch (phase) {
    case 'missing':
      return '本机未安装'
    case 'unconfigured':
      return '尚未配置'
    case 'live':
      return engine === 'dsh' ? '已连接' : '运行中'
    case 'idle':
      return engine === 'dsh' ? '未连接' : '空闲'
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
