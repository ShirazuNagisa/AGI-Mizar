/**
 * The Computer Use first-run wizard.
 *
 * Three numbered steps, each showing the state it can prove, one plain sentence
 * about it, and — when it cannot go on — the reason in the report's own words.
 * Readiness only turns true when both reports say so; see
 * `lib/computer-use-setup.ts` for the state machine.
 */
import { useEffect, useRef, useState } from 'react'
import type { Kernel, ToolDependencyReport } from '../../api'
import { Spinner } from '../../icons'
import {
  computerUseControlSnapshot,
  computerUseDshStatus,
  type ComputerUseControlView,
  type ComputerUseDshStatus,
} from '../../lib/computer-use-desktop'
import type { ComputerUseEnrollmentModel } from '../../lib/computer-use-enrollment'
import {
  dependencyGate,
  setupReadiness,
  setupSteps,
  type SetupSignals,
  type SetupStepState,
  type SetupStepStatus,
} from '../../lib/computer-use-setup'
import { failureMessage } from '../../lib/utils'
import { Button } from '../ui/button'
import { PanelGroup } from '../mizar/panel'
import { DependencyReport } from './DependencyReport'
import { DshEnrollmentForm } from './DshEnrollmentForm'
import { StatusMark } from './StatusMark'

const VERIFY_AUDIT_LIMIT = 20

const STATE_LABELS: Record<SetupStepState, string> = {
  ready: '已就绪',
  partial: '部分就绪',
  pending: '待完成',
  blocked: '需要处理',
  unavailable: '不可用',
}

function toneOf(state: SetupStepState): 'ok' | 'unknown' | 'missing' {
  if (state === 'ready') return 'ok'
  if (state === 'partial' || state === 'pending') return 'unknown'
  return 'missing'
}

function StepHeader({ step, busy }: { step: SetupStepStatus; busy: boolean }) {
  return (
    <div className="mb-2 flex flex-col gap-1" aria-busy={busy}>
      <div className="flex flex-wrap items-center gap-2">
        <StatusMark tone={toneOf(step.state)} />
        <span className="text-[12px]">{STATE_LABELS[step.state]}</span>
      </div>
      <p className="text-[12px] leading-5" role="status" aria-live="polite">
        {step.summary}
      </p>
      {step.blocker === null ? null : (
        <p className="break-words border border-border px-2.5 py-1.5 text-[11px] leading-5">
          {step.blocker}
        </p>
      )}
    </div>
  )
}

