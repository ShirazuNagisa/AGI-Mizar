/**
 * Pure derivation for the Computer Use first-run wizard.
 *
 * The wizard may only say "ready" about things the two reports actually prove.
 * Everything here is fail-closed: an unchecked report, an `unknown` item, a
 * failed request, or a host that reports `available: false` /
 * `executionAvailable: false` all keep the surface away from "已就绪".
 */
import type { DependencyItem, ToolDependencyReport } from '../api'
import type { ComputerUseControlView, ComputerUseDshStatus } from './computer-use-desktop'

export type SetupStepId = 'dependencies' | 'enrollment' | 'verify'

/**
 * `ready`      the step's own goal is proven.
 * `partial`    the step can be left, but something downstream stays blocked
 *              (for the dependency step: macOS grants the kernel cannot give).
 * `pending`    nothing has been read yet, or a draft still has to be saved.
 * `blocked`    a fatal item or a failed request; do not continue.
 * `unavailable` the host cannot offer this step at all (browser preview).
 */
export type SetupStepState = 'ready' | 'partial' | 'pending' | 'blocked' | 'unavailable'

export interface SetupStepStatus {
  id: SetupStepId
  number: number
  title: string
  state: SetupStepState
  /** One plain sentence about what is true right now. */
  summary: string
  /** Why the next step cannot be reached, or why readiness stays false. */
  blocker: string | null
}

export interface SetupSignals {
  /** `computerUseDshDesktopAvailable()`: a macOS desktop window with the shell. */
  desktopAvailable: boolean
  dependency: ToolDependencyReport | null
  dependencyError: string | null
  status: ComputerUseDshStatus | null
  statusError: string | null
  /** A failed read of the broker/execution side; it does not imply the enrollment is broken. */
  controlError: string | null
  /** The profile draft in the input, not the host's default. */
  profile: string
  /** Broker snapshot, only meaningful when it belongs to the same profile. */
  control: ComputerUseControlView | null
}

export type SetupStage = 'unavailable' | 'blocked' | 'partial' | 'ready'

export interface SetupReadiness {
  stage: SetupStage
  /** The one flag the UI may use to draw "已就绪"; true only for `ready`. */
  ready: boolean
  headline: string
  /** What the operator can do right now, phrased as facts. */
  canDo: string[]
  /** What still stands in the way, verbatim from the reports. */
  missing: string[]
}

export interface DependencyGate {
  /** A report was read without a transport failure. */
  checked: boolean
  /** Non-ok items that stop even the enrollment write. */
  fatal: DependencyItem[]
  /** macOS grants: they stop execution, not the enrollment write. */
  permissions: DependencyItem[]
  /** Items whose state is unknown; fail closed, so they stop everything. */
  unknown: DependencyItem[]
  canEnroll: boolean
  canExecute: boolean
}

const EMPTY_GATE: DependencyGate = {
  checked: false,
  fatal: [],
  permissions: [],
  unknown: [],
  canEnroll: false,
  canExecute: false,
}

/** Items the kernel reports for `computer-use`, by id (crates/agi-core/src/tools.rs). */
const PERMISSION_IDS = new Set(['accessibility', 'screen'])

export function dependencyGate(
  dependency: ToolDependencyReport | null,
  dependencyError: string | null,
): DependencyGate {
  if (dependency === null || dependencyError !== null) return EMPTY_GATE
  const fatal: DependencyItem[] = []
  const permissions: DependencyItem[] = []
  const unknown: DependencyItem[] = []
  for (const item of dependency.items) {
    if (item.status === 'ok') continue
    if (item.status === 'unknown') {
      unknown.push(item)
      continue
    }
    if (PERMISSION_IDS.has(item.id)) {
      permissions.push(item)
      continue
    }
    // Any other non-ok verdict (missing/outdated, or an id this page does not
    // know) blocks the write: an unrecognised failure is not a green light.
    fatal.push(item)
  }
  // An empty report proves nothing, so it cannot unlock the write either.
  const canEnroll = fatal.length === 0 && unknown.length === 0 && dependency.items.length > 0
  return {
    checked: true,
    fatal,
    permissions,
    unknown,
    canEnroll,
    canExecute: canEnroll && permissions.length === 0,
  }
}

function describeItem(item: DependencyItem): string {
  return `${item.label}：${item.detail}`
}

function joinDetails(items: DependencyItem[]): string {
  return items.map(describeItem).join('；')
}

