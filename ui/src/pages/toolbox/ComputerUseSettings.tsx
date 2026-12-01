/** Computer Use preferences and the first-run setup wizard. */
import { useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { Check } from 'lucide-react'
import type { DependencyItem, Kernel, ToolDependencyReport, ToolView } from '@/api'
import { Notice } from '@/components/mizar/notice'
import { StatusDot, type DotState } from '@/components/mizar/status-dot'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Spinner } from '@/components/ui/spinner'
import { Switch } from '@/components/ui/switch'
import { cn } from '@/lib/utils'
import { isMac } from '@/platform'
import {
  computerUseControlSnapshot,
  computerUseDshStatus,
  type ComputerUseControlView,
  type ComputerUseDshStatus,
} from '@/lib/computer-use-desktop'
import { useComputerUseEnrollment, type ComputerUseEnrollmentModel } from '@/lib/computer-use-enrollment'
import { useComputerUseAskEachCall } from '@/lib/computer-use-ask-each-call-hook'
import { useComputerUseSessionApproval } from '@/lib/computer-use-session-approval-hook'
import {
  dependencyGate,
  setupReadiness,
  setupSteps,
  type SetupSignals,
  type SetupStepState,
  type SetupStepStatus,
} from '@/lib/computer-use-setup'
import { failureMessage } from '@/lib/utils'
import { ComputerUseControlPanel } from './ComputerUseControlPanel'

const VERIFY_AUDIT_LIMIT = 20

/**
 * Computer Use ships on macOS only; the host reports the tool as unavailable
 * elsewhere, and this page must not look broken on Windows and Linux.
 */
const MAC_ONLY_NOTE = 'Computer Use 目前仅在 macOS 提供，Windows / Linux 将在下个版本支持。'

const STATE_LABELS: Record<SetupStepState, string> = {
  ready: '已就绪',
  partial: '部分就绪',
  pending: '待完成',
  blocked: '需要处理',
  unavailable: '不可用',
}

const PANE_LABELS: Record<string, string> = {
  accessibility: '辅助功能',
  screen: '屏幕录制',
}

function badgeVariant(state: SetupStepState): 'success' | 'secondary' | 'destructive' {
  if (state === 'ready') return 'success'
  if (state === 'partial' || state === 'pending') return 'secondary'
  return 'destructive'
}

function dependencyDot(status: DependencyItem['status']): DotState {
  if (status === 'ok') return 'on'
  if (status === 'unknown') return 'warn'
  return 'off'
}

