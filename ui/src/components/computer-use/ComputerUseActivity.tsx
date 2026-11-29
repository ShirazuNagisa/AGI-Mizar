import { useEffect, useRef, useState } from 'react'
import { ChevronIcon, PersonIcon, Spinner } from '../../icons'
import {
  computerUseActivityTakeover,
  computerUseDshDesktopAvailable,
  type ComputerUseActivityIdentity,
  type ComputerUseActivityPhase,
  type ComputerUseActivityView,
  type ComputerUseControlActionResponse,
} from '../../lib/computer-use-desktop'
import {
  HUD_POLL_MS,
  hudActivityForSession,
  hudActivityImageKey,
  hudActivityReadApplies,
  hudActivityThumbnail,
  hudErrorLine,
  hudSnapshot,
  type HudSnapshot,
} from '../../lib/computer-use-hud'
import { Button } from '../ui/button'

const TAKEOVER_REASON = '用户从 AGI Mizar 的 DSH 会话活动卡接管 Computer Use'

interface ActivityActionError {
  identity: ComputerUseActivityIdentity
  message: string
}

export interface ComputerUseActivityController {
  view: HudSnapshot | null
  action: 'takeover' | null
  actionError: ActivityActionError | null
  takeOver: (activity: ComputerUseActivityView) => Promise<void>
}

function activityPhaseLabel(phase: ComputerUseActivityPhase): string {
  switch (phase) {
    case 'awaiting_approval':
      return '等待审批'
    case 'running':
      return '正在操作'
    case 'completed':
      return '已完成'
    case 'failed':
      return '失败'
    case 'takeover':
      return '用户接管'
    case 'paused':
      return '已暂停'
  }
}

function progressPercent(value: number | null | undefined): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value)) return null
  return Math.min(100, Math.max(0, value))
}

function canTakeOver(phase: ComputerUseActivityPhase): boolean {
  return phase === 'awaiting_approval' || phase === 'running'
}

function sameIdentity(
  left: ComputerUseActivityIdentity,
  right: ComputerUseActivityIdentity,
): boolean {
  return (
    left.sessionId === right.sessionId &&
    left.turn === right.turn &&
    left.callId === right.callId &&
    left.rootCallId === right.rootCallId
  )
}

/**
 * One polling loop for the whole RecentSessions section.
 *
 * The DTO carries at most one current invocation. Every row reads that same
 * answer and renders only when its key matches, so opening two sessions or
 * observing two turns never starts a second IPC poll.
 */