function dependencyStep(signals: SetupSignals, gate: DependencyGate): SetupStepStatus {
  const base = { id: 'dependencies', number: 1, title: '依赖与门控诊断' } as const
  if (signals.dependencyError !== null) {
    return {
      ...base,
      state: 'blocked',
      summary: '依赖检查没有完成，下面的状态不可用。',
      blocker: signals.dependencyError,
    }
  }
  if (signals.dependency === null) {
    return {
      ...base,
      state: 'pending',
      summary: '还没有检查这台机器的组件、门控和系统权限。',
      blocker: '先点「检查依赖和权限」。',
    }
  }
  if (gate.fatal.length > 0 || gate.unknown.length > 0) {
    return {
      ...base,
      state: 'blocked',
      summary: '有致命项没解决，现在不能继续。',
      blocker: joinDetails([...gate.fatal, ...gate.unknown]),
    }
  }
  if (signals.dependency.items.length === 0) {
    return {
      ...base,
      state: 'blocked',
      summary: '依赖报告没有返回任何检查项，按未通过处理。',
      blocker: '没有可判断的检查项。',
    }
  }
  if (gate.permissions.length > 0) {
    return {
      ...base,
      state: 'partial',
      summary: '组件和门控已具备，但系统授权还没给全。',
      blocker: null,
    }
  }
  return {
    ...base,
    state: 'ready',
    summary: '组件、门控和系统授权都已就绪。',
    blocker: null,
  }
}

function enrollmentStep(signals: SetupSignals, gate: DependencyGate): SetupStepStatus {
  const base = { id: 'enrollment', number: 2, title: 'DSH 接入（enrollment）' } as const
  const selected = signals.profile.trim()
  if (!signals.desktopAvailable) {
    return {
      ...base,
      state: 'unavailable',
      summary: 'DSH 接入只在 macOS 桌面窗口里提供，浏览器预览没有写入入口。',
      blocker: '在当前窗口里不可用。',
    }
  }
  // The write is gated by step 1: a fatal or unknown item keeps it disabled, so
  // this step may not report itself ready either.
  if (signals.dependencyError !== null) {
    return {
      ...base,
      state: 'blocked',
      summary: '第 1 步的依赖检查没有完成，接入写入已停用。',
      blocker: signals.dependencyError,
    }
  }
  if (!gate.checked) {
    return {
      ...base,
      state: 'pending',
      summary: '依赖还没检查，接入写入暂不可用。',
      blocker: '先完成第 1 步的依赖检查。',
    }
  }
  if (!gate.canEnroll) {
    return {
      ...base,
      state: 'blocked',
      summary: '第 1 步有致命项，接入写入已停用。',
      blocker: joinDetails([...gate.fatal, ...gate.unknown]),
    }
  }
  if (signals.statusError !== null) {
    return {
      ...base,
      state: 'blocked',
      summary: 'DSH 接入状态读取或保存失败。',
      blocker: signals.statusError,
    }
  }
  if (signals.status === null) {
    return {
      ...base,
      state: 'pending',
      summary: '还没有读取所选 profile 的接入状态。',
      blocker: '先读取状态。',
    }
  }
  if (!signals.status.available) {
    return {
      ...base,
      state: 'blocked',
      summary: '宿主报告 Computer Use 当前不可用。',
      blocker: signals.status.detail.trim() === '' ? '宿主不可用。' : signals.status.detail,
    }
  }
  if (selected === '' || signals.status.profile !== selected) {
    return {
      ...base,
      state: 'pending',
      summary: 'profile 还没确认，保存前要先读取它的状态。',
      blocker: '读取所选 profile 的状态后才能保存。',
    }
  }
  if (!signals.status.enrolled) {
    return {
      ...base,
      state: 'partial',
      summary: `profile「${selected}」还没有登记接入。`,
      blocker: '打开接入开关并点「保存」后才会写入。',
    }
  }
  return {
    ...base,
    state: 'ready',
    summary: signals.status.running
      ? `已登记到 profile「${selected}」，broker 正在运行。`
      : `已登记到 profile「${selected}」，broker 尚未运行（首次使用时才启动）。`,
    blocker: null,
  }
}

function verifyStep(signals: SetupSignals, gate: DependencyGate): SetupStepStatus {
  const base = { id: 'verify', number: 3, title: '完成校验' } as const
  if (!signals.desktopAvailable) {
    return {
      ...base,
      state: 'unavailable',
      summary: '浏览器预览里没有 DSH 接入，完成校验不可用。',
      blocker: '在当前窗口里不可用。',
    }
  }
  if (signals.dependencyError !== null) {
    return {
      ...base,
      state: 'blocked',
      summary: '依赖检查失败，无法给出完成校验的结论。',
      blocker: signals.dependencyError,
    }
  }
  if (signals.dependency === null) {
    return {
      ...base,
      state: 'pending',
      summary: '还没有校验过依赖和接入状态。',
      blocker: '先点「重新校验」。',
    }
  }
  const readiness = readinessOf(signals, gate)
  if (readiness.stage === 'ready') {
    return { ...base, state: 'ready', summary: readiness.headline, blocker: null }
  }
  return {
    ...base,
    state: readiness.stage === 'partial' ? 'partial' : 'blocked',
    summary: readiness.headline,
    blocker: readiness.missing.length === 0 ? null : readiness.missing.join('；'),
  }
}