export function ComputerUseSettings({
  tool,
  kernel,
  busy,
  onToggle,
}: {
  tool: ToolView
  kernel: Kernel
  busy: boolean
  onToggle: (enabled: boolean) => void
}) {
  // The switch, the wizard and the approval policy are all macOS-only for now.
  // Windows and Linux show a disabled switch and one sentence instead.
  const macOS = isMac()
  const enrollment = useComputerUseEnrollment(tool.enabled)
  const askEachCall = useComputerUseAskEachCall(tool.enabled)
  const sessionApproval = useComputerUseSessionApproval(tool.enabled)
  const selected = enrollment.profile.trim()
  const profileMatches = enrollment.status !== null && selected !== '' && enrollment.status.profile === selected
  const controlProfile = profileMatches ? selected : ''
  // Never present or report an enabled tool off macOS, whatever the snapshot says.
  const enabled = macOS && tool.enabled

  return (
    <div className="flex flex-col gap-8">
      <p className="text-sm text-muted-foreground">
        {macOS
          ? '管理本机应用的电脑操作功能。下面的向导会逐步检查组件、系统权限和 DSH 接入。'
          : '管理本机应用的电脑操作功能。这个工具目前只在 macOS 桌面窗口里可设置。'}
      </p>

      <ListGroup title="开关">
        <ListRow
          title={
            <span className="flex min-w-0 items-center gap-2">
              <span className="truncate">启用 computer use</span>
              <Badge variant="warning" size="sm" className="shrink-0">
                实验性
              </Badge>
            </span>
          }
          description={
            macOS
              ? tool.available
                ? '初次使用前，请按向导完成依赖检查、系统授权和 DSH 接入。'
                : tool.detail
              : undefined
          }
          trailing={
            <Switch
              checked={enabled}
              disabled={!macOS || !tool.available || busy}
              aria-label={`computer use${enabled ? '已开启' : '已关闭'}`}
              onCheckedChange={(next) => {
                // No host support yet: no code path may report an enable here.
                if (!macOS) return
                onToggle(next)
              }}
            />
          }
        />
        {macOS ? null : (
          <div className="px-4 py-3">
            <Notice tone="warning">{MAC_ONLY_NOTE}</Notice>
          </div>
        )}
      </ListGroup>

      {macOS ? (
        <>
          <ListGroup title="确认方式">
            <ListRow
              title="每次操作前询问"
              description={
                <span className="flex flex-col gap-1">
                  <span>
                    {enabled
                      ? askEachCall.summary
                      : '先启用 computer use，才能修改这个选项。'}
                  </span>
                  {enabled ? (
                    <span>
                      关闭时只要屏幕已解锁且已登录就直接允许，不再弹窗；锁屏或无人登录仍然一律拒绝。
                      打开后恢复逐次弹框（包括浮在其他应用上方的审批框）。
                    </span>
                  ) : null}
                </span>
              }
              trailing={
                <Switch
                  checked={askEachCall.enabled}
                  disabled={!askEachCall.desktopAvailable || !askEachCall.editable}
                  aria-label={`每次操作前询问${askEachCall.enabled ? '已开启' : '已关闭'}`}
                  onCheckedChange={(next) => void askEachCall.setEnabled(next)}
                />
              }
            />
            {askEachCall.error === null ? null : (
              <div className="px-4 py-3">
                <Notice tone="error">{askEachCall.error}</Notice>
              </div>
            )}
            <ListRow
              title="本会话内不再逐次确认（同一会话首次仍需确认）"
              description={
                <span className="flex flex-col gap-1">
                  <span>
                    {enabled
                      ? sessionApproval.summary
                      : '先启用 computer use，才能修改这个选项。'}
                  </span>
                  {enabled ? (
                    <span>
                      只对本次运行有效：批准过的会话记在内存里，broker 重启后从逐次确认重新开始；
                      关掉开关立即恢复逐次确认。仅在打开「每次操作前询问」时有意义。
                    </span>
                  ) : null}
                </span>
              }
              trailing={
                <Switch
                  checked={sessionApproval.enabled}
                  disabled={!sessionApproval.desktopAvailable || !sessionApproval.editable}
                  aria-label={`本会话内不再逐次确认${sessionApproval.enabled ? '已开启' : '已关闭'}`}
                  onCheckedChange={(next) => void sessionApproval.setEnabled(next)}
                />
              }
            />
            {sessionApproval.error === null ? null : (
              <div className="px-4 py-3">
                <Notice tone="error">{sessionApproval.error}</Notice>
              </div>
            )}
          </ListGroup>

          <ComputerUseSetupWizard kernel={kernel} enrollment={enrollment} />

          {enrollment.desktopAvailable ? (
            <ComputerUseControlPanel
              profile={controlProfile}
              desktopAvailable={enrollment.desktopAvailable}
              computerUseEnabled={enabled}
            />
          ) : null}
        </>
      ) : null}
    </div>
  )
}

