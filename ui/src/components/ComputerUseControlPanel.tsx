import { useEffect, useRef, useState } from 'react'
import { PersonIcon, PowerIcon, Spinner } from '../icons'
import {
  computerUseControlAuditTail,
  computerUseControlPause,
  computerUseControlResume,
  computerUseControlSnapshot,
  computerUseControlStop,
  computerUseControlTakeover,
  type ComputerUseControlActionResponse,
  type ComputerUseControlView,
} from '../lib/computer-use-desktop'
import {
  approvalSummary,
  auditSummary,
  controlFailureReason,
  phaseLabel,
  timestampLabel,
} from '../lib/computer-use-control-view'
import { shellFailure } from '../shell'
import { Button } from './ui/button'
import { PanelGroup } from './mizar/panel'

type ControlAction = 'pause' | 'resume' | 'takeover' | 'stop'

const SNAPSHOT_AUDIT_LIMIT = 20
const VISIBLE_AUDIT_ROWS = 8

function ownerLabel(value: { clientId: string; sessionId: string } | null): string {
  return value === null ? '未记录' : `${value.clientId} / ${value.sessionId}`
}

function KeyValue({ label, value }: { label: string; value: string }) {
  return (
    <>
      <dt className="text-muted-foreground">{label}</dt>
      <dd className="min-w-0 break-all">{value}</dd>
    </>
  )
}