export function setupSteps(signals: SetupSignals): SetupStepStatus[] {
  const gate = dependencyGate(signals.dependency, signals.dependencyError)
  return [dependencyStep(signals, gate), enrollmentStep(signals, gate), verifyStep(signals, gate)]
}

/** Whether the wizard may act on what comes after `id`. */
export function canContinue(steps: SetupStepStatus[], id: SetupStepId): boolean {
  const step = steps.find((entry) => entry.id === id)
  if (step === undefined) return false
  if (step.state === 'ready') return true
  // Missing macOS grants stop execution, not enrollment.
  return id === 'dependencies' && step.state === 'partial'
}

function readinessOf(signals: SetupSignals, gate: DependencyGate): SetupReadiness {
  const missing: string[] = []
  const canDo: string[] = []
  const selected = signals.profile.trim()

  if (!signals.desktopAvailable) {
    return {
      stage: 'unavailable',
      ready: false,
      headline: 'DSH 接入和运行控制只在 macOS 桌面窗口里可用。',
      canDo: [],
      missing: ['当前窗口没有桌面 shell，不能读取或写入 DSH 接入。'],
    }
  }

  if (signals.dependencyError !== null) missing.push(signals.dependencyError)
  if (signals.statusError !== null) missing.push(signals.statusError)
  if (signals.controlError !== null) missing.push(signals.controlError)
  if (signals.dependency === null) missing.push('还没有检查依赖完整性。')
  if (signals.status === null) missing.push('还没有读取 DSH 接入状态。')
  if (gate.fatal.length > 0 || gate.unknown.length > 0) {
    missing.push(joinDetails([...gate.fatal, ...gate.unknown]))
  }
  if (gate.permissions.length > 0) missing.push(joinDetails(gate.permissions))

  const status = signals.status
  if (status !== null) {
    if (!status.available) {
      missing.push(status.detail.trim() === '' ? '宿主报告不可用。' : `宿主不可用：${status.detail}`)
    }
    if (selected !== '' && status.profile !== selected) {
      missing.push(`broker 返回的 profile「${status.profile ?? '未选择'}」与所选 profile 不一致。`)
    }
    if (!status.enrolled) missing.push('还没有为所选 profile 保存 DSH 接入。')
    if (status.enrolled && !status.running) missing.push('broker 还没有运行。')
    if (status.enrolled) canDo.push(`DSH profile「${status.profile ?? selected}」已登记。`)
    if (status.running) canDo.push('broker 正在运行，可以在下方「运行控制」里暂停、接管或停止。')
  }

  const control = signals.control
  if (status !== null && status.enrolled && status.running) {
    if (control === null) {
      missing.push('执行层状态还没读取。')
    } else {
      if (!control.status.running) missing.push('Broker 未运行（控制面）。')
      if (!control.status.executionAvailable) {
        missing.push(
          control.status.unavailableReason?.trim() === ''
            ? '执行层报告不可用。'
            : (control.status.unavailableReason ?? '执行层报告不可用。'),
        )
      } else if (gate.permissions.length === 0) {
        canDo.push('执行层报告可用；每个 Computer Use 请求仍需逐次确认。')
      }
    }
  }

  // Fail closed: any missing line keeps the surface away from "ready".
  if (missing.length > 0) {
    const partial =
      gate.fatal.length === 0 &&
      gate.unknown.length === 0 &&
      signals.dependencyError === null &&
      signals.dependency !== null &&
      status !== null &&
      status.available &&
      status.enrolled
    return {
      stage: partial ? 'partial' : 'blocked',
      ready: false,
      headline: partial
        ? '接入已保存，但执行层还没就绪。'
        : '现在还不能使用：先解决下面列出的项。',
      canDo,
      missing,
    }
  }

  return {
    stage: 'ready',
    ready: true,
    headline: '现在可以使用 Computer Use。',
    canDo,
    missing,
  }
}

export function setupReadiness(signals: SetupSignals): SetupReadiness {
  return readinessOf(signals, dependencyGate(signals.dependency, signals.dependencyError))
}