export function useComputerUseActivity(enabled: boolean): ComputerUseActivityController {
  const supported = computerUseDshDesktopAvailable()
  const [view, setView] = useState<HudSnapshot | null>(null)
  const [action, setAction] = useState<'takeover' | null>(null)
  const [actionError, setActionError] = useState<ActivityActionError | null>(null)

  const mounted = useRef(true)
  const visible = useRef(document.visibilityState !== 'hidden')
  const actionPending = useRef(false)
  const schedulePoll = useRef<(() => void) | null>(null)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      actionPending.current = false
      schedulePoll.current = null
    }
  }, [])

  useEffect(() => {
    setView(null)
    setActionError(null)
    if (!enabled || !supported) {
      schedulePoll.current = null
      return
    }

    let disposed = false
    let currentRead = 0
    let timer: number | undefined
    let reading = false
    let freshAfterSettle = false

    const clearTimer = () => {
      if (timer === undefined) return
      window.clearTimeout(timer)
      timer = undefined
    }

    const mayRun = () =>
      !disposed && visible.current && document.visibilityState !== 'hidden'

    const invalidate = () => {
      currentRead += 1
      clearTimer()
    }

    const applies = (readId: number) =>
      hudActivityReadApplies({
        visible: visible.current,
        disposed,
        readId,
        currentReadId: currentRead,
        actionPending: actionPending.current,
      })

    const schedule = () => {
      clearTimer()
      if (!mayRun()) return
      if (reading) {
        freshAfterSettle = true
        return
      }
      timer = window.setTimeout(() => {
        timer = undefined
        void read()
      }, HUD_POLL_MS)
    }

    const read = async () => {
      if (!mayRun()) return
      if (reading) {
        freshAfterSettle = true
        return
      }
      freshAfterSettle = false
      reading = true
      const readId = ++currentRead
      try {
        const next = await hudSnapshot({ auditLimit: 0 })
        if (!applies(readId)) return
        setView(next)
      } catch {
        if (!applies(readId)) return
        setView(null)
      } finally {
        reading = false
        if (freshAfterSettle && mayRun() && !actionPending.current) {
          freshAfterSettle = false
          void read()
        } else if (applies(readId)) {
          schedule()
        }
      }
    }

    const stop = () => {
      visible.current = false
      freshAfterSettle = false
      invalidate()
      setView(null)
    }

    const resume = () => {
      if (disposed || document.visibilityState === 'hidden') return
      visible.current = true
      void read()
    }

    const onVisibility = () => {
      if (document.visibilityState === 'hidden') stop()
      else resume()
    }

    schedulePoll.current = schedule
    document.addEventListener('visibilitychange', onVisibility)
    window.addEventListener('pagehide', stop)
    window.addEventListener('pageshow', resume)
    void read()

    return () => {
      disposed = true
      invalidate()
      schedulePoll.current = null
      document.removeEventListener('visibilitychange', onVisibility)
      window.removeEventListener('pagehide', stop)
      window.removeEventListener('pageshow', resume)
    }
  }, [enabled, supported])

  async function takeOver(activity: ComputerUseActivityView): Promise<void> {
    if (actionPending.current || view === null) return
    const displayed = hudActivityForSession(
      view,
      `dsh:${activity.identity.sessionId}`,
    )
    if (
      displayed === null ||
      !sameIdentity(displayed.identity, activity.identity) ||
      !canTakeOver(displayed.phase)
    ) {
      return
    }

    actionPending.current = true
    setAction('takeover')
    setActionError(null)
    try {
      const response: ComputerUseControlActionResponse =
        await computerUseActivityTakeover(
          {
            sessionId: displayed.identity.sessionId,
            turn: displayed.identity.turn,
            callId: displayed.identity.callId,
            rootCallId: displayed.identity.rootCallId,
          },
          TAKEOVER_REASON,
        )
      if (mounted.current && visible.current) setView(response.view)
    } catch (failure) {
      if (mounted.current && visible.current) {
        setView(null)
        setActionError({
          identity: { ...activity.identity },
          message: hudErrorLine(failure),
        })
      }
    } finally {
      actionPending.current = false
      if (mounted.current) {
        setAction(null)
        schedulePoll.current?.()
      }
    }
  }

  return {
    view,
    action,
    actionError,
    takeOver,
  }
}

/**
 * One DSH activity card, shown only inside the exact session row it names.
 */
