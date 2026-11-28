/**
 * The Computer Use floating indicator.
 *
 * A separate, borderless window (`?hud=1`) that sits above everything else and
 * answers one question: which windows is the agent looking at right now. It is
 * a second view of the same page bundle, not a second source of truth — every
 * card here is the broker's own snapshot, read through the shell every 1.5
 * seconds, and a read that fails is printed as the failure it is.
 *
 * ### What it is not allowed to do
 *
 * - Take focus. The window itself is built unfocusable by the Rust side; in
 *   here that means nothing steals focus back: the close button is not a tab
 *   stop, and pressing it does not focus anything else.
 * - Invent a picture. A card draws a frame only when the broker returned one
 *   for that exact client, session and window; every other card keeps the drawn
 *   placeholder. See `hudCardThumbnail` in `lib/computer-use-hud.ts`.
 * - Look busy when it is broken. No profile means "未连接"; a failed command
 *   shows the host's own sentence, and the stack stays empty.
 */
import { useCallback, useEffect, useMemo, useState } from 'react'
import type { MouseEvent } from 'react'
import type { HudSnapshot } from '../../lib/computer-use-hud'
import {
  HUD_POLL_MS,
  HUD_PROFILE_STORAGE_KEY,
  foldHudCards,
  hudCards,
  hudErrorLine,
  hudHide,
  hudNotice,
  hudPhaseLabel,
  hudProfile,
  hudRelativeTime,
  hudSnapshot,
} from '../../lib/computer-use-hud'
import { cn } from '../../lib/utils'
import { applyTheme, storedTheme } from '../../theme'

function readStoredProfile(): string | null {
  try {
    return localStorage.getItem(HUD_PROFILE_STORAGE_KEY)
  } catch {
    // A webview whose storage is unavailable is not a reason to fail the HUD;
    // it only means the profile has to come from the URL.
    return null
  }
}

/** The drawn stand-in for a snapshot that has no image. */
function ThumbnailPlaceholder() {
  return (
    <div
      aria-hidden="true"
      className="flex size-12 shrink-0 items-center justify-center rounded-md border border-dashed border-border bg-muted text-muted-foreground"
    >
      <svg width="18" height="18" viewBox="0 0 18 18" fill="none" stroke="currentColor" strokeWidth="1.4">
        <rect x="2.5" y="3.5" width="13" height="11" rx="1" />
        <path d="M2.5 7h13" />
      </svg>
    </div>
  )
}

function CloseIcon() {
  return (
    <svg width="12" height="12" viewBox="0 0 12 12" fill="none" stroke="currentColor" strokeWidth="1.6">
      <path d="M3 3l6 6M9 3l-6 6" strokeLinecap="round" />
    </svg>
  )
}

