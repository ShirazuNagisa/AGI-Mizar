/**
 * The global Computer Use indicator (`?hud=1`).
 *
 * It answers three questions at a glance while any agent drives this Mac: that
 * control is happening, which app is in front of it, and how to stop it. The
 * window is unfocusable and never activates the app; Escape is handled by the
 * Rust side with a global monitor, so it works from any application.
 *
 * All copy is ours. No OpenAI wording, icon, or layout is reused.
 */
import { useCallback, useEffect, useMemo, useState } from 'react'
import type { HudSnapshot } from '../../lib/computer-use-hud'
import {
  HUD_POLL_MS,
  HUD_PROFILE_STORAGE_KEY,
  hudCards,
  hudErrorLine,
  hudNotice,
  hudPhaseLabel,
  hudProfile,
  hudSnapshot,
  hudStop,
  hudTakeover,
} from '../../lib/computer-use-hud'
import { applyTheme, storedTheme } from '../../theme'

function readStoredProfile(): string | null {
  try {
    return localStorage.getItem(HUD_PROFILE_STORAGE_KEY)
  } catch {
    return null
  }
}

export function ComputerUseHud() {
  const [profile] = useState<string | null>(() =>
    hudProfile(window.location.search, readStoredProfile()),
  )
  const [view, setView] = useState<HudSnapshot | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [pending, setPending] = useState<'stop' | 'takeover' | null>(null)

  useEffect(() => {
    applyTheme(storedTheme())
    const html = document.documentElement
    const body = document.body
    const previous = { html: html.style.backgroundColor, body: body.style.backgroundColor }
    html.style.backgroundColor = 'transparent'
    body.style.backgroundColor = 'transparent'
    return () => {
      html.style.backgroundColor = previous.html
      body.style.backgroundColor = previous.body
    }
  }, [])

  useEffect(() => {
    if (profile === null) return
    try {
      localStorage.setItem(HUD_PROFILE_STORAGE_KEY, profile)
    } catch {
      // Storage being unavailable only means the URL must keep the profile.
    }
  }, [profile])

  useEffect(() => {
    if (profile === null) {
      setView(null)
      setError(null)
      return
    }
    let cancelled = false
    const read = () => {
      void hudSnapshot(profile)
        .then((next) => {
          if (cancelled) return
          setView(next)
          setError(null)
        })
        .catch((failure: unknown) => {
          if (cancelled) return
          // Fail closed: a stale card next to a failure reads as live.
          setView(null)
          setError(hudErrorLine(failure))
        })
    }
    read()
    const timer = window.setInterval(read, HUD_POLL_MS)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [profile])

  const cards = useMemo(() => hudCards(view), [view])
  const notice = useMemo(() => hudNotice(view), [view])
  const phase = view === null ? null : view.phase
  const appNames = useMemo(() => {
    const names = cards
      .map((card) => card.appName)
      .filter((name, index, all) => name.length > 0 && all.indexOf(name) === index)
    return names.slice(0, 2)
  }, [cards])

  const run = useCallback(
    (kind: 'stop' | 'takeover') => {
      if (profile === null || pending !== null) return
      setPending(kind)
      const command = kind === 'stop' ? hudStop : hudTakeover
      void command(profile, 'Computer Use indicator').finally(() => setPending(null))
    },
    [pending, profile],
  )

  const statusLine =
    profile === null
      ? '未连接 DSH'
      : error !== null
        ? '状态读取失败'
        : notice !== null
          ? notice.title
          : `${hudPhaseLabel(phase)}${appNames.length > 0 ? ` · ${appNames.join('、')}` : ''}`

  return (
    <div
      className="flex h-full w-full flex-col justify-between rounded-xl border border-border bg-card p-3 text-foreground shadow-lg"
      data-tauri-drag-region="deep"
    >
      <div className="flex min-w-0 flex-col gap-0.5" data-tauri-drag-region="deep">
        <span className="truncate text-[12px] font-semibold leading-4">
          AGI Mizar 正在操作这台 Mac
        </span>
        <span className="truncate text-[10px] leading-3 text-muted-foreground" title={error ?? undefined}>
          {statusLine}
        </span>
      </div>

      <div className="flex items-center gap-1.5" data-tauri-drag-region="false">
        <button
          type="button"
          tabIndex={-1}
          disabled={profile === null || pending !== null}
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => run('stop')}
          className="flex-1 rounded-md bg-primary px-2 py-1.5 text-[11px] font-medium leading-4 text-primary-foreground disabled:opacity-50"
        >
          {pending === 'stop' ? '正在停止…' : '停止'}
        </button>
        <button
          type="button"
          tabIndex={-1}
          disabled={profile === null || pending !== null}
          onMouseDown={(event) => event.preventDefault()}
          onClick={() => run('takeover')}
          className="flex-1 rounded-md border border-border bg-background px-2 py-1.5 text-[11px] font-medium leading-4 text-foreground disabled:opacity-50"
        >
          {pending === 'takeover' ? '正在接管…' : '我来接管'}
        </button>
        <span className="shrink-0 rounded border border-border px-1.5 py-1 text-[9px] leading-3 text-muted-foreground">
          Esc 停止
        </span>
      </div>
    </div>
  )
}