export function ComputerUseActivity({
  controller,
  sessionKey,
}: {
  controller: ComputerUseActivityController
  sessionKey: string
}) {
  const activity = hudActivityForSession(controller.view, sessionKey)
  const frame = activity === null ? null : hudActivityThumbnail(controller.view, activity)
  const targetKey = hudActivityImageKey(activity)
  const [imageExpanded, setImageExpanded] = useState(false)

  useEffect(() => {
    setImageExpanded(false)
  }, [targetKey])

  const actionError =
    controller.actionError !== null &&
    sessionKey === `dsh:${controller.actionError.identity.sessionId}` &&
    (activity === null ||
      sameIdentity(activity.identity, controller.actionError.identity))
      ? controller.actionError.message
      : null

  if (activity === null) {
    if (actionError === null) return null
    return (
      <p role="status" className="mt-2 break-words text-[10px] leading-5 text-fg">
        {actionError}
      </p>
    )
  }

  const percent = progressPercent(activity.percent)
  const message =
    typeof activity.message === 'string' && activity.message.trim() !== ''
      ? activity.message.trim()
      : activityPhaseLabel(activity.phase)
  const appLabel =
    frame === null
      ? '当前画面'
      : `${frame.appName ?? '未知应用'} / ${frame.windowTitle ?? '未知窗口'}`
  const busy = controller.action !== null

  return (
    <div
      className="mt-2 border-l-2 border-fg/30 pl-3 text-[11px] leading-5"
      aria-label={`Computer Use 第 ${activity.identity.turn} 轮`}
    >
      <div className="flex flex-wrap items-center gap-x-2 gap-y-1">
        <span className="font-medium text-fg">
          Computer Use · 第 {activity.identity.turn} 轮
        </span>
        <span className="border border-fg/30 px-1.5 py-0.5 text-[9px] leading-none text-muted">
          {activityPhaseLabel(activity.phase)}
        </span>
        <span className="min-w-0 truncate text-muted">{activity.tool}</span>
      </div>

      <div className="mt-1 flex items-start gap-3">
        <div className="min-w-0 flex-1">
          <div className="flex items-baseline gap-2 text-[10px] text-muted">
            <span className="min-w-0 break-words">{message}</span>
            {percent === null ? null : (
              <span className="ml-auto shrink-0 tabular">{Math.round(percent)}%</span>
            )}
          </div>
          {percent === null ? null : (
            <div
              role="progressbar"
              aria-label={`第 ${activity.identity.turn} 轮进度`}
              aria-valuemin={0}
              aria-valuemax={100}
              aria-valuenow={Math.round(percent)}
              className="mt-1 h-1 overflow-hidden bg-fg/10"
            >
              <span
                className="block h-full bg-fg"
                style={{ width: `${percent}%` }}
              />
            </div>
          )}
          {frame === null ? (
            <p className="mt-1 text-[10px] text-muted">画面尚未就绪</p>
          ) : (
            <p className="mt-1 break-words text-[10px] text-muted">
              当前画面 · {appLabel}
            </p>
          )}
          {actionError === null ? null : (
            <p className="mt-1 break-words text-[10px] text-fg" role="status">
              {actionError}
            </p>
          )}
        </div>

        {frame === null || imageExpanded ? null : (
          <button
            type="button"
            className="shrink-0 overflow-hidden rounded-md border border-border bg-surface-2 outline-none focus-visible:ring-2 focus-visible:ring-accent/60"
            aria-label={`展开当前画面：${appLabel}`}
            title="当前画面"
            onClick={() => setImageExpanded(true)}
          >
            <img
              src={frame.src}
              width={frame.width}
              height={frame.height}
              alt={`当前画面：${appLabel}`}
              draggable={false}
              decoding="async"
              className="h-16 w-28 object-contain"
            />
          </button>
        )}
      </div>

      {frame === null || !imageExpanded ? null : (
        <div className="mt-2 border border-fg/10 bg-surface-2/40 p-2.5">
          <img
            src={frame.src}
            width={frame.width}
            height={frame.height}
            alt={`当前画面：${appLabel}`}
            draggable={false}
            decoding="async"
            className="mx-auto max-h-[360px] w-full object-contain"
          />
        </div>
      )}

      {canTakeOver(activity.phase) || frame !== null ? (
        <div className="mt-2 flex flex-wrap items-center gap-2">
          {canTakeOver(activity.phase) ? (
            <Button
              size="sm"
              disabled={busy}
              onClick={() => void controller.takeOver(activity)}
            >
              {controller.action === 'takeover' ? (
                <Spinner />
              ) : (
                <PersonIcon size={13} />
              )}
              接管
            </Button>
          ) : null}
          {frame === null ? null : (
            <Button
              size="sm"
              variant="ghost"
              className="ml-auto"
              onClick={() => setImageExpanded((current) => !current)}
            >
              <ChevronIcon size={13} className={imageExpanded ? '' : 'rotate-180'} />
              {imageExpanded ? '收起画面' : '展开画面'}
            </Button>
          )}
        </div>
      ) : null}
    </div>
  )
}