function ReadinessView({
  readiness,
}: {
  readiness: ReturnType<typeof setupReadiness>
}) {
  return (
    <div className="flex flex-col gap-2">
      <p className="text-[12px] leading-5">{readiness.headline}</p>
      {readiness.canDo.length === 0 ? null : (
        <div className="flex flex-col gap-1">
          <span className="text-[11px] text-muted-foreground">现在可以做的事</span>
          <ul className="flex flex-col gap-1">
            {readiness.canDo.map((line, index) => (
              <li key={`${index}:${line}`} className="text-[11px] leading-5">
                · {line}
              </li>
            ))}
          </ul>
        </div>
      )}
      {readiness.missing.length === 0 ? null : (
        <div className="flex flex-col gap-1">
          <span className="text-[11px] text-muted-foreground">还差什么</span>
          <ul className="flex flex-col gap-1">
            {readiness.missing.map((line, index) => (
              <li key={`${index}:${line}`} className="break-words text-[11px] leading-5">
                · {line}
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  )
}

export function ComputerUseSetupWizard({
  kernel,
  enrollment,
}: {
  kernel: Kernel
  enrollment: ComputerUseEnrollmentModel
}) {
  const [dependency, setDependency] = useState<ToolDependencyReport | null>(null)
  const [dependencyError, setDependencyError] = useState<string | null>(null)
  const [checking, setChecking] = useState(false)
  const [verification, setVerification] = useState<{
    status: ComputerUseDshStatus | null
    control: ComputerUseControlView | null
  } | null>(null)
  const [verifying, setVerifying] = useState(false)
  const [verifyError, setVerifyError] = useState<string | null>(null)
  const request = useRef(0)
  const mounted = useRef(true)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      request.current += 1
    }
  }, [])

  async function runChecks() {
    const requestId = ++request.current
    const selected = enrollment.profile.trim()
    setChecking(true)
    setVerifying(true)
    setDependencyError(null)
    setVerifyError(null)

    try {
      const report = await kernel.send<ToolDependencyReport>({
        op: 'tool_dependencies',
        tool: 'computer-use',
      })
      if (!mounted.current || requestId !== request.current) return
      setDependency(report)
    } catch (failure) {
      // Keep going: the status read still has something to say, and `verifying`
      // must be released in the phase below.
      if (mounted.current && requestId === request.current) {
        setDependencyError(failureMessage(failure, '检查依赖完整性没有成功'))
      }
    } finally {
      if (mounted.current && requestId === request.current) setChecking(false)
    }

    // Enrollment only exists in a desktop window; the browser preview stops here.
    if (!enrollment.desktopAvailable || selected === '') {
      if (mounted.current && requestId === request.current) {
        setVerification(null)
        setVerifying(false)
      }
      return
    }

    try {
      const status = await computerUseDshStatus(selected)
      if (!mounted.current || requestId !== request.current) return
      let control: ComputerUseControlView | null = null
      if (status.available && status.enrolled && status.running) {
        try {
          control = await computerUseControlSnapshot(selected, VERIFY_AUDIT_LIMIT)
        } catch (failure) {
          if (mounted.current && requestId === request.current) {
            setVerifyError(failureMessage(failure, '读取执行控制状态失败'))
          }
        }
      }
      if (!mounted.current || requestId !== request.current) return
      setVerification({ status, control })
    } catch (failure) {
      if (!mounted.current || requestId !== request.current) return
      setVerification(null)
      setVerifyError(failureMessage(failure, '读取 DSH 接入状态失败'))
    } finally {
      if (mounted.current && requestId === request.current) setVerifying(false)
    }
  }

  // One read on open: the page should show a verdict, not a blank step 1.
  useEffect(() => {
    void runChecks()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  const selected = enrollment.profile.trim()
  const busy = checking || verifying
  // Once the profile is confirmed (and after each enrollment change) read the
  // execution side once, so step 3 opens on a verdict instead of a button.
  const autoKey = useRef<string | null>(null)
  useEffect(() => {
    if (!enrollment.desktopAvailable || selected === '' || busy) return
    const status = enrollment.status
    if (status === null || status.profile !== selected) return
    const key = `${selected}:${String(status.enrolled)}:${String(status.running)}`
    if (autoKey.current === key) return
    autoKey.current = key
    void runChecks()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selected, enrollment.desktopAvailable, enrollment.status, busy])

  // A verification only counts for the profile it was read for.
  const freshStatus =
    verification !== null && verification.status !== null && verification.status.profile === selected
      ? verification.status
      : null
  const signals: SetupSignals = {
    desktopAvailable: enrollment.desktopAvailable,
    dependency,
    dependencyError,
    status: freshStatus ?? enrollment.status,
    statusError: enrollment.error,
    controlError: verifyError,
    profile: enrollment.profile,
    control: freshStatus === null ? null : (verification?.control ?? null),
  }
  const steps = setupSteps(signals)
  const gate = dependencyGate(dependency, dependencyError)
  const readiness = setupReadiness(signals)
  const step1 = steps.find((step) => step.id === 'dependencies')
  const step2 = steps.find((step) => step.id === 'enrollment')
  const step3 = steps.find((step) => step.id === 'verify')
  const fatalReason =
    gate.fatal.length > 0 || gate.unknown.length > 0
      ? [...gate.fatal, ...gate.unknown].map((item) => item.detail).join('；')
      : dependencyError

  return (
    <div className="flex flex-col gap-4">
      <p className="max-w-[52ch] text-[12px] leading-5 text-muted-foreground">
        按顺序完成 3 步。任何一步有致命项时，这里不会显示「已就绪」；浏览器预览里没有 DSH 接入的写入入口。
      </p>

      <PanelGroup title="第 1 步 · 依赖与门控诊断">
        {step1 === undefined ? null : <StepHeader step={step1} busy={checking} />}
        <DependencyReport
          kernel={kernel}
          report={dependency}
          error={dependencyError}
          checking={checking}
        />
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <Button size="sm" variant="outline" disabled={busy} onClick={() => void runChecks()}>
            {checking ? <Spinner /> : null}
            {checking ? '正在检查…' : '检查依赖和权限'}
          </Button>
          <span className="text-[11px] leading-5 text-muted-foreground">
            检查只读取状态，不会改动机器。
          </span>
        </div>
      </PanelGroup>

      <PanelGroup title="第 2 步 · DSH 接入">
        {step2 === undefined ? null : <StepHeader step={step2} busy={enrollment.checking} />}
        {enrollment.desktopAvailable ? (
          <DshEnrollmentForm
            model={enrollment}
            writeBlocked={!gate.canEnroll}
            writeBlockedReason={fatalReason}
          />
        ) : (
          <p className="text-[12px] leading-5 text-muted-foreground">
            当前窗口没有桌面 shell，DSH 接入不可用；这里不提供读取或保存入口。请在 macOS 桌面窗口里打开这个设置页。
          </p>
        )}
      </PanelGroup>

      <PanelGroup title="第 3 步 · 完成校验">
        {step3 === undefined ? null : <StepHeader step={step3} busy={verifying} />}
        <ReadinessView readiness={readiness} />
        <div className="mt-3 flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={busy || !enrollment.desktopAvailable}
            onClick={() => void runChecks()}
          >
            {verifying ? <Spinner /> : null}
            {verifying ? '正在校验…' : '重新校验'}
          </Button>
          <span className="text-[11px] leading-5 text-muted-foreground">
            用当前 profile 重新读取接入状态、依赖诊断和执行层报告。
          </span>
        </div>
      </PanelGroup>
    </div>
  )
}