export function ComputerUseHud() {
  const [profile] = useState<string | null>(() =>
    hudProfile(window.location.search, readStoredProfile()),
  )
  const [view, setView] = useState<HudSnapshot | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [now, setNow] = useState<number>(() => Date.now())

  // The window is transparent, so the page must be too: an opaque body would
  // paint a rectangle around the cards. The theme is the one the main window is
  // using — same origin, same storage — so the HUD does not flash white next to
  // a dark window.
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

  // Remember the profile the shell sent, so a HUD opened again without the
  // parameter still knows what to poll.
  useEffect(() => {
    if (profile === null) return
    try {
      localStorage.setItem(HUD_PROFILE_STORAGE_KEY, profile)
    } catch {
      // See readStoredProfile.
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
          setNow(Date.now())
        })
        .catch((failure: unknown) => {
          if (cancelled) return
          // Fail closed: the failure replaces the stack rather than sitting
          // beside a stale one that still looks live.
          setView(null)
          setError(hudErrorLine(failure))
          setNow(Date.now())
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
  const folded = useMemo(() => foldHudCards(cards), [cards])
  const notice = useMemo(() => hudNotice(view), [view])
  const phase = view === null ? null : view.phase

  const hide = useCallback((event: MouseEvent<HTMLButtonElement>) => {
    // Hiding is not quitting: the window stays alive so showing it again is
    // instant, and nothing here is allowed to activate the application.
    event.preventDefault()
    event.currentTarget.blur()
    void hudHide().catch(() => {})
  }, [])

  const statusLine =
    profile === null
      ? '未连接'
      : error !== null
        ? '读取失败'
        : notice !== null
          ? notice.title
          : `${hudPhaseLabel(phase)} · ${cards.length} 个窗口`

  return (
    <div
      className="flex h-full w-full flex-col gap-1.5 p-2 text-foreground"
      data-tauri-drag-region="deep"
    >
      <header
        className="flex shrink-0 items-center justify-between gap-2 rounded-lg border border-border bg-card px-2.5 py-1.5"
        data-tauri-drag-region="deep"
      >
        <div className="flex min-w-0 flex-col">
          <span className="truncate text-[11px] font-semibold leading-4">Computer Use</span>
          <span className="truncate text-[10px] leading-3 text-muted-foreground" title={error ?? undefined}>
            {statusLine}
          </span>
        </div>
        <button
          type="button"
          aria-label="隐藏悬浮指示器"
          tabIndex={-1}
          data-tauri-drag-region="false"
          onMouseDown={(event) => event.preventDefault()}
          onClick={hide}
          className="flex size-5 shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-muted hover:text-foreground"
        >
          <CloseIcon />
        </button>
      </header>

      {profile === null ? (
        <Notice
          title="未连接"
          detail="这台机器上没有可用的 DSH profile，悬浮指示器无从读取；先在设置中连接 Computer Use。"
        />
      ) : error !== null ? (
        <Notice title="读取失败" detail={error} tone="failure" />
      ) : cards.length === 0 && notice !== null ? (
        <Notice title={notice.title} detail={notice.detail} tone="failure" />
      ) : cards.length === 0 ? (
        <Notice title="暂无窗口" detail="broker 正在运行，但当前没有正在查看或等待审批的窗口。" />
      ) : (
        <div className="flex min-h-0 flex-col gap-1.5 overflow-hidden">
          {folded.visible.map((card) => (
            <article
              key={card.id}
              data-tauri-drag-region="deep"
              className="flex items-start gap-2 rounded-lg border border-border bg-card p-1.5"
            >
              {card.thumbnail === null ? (
                <ThumbnailPlaceholder />
              ) : (
                // The only picture this window draws is the broker's own frame.
                // It stays inside the card: fixed size, clipped, never a drag
                // source, so a screenshot cannot be dragged out of the HUD.
                <img
                  src={card.thumbnail}
                  alt=""
                  draggable={false}
                  decoding="async"
                  className="size-12 max-w-full shrink-0 rounded-md border border-border object-cover"
                />
              )}
              <div className="flex min-w-0 flex-1 flex-col gap-0.5">
                <span className="truncate text-[11px] font-medium leading-4">{card.appName}</span>
                <span className="truncate text-[10px] leading-3 text-muted-foreground" title={card.windowTitle}>
                  {card.windowTitle}
                </span>
                <div className="mt-0.5 flex items-center justify-between gap-2">
                  <span
                    className={cn(
                      'shrink-0 rounded px-1 py-0.5 text-[9px] leading-3',
                      card.phase === '等待审批'
                        ? 'bg-primary text-primary-foreground'
                        : 'bg-muted text-muted-foreground',
                    )}
                  >
                    {card.phase}
                  </span>
                  <span className="shrink-0 text-[9px] leading-3 text-muted-foreground tabular">
                    {hudRelativeTime(now, card.updatedAtMs)}
                  </span>
                </div>
              </div>
            </article>
          ))}
          {folded.overflow > 0 ? (
            <div
              className="rounded-lg border border-dashed border-border bg-card px-2 py-1 text-center text-[10px] leading-3 text-muted-foreground"
              data-tauri-drag-region="deep"
            >
              +{folded.overflow}
            </div>
          ) : null}
        </div>
      )}
      {cards.length > 0 && notice !== null ? (
        <p className="px-1 pt-1 text-[10px] leading-3 text-muted-foreground">{notice.title}</p>
      ) : null}
    </div>
  )
}

function Notice({
  title,
  detail,
  tone = 'quiet',
}: {
  title: string
  detail: string
  tone?: 'quiet' | 'failure'
}) {
  return (
    <div
      className={cn(
        'flex flex-col gap-1 rounded-lg border bg-card p-2',
        tone === 'failure' ? 'border-primary' : 'border-border',
      )}
      data-tauri-drag-region="deep"
    >
      <span className="text-[11px] font-medium leading-4 text-foreground">{title}</span>
      <span className="selectable text-[10px] leading-4 text-muted-foreground">{detail}</span>
    </div>
  )
}