function StepCard({
  step,
  title,
  busy,
  children,
}: {
  step: SetupStepStatus | undefined
  title: string
  busy: boolean
  children: ReactNode
}) {
  const ready = step?.state === 'ready'
  return (
    <Card className="gap-3 py-0">
      <div className="flex items-center gap-2.5 px-5 pt-5" aria-busy={busy}>
        <span
          className={cn(
            'flex size-6 shrink-0 items-center justify-center rounded-full text-xs font-semibold tabular-nums',
            ready ? 'bg-success/15 text-success' : 'bg-muted',
          )}
        >
          {ready ? <Check className="size-3" aria-hidden /> : step?.number}
        </span>
        <span className="text-headline">{title}</span>
        {step === undefined ? null : (
          <Badge variant={badgeVariant(step.state)} size="sm" className="ml-auto">
            {STATE_LABELS[step.state]}
          </Badge>
        )}
      </div>
      <div className="flex flex-col gap-3 px-5 pb-5">
        {step === undefined ? null : (
          <>
            <p className="text-sm" role="status" aria-live="polite">
              {step.summary}
            </p>
            {step.blocker === null ? null : <Notice tone="warning">{step.blocker}</Notice>}
          </>
        )}
        {children}
      </div>
    </Card>
  )
}

function ReadinessView({
  readiness,
}: {
  readiness: ReturnType<typeof setupReadiness>
}) {
  return (
    <div className="flex flex-col gap-2">
      <p className="text-sm">{readiness.headline}</p>
      {readiness.canDo.length === 0 ? null : (
        <div className="flex flex-col gap-1">
          <span className="text-footnote text-muted-foreground">现在可以做的事</span>
          <ul className="flex flex-col gap-1">
            {readiness.canDo.map((line, index) => (
              <li key={`${index}:${line}`} className="text-sm">
                · {line}
              </li>
            ))}
          </ul>
        </div>
      )}
      {readiness.missing.length === 0 ? null : (
        <div className="flex flex-col gap-1">
          <span className="text-footnote text-muted-foreground">还差什么</span>
          <ul className="flex flex-col gap-1">
            {readiness.missing.map((line, index) => (
              <li key={`${index}:${line}`} className="break-words text-sm">
                · {line}
              </li>
            ))}
          </ul>
        </div>
      )}
    </div>
  )
}

/**
 * The Computer Use first-run wizard.
 *
 * Three numbered steps, each showing the state it can prove, one plain sentence
 * about it, and — when it cannot go on — the reason in the report's own words.
 */
function ComputerUseSetupWizard({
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
      <p className="text-sm text-muted-foreground">
        按顺序完成 3 步。任何一步有致命项时，这里不会显示「已就绪」；浏览器预览里没有 DSH 接入的写入入口。
      </p>

      <StepCard step={step1} title="第 1 步 · 依赖与门控诊断" busy={checking}>
        <DependencyReport kernel={kernel} report={dependency} error={dependencyError} checking={checking} />
        <div className="flex flex-wrap items-center gap-2">
          <Button size="sm" variant="outline" disabled={busy} onClick={() => void runChecks()}>
            {checking ? <Spinner /> : null}
            {checking ? '正在检查…' : '检查依赖和权限'}
          </Button>
          <span className="text-footnote text-muted-foreground">检查只读取状态，不会改动机器。</span>
        </div>
      </StepCard>

      <StepCard step={step2} title="第 2 步 · DSH 接入" busy={enrollment.checking}>
        {enrollment.desktopAvailable ? (
          <DshEnrollmentForm model={enrollment} writeBlocked={!gate.canEnroll} writeBlockedReason={fatalReason} />
        ) : (
          <p className="text-sm text-muted-foreground">
            当前窗口没有桌面 shell，DSH 接入不可用；这里不提供读取或保存入口。请在 macOS 桌面窗口里打开这个设置页。
          </p>
        )}
      </StepCard>

      <StepCard step={step3} title="第 3 步 · 完成校验" busy={verifying}>
        <ReadinessView readiness={readiness} />
        <div className="flex flex-wrap items-center gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={busy || !enrollment.desktopAvailable}
            onClick={() => void runChecks()}
          >
            {verifying ? <Spinner /> : null}
            {verifying ? '正在校验…' : '重新校验'}
          </Button>
          <span className="text-footnote text-muted-foreground">
            用当前 profile 重新读取接入状态、依赖诊断和执行层报告。
          </span>
        </div>
      </StepCard>
    </div>
  )
}