export function ComputerUseControlPanel({
  profile,
  desktopAvailable,
  computerUseEnabled,
}: {
  profile: string
  desktopAvailable: boolean
  computerUseEnabled: boolean
}) {
  const [view, setView] = useState<ComputerUseControlView | null>(null)
  const [loading, setLoading] = useState(false)
  const [action, setAction] = useState<ControlAction | null>(null)
  const [error, setError] = useState<string | null>(null)
  const request = useRef(0)
  const mounted = useRef(true)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
    }
  }, [])

  async function refresh() {
    const selected = profile.trim()
    if (!desktopAvailable || !computerUseEnabled || selected === '') {
      setView(null)
      setError(null)
      setLoading(false)
      return
    }
    const requestId = ++request.current
    setLoading(true)
    setError(null)
    try {
      const next = await computerUseControlSnapshot(selected, SNAPSHOT_AUDIT_LIMIT)
      if (requestId !== request.current) return
      if (!next.status.running) {
        setView(next)
        return
      }
      try {
        const auditTail = await computerUseControlAuditTail(selected, SNAPSHOT_AUDIT_LIMIT)
        if (requestId === request.current) {
          setView({ ...next, auditTail, auditError: null })
        }
      } catch (failure) {
        if (requestId === request.current) {
          setView({ ...next, auditTail: null, auditError: shellFailure(failure) })
        }
      }
    } catch (failure) {
      if (requestId === request.current) setError(shellFailure(failure))
    } finally {
      if (requestId === request.current) setLoading(false)
    }
  }

  useEffect(() => {
    setView(null)
    setError(null)
    void refresh()
    return () => {
      request.current += 1
    }
    // `refresh` intentionally reads the latest profile and enabled state here.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [profile, desktopAvailable, computerUseEnabled])

  async function run(nextAction: ControlAction) {
    const selected = profile.trim()
    const reason = controlFailureReason(view, selected)
    if (action !== null || reason !== null || selected === '') return
    const requestId = ++request.current
    setAction(nextAction)
    setError(null)
    try {
      let response: ComputerUseControlActionResponse
      switch (nextAction) {
        case 'pause':
          response = await computerUseControlPause(selected, '用户从 AGI Mizar 控制面暂停')
          break
        case 'resume':
          response = await computerUseControlResume(selected, '用户从 AGI Mizar 控制面继续')
          break
        case 'takeover':
          response = await computerUseControlTakeover(selected, '用户从 AGI Mizar 控制面接管')
          break
        case 'stop':
          response = await computerUseControlStop(selected, '用户从 AGI Mizar 控制面停止')
          break
      }
      if (mounted.current && requestId === request.current) setView(response.view)
    } catch (failure) {
      if (mounted.current && requestId === request.current) {
        setError(shellFailure(failure))
        await refresh()
      }
    } finally {
      if (mounted.current) setAction(null)
    }
  }

  const selected = profile.trim()
  const failure = controlFailureReason(view, selected)
  const busy = loading || action !== null
  const unavailable =
    view !== null && !view.status.executionAvailable
      ? view.status.unavailableReason ?? 'Computer Use 执行当前不可用'
      : null
  const pending = view?.pendingApprovals ?? []
  const sessions = view?.sessions ?? []
  const audit = view?.auditTail?.records ?? []

  return (
    <PanelGroup title="运行控制">
      <div className="flex flex-col gap-3" aria-busy={busy}>
        <div className="flex flex-wrap items-start justify-between gap-3">
          <div className="min-w-0">
            <p className="text-[12px]">
              {view === null
                ? selected === ''
                  ? '未选择 profile'
                  : '尚未读取控制状态'
                : view.status.running
                  ? `Broker ${phaseLabel(view.phase)}`
                  : 'Broker 未运行'}
            </p>
            <p className="mt-1 break-words text-[11px] leading-5 text-muted-foreground">
              {failure ?? view?.status.detail ?? '选择并读取 DSH profile 后显示控制状态。'}
            </p>
          </div>
          <Button
            size="sm"
            variant="outline"
            disabled={busy || !desktopAvailable || !computerUseEnabled || selected === ''}
            onClick={() => void refresh()}
          >
            {loading ? <Spinner /> : null}
            {loading ? '正在读取…' : '刷新状态'}
          </Button>
        </div>

        {unavailable === null ? null : (
          <p className="border border-border px-2.5 py-1.5 text-[11px] leading-5 text-foreground">
            {unavailable}
          </p>
        )}

        <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1.5 text-[11px] leading-5">
          <KeyValue label="Profile" value={view?.profile ?? (selected || '未选择')} />
          <KeyValue
            label="执行"
            value={
              view === null
                ? '未读取'
                : view.status.executionAvailable
                  ? '可用'
                  : '不可用'
            }
          />
          <KeyValue label="阶段" value={phaseLabel(view?.phase ?? null)} />
          <KeyValue label="控制所有权" value={ownerLabel(view?.snapshot?.controlOwner ?? null)} />
          <KeyValue label="输入租约" value={ownerLabel(view?.snapshot?.inputLease ?? null)} />
        </dl>

        <div className="flex flex-wrap gap-2">
          <Button
            size="sm"
            variant="outline"
            disabled={failure !== null || busy}
            onClick={() => void run('pause')}
          >
            {action === 'pause' ? <Spinner /> : null}
            暂停
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={failure !== null || busy}
            onClick={() => void run('resume')}
          >
            {action === 'resume' ? <Spinner /> : null}
            继续
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={failure !== null || busy}
            onClick={() => void run('takeover')}
          >
            {action === 'takeover' ? <Spinner /> : <PersonIcon size={14} />}
            用户接管
          </Button>
          <Button
            size="sm"
            variant="outline"
            disabled={failure !== null || busy}
            onClick={() => void run('stop')}
          >
            {action === 'stop' ? <Spinner /> : <PowerIcon size={13} />}
            停止
          </Button>
        </div>

        <section className="mz-divide-t pt-3">
          <h3 className="text-[11px] text-muted-foreground">Client / Session</h3>
          {sessions.length === 0 ? (
            <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
              {view === null ? '尚未读取' : 'broker 当前没有已注册会话'}
            </p>
          ) : (
            <ul className="mt-1 flex flex-col">
              {sessions.map((session) => (
                <li
                  key={`${session.key.clientId}:${session.key.sessionId}`}
                  className="mz-divide-t flex flex-wrap justify-between gap-x-3 gap-y-0.5 py-1.5 font-mono text-[11px]"
                >
                  <span className="min-w-0 break-all">{session.key.clientId}</span>
                  <span className="min-w-0 break-all text-muted-foreground">{session.key.sessionId}</span>
                </li>
              ))}
            </ul>
          )}
        </section>

        <section className="mz-divide-t pt-3">
          <div className="flex items-center justify-between gap-3">
            <h3 className="text-[11px] text-muted-foreground">待审批摘要</h3>
            <span className="text-[11px] text-muted-foreground">
              {view?.snapshot?.approvalCount ?? 0} 项
            </span>
          </div>
          {pending.length === 0 ? (
            <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
              {view === null ? '尚未读取' : 'broker 当前没有待审批请求'}
            </p>
          ) : (
            <ul className="mt-1 flex flex-col">
              {pending.map((approval) => (
                <li
                  key={approval.approvalId}
                  className="mz-divide-t break-words py-1.5 text-[11px] leading-5"
                >
                  {approvalSummary(approval)}
                </li>
              ))}
            </ul>
          )}
        </section>

        <section className="mz-divide-t pt-3">
          <div className="flex items-center justify-between gap-3">
            <h3 className="text-[11px] text-muted-foreground">审计尾部</h3>
            <span className="text-[11px] text-muted-foreground">
              {view?.auditTail?.persistent ? '持久化' : '未启用'}
            </span>
          </div>
          {view?.auditError === null || view?.auditError === undefined ? null : (
            <p className="mt-1 border border-border px-2 py-1 text-[11px] leading-5">
              {view.auditError}
            </p>
          )}
          {audit.length === 0 ? (
            <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
              {view === null ? '尚未读取' : '没有可显示的审计记录'}
            </p>
          ) : (
            <ol className="mt-1 flex flex-col">
              {audit.slice(0, VISIBLE_AUDIT_ROWS).map((record, index) => (
                <li
                  key={`${record.timestampUnixMs}:${index}`}
                  className="mz-divide-t flex flex-wrap justify-between gap-x-3 gap-y-0.5 py-1.5 text-[11px] leading-5"
                >
                  <span className="min-w-0 break-words">{auditSummary(record)}</span>
                  <span className="shrink-0 font-mono text-muted-foreground">
                    {timestampLabel(record.timestampUnixMs)}
                  </span>
                </li>
              ))}
            </ol>
          )}
          {audit.length > VISIBLE_AUDIT_ROWS ? (
            <p className="mt-1 text-[11px] text-muted-foreground">
              另有 {audit.length - VISIBLE_AUDIT_ROWS} 条返回但未展开
            </p>
          ) : null}
        </section>

        {error === null ? null : (
          <p className="bg-primary px-3 py-1.5 text-[12px] leading-5 text-primary-foreground" role="alert">
            {error}
          </p>
        )}
      </div>
    </PanelGroup>
  )
}