function DependencyReport({
  kernel,
  report,
  error,
  checking,
}: {
  kernel: Kernel
  report: ToolDependencyReport | null
  error: string | null
  checking: boolean
}) {
  const [opening, setOpening] = useState<string | null>(null)
  const [paneError, setPaneError] = useState<string | null>(null)

  async function openPane(item: string) {
    if (opening !== null) return
    setOpening(item)
    setPaneError(null)
    try {
      await kernel.send({ op: 'tool_permission_pane', tool: 'computer-use', item })
    } catch (failure) {
      setPaneError(failureMessage(failure, '打不开系统设置'))
    } finally {
      setOpening(null)
    }
  }

  if (error !== null) {
    return <Notice tone="error">依赖检查没有完成：{error}</Notice>
  }
  if (report === null) {
    return (
      <p className="text-sm text-muted-foreground" role="status" aria-live="polite">
        {checking ? '正在读取组件和权限状态…' : '还没有检查结果。'}
      </p>
    )
  }

  const needsPane = report.items.filter(
    (item) => PANE_LABELS[item.id] !== undefined && item.status !== 'ok',
  )
  return (
    <div className="flex flex-col gap-2" aria-busy={checking}>
      <p className="text-sm">{report.summary}</p>
      <ul className="flex flex-col divide-y">
        {report.items.map((item) => (
          <li key={item.id} className="flex items-start gap-3 py-2">
            <span className="mt-1.5">
              <StatusDot state={dependencyDot(item.status)} label={item.label} />
            </span>
            <span className="flex min-w-0 flex-col gap-0.5">
              <span className="text-sm">{item.label}</span>
              <span className="break-words text-footnote text-muted-foreground">{item.detail}</span>
              {item.fix === null ? null : (
                <span className="text-footnote text-muted-foreground">修复：{item.fix}</span>
              )}
            </span>
          </li>
        ))}
      </ul>
      {report.repaired.length === 0 ? null : (
        <ul className="flex flex-col gap-1">
          {report.repaired.map((line) => (
            <li key={line} className="text-footnote">
              · {line}
            </li>
          ))}
        </ul>
      )}
      {report.hint === null ? null : (
        <p className="text-footnote text-muted-foreground">{report.hint}</p>
      )}
      {needsPane.length === 0 ? null : (
        <div className="flex flex-wrap gap-2">
          {needsPane.map((item) => {
            const pane = PANE_LABELS[item.id] ?? item.label
            return (
              <Button
                key={item.id}
                size="sm"
                variant="outline"
                disabled={opening !== null}
                onClick={() => void openPane(item.id)}
              >
                {opening === item.id ? <Spinner /> : null}
                打开「{pane}」
              </Button>
            )
          })}
        </div>
      )}
      {paneError === null ? null : <Notice tone="error">{paneError}</Notice>}
    </div>
  )
}

function HostStatus({ model }: { model: ComputerUseEnrollmentModel }) {
  if (model.status === null) {
    return (
      <p className="text-sm text-muted-foreground" role="status" aria-live="polite">
        {model.checking ? '正在读取 DSH 接入状态…' : '还没有读取到 DSH 接入状态。'}
      </p>
    )
  }
  return (
    <div className="flex flex-col gap-2" role="status" aria-live="polite" aria-atomic="true">
      <dl className="grid grid-cols-[96px_1fr] gap-x-4 gap-y-2 text-sm">
        <dt className="text-muted-foreground">宿主</dt>
        <dd>{model.status.available ? '可用' : '不可用'}</dd>
        <dt className="text-muted-foreground">Profile</dt>
        <dd className="break-all font-mono">{model.status.profile ?? '未选择'}</dd>
        <dt className="text-muted-foreground">托管配置</dt>
        <dd>{model.status.enrolled ? '已启用' : '未启用'}</dd>
        <dt className="text-muted-foreground">运行状态</dt>
        <dd>{model.status.running ? '运行中' : '未运行'}</dd>
      </dl>
      {model.status.detail === '' ? null : (
        <p className="break-words text-footnote text-muted-foreground">{model.status.detail}</p>
      )}
    </div>
  )
}

function DshEnrollmentForm({
  model,
  writeBlocked,
  writeBlockedReason,
}: {
  model: ComputerUseEnrollmentModel
  /** Step 1 has a fatal item; the save button is disabled rather than hidden. */
  writeBlocked: boolean
  writeBlockedReason: string | null
}) {
  const enrolled = model.status?.enrolled ?? false
  const [draft, setDraft] = useState(enrolled)

  // A successful read or save is the new baseline for the draft.
  useEffect(() => {
    setDraft(enrolled)
  }, [enrolled, model.status?.profile])

  const dirty = draft !== enrolled
  const targetAvailable = draft ? model.status?.available === true : true
  const canSave = model.idle && model.statusMatchesProfile && !writeBlocked && dirty && targetAvailable

  return (
    <div className="flex flex-col gap-3" aria-busy={!model.idle}>
      <p className="text-footnote text-muted-foreground">
        接入会写入所选 DSH profile 的托管配置；下发后每次 Computer Use 请求仍需逐次确认。
      </p>

      <Field>
        <FieldLabel htmlFor="computer-use-profile">DSH profile</FieldLabel>
        <Input
          id="computer-use-profile"
          className="font-mono text-footnote"
          value={model.profile}
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          disabled={!model.idle}
          onChange={(event) => model.setProfile(event.target.value)}
          placeholder="desktop"
          aria-label="DSH profile"
        />
        <FieldDescription>更改 profile 后需要重新读取状态。</FieldDescription>
      </Field>

      <ListRow
        className="px-0"
        title="保存后启用 Computer Use 接入"
        description="只改草稿；点「保存」才会写入，关闭后保存即撤销。"
        trailing={
          <Switch
            checked={draft}
            disabled={!model.idle || !model.statusMatchesProfile}
            aria-label={`DSH 接入${draft ? '将启用' : '将撤销'}`}
            onCheckedChange={setDraft}
          />
        }
      />

      <HostStatus model={model} />

      <div className="flex flex-wrap items-center gap-2">
        <Button size="sm" variant="outline" disabled={!model.idle} onClick={() => void model.readStatus()}>
          {model.checking ? <Spinner /> : null}
          {model.checking ? '正在读取…' : '读取状态'}
        </Button>
        <Button size="sm" variant="outline" disabled={!canSave} onClick={() => void model.configure(draft)}>
          {model.configuring !== null ? <Spinner /> : null}
          {model.configuring === 'enable'
            ? '正在保存…'
            : model.configuring === 'disable'
              ? '正在撤销…'
              : draft
                ? '保存接入'
                : '保存撤销'}
        </Button>
        {dirty ? <span className="text-footnote text-muted-foreground">有未保存的改动</span> : null}
      </div>

      {draft && model.status !== null && !model.status.available ? (
        <Notice tone="warning">宿主当前不可用，不能保存「启用」；已有接入仍可关闭后保存撤销。</Notice>
      ) : null}
      {writeBlocked ? (
        <Notice tone="warning">
          第 1 步还没通过，保存已停用。
          {writeBlockedReason === null ? null : ` ${writeBlockedReason}`}
        </Notice>
      ) : null}
      {model.notice === null ? null : (
        <p className="text-sm" role="status" aria-live="polite">
          {model.notice}
        </p>
      )}
      {model.error === null ? null : <Notice tone="error">{model.error}</Notice>}
    </div>
  )
}
