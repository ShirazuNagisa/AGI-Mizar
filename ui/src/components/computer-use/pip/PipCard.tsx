import { useEffect, useRef, useState } from 'react'
import {
  PIP_BADGE_MS,
  PIP_RADIUS,
  type PipWindow,
} from '../../../lib/computer-use-pip'
import { PipPointer } from './PipPointer'

const warnedFrames = new Set<string>()

/**
 * One controlled window, or the dashed placeholder when that window has no
 * frame of its own. The parent writes the fan transform; this component does
 * not animate its position.
 */
export function PipCard({
  card,
  width,
  height,
  isFront,
  cardRef,
}: {
  card: PipWindow
  width: number
  height: number
  isFront: boolean
  cardRef: (node: HTMLElement | null) => void
}) {
  // `object-contain` letterboxes a card whose aspect was clamped (96..132).
  // The pointer is normalized to the *image*, so map it into the drawn box,
  // not into the card.
  const content = (() => {
    const frame = card.frame
    if (frame === null || !(frame.width > 0) || !(frame.height > 0)) {
      return { x: 0, y: 0, w: width, h: height }
    }
    // 卡片已经是窗口的形状，这里再 contain 一次只是兜底（多窗口共存时形状取最前那张）。
    const scale = Math.min(width / frame.width, height / frame.height)
    const w = frame.width * scale
    const h = frame.height * scale
    return { x: (width - w) / 2, y: (height - h) / 2, w, h }
  })()
  const imgRef = useRef<HTMLImageElement>(null)
  const [broken, setBroken] = useState(false)
  const [badge, setBadge] = useState(false)
  const frame = broken ? null : card.frame
  const label = card.appName ?? '画面尚未就绪'

  useEffect(() => {
    setBroken(false)
  }, [card.frame?.src])

  useEffect(() => {
    const img = imgRef.current
    if (img === null) return
    if (frame === null) {
      img.removeAttribute('src')
      return
    }
    img.src = frame.src
  }, [frame])

  useEffect(() => {
    if (card.action !== 'ok' && card.action !== 'failed') {
      setBadge(false)
      return
    }
    setBadge(true)
    const timer = window.setTimeout(() => setBadge(false), PIP_BADGE_MS)
    return () => window.clearTimeout(timer)
  }, [card.action, card.actionAtMs, card.key])

  return (
    <article
      ref={cardRef}
      data-pip-card={isFront ? 'front' : 'back'}
      aria-label={label}
      className={
        isFront
          ? 'absolute z-[1] overflow-hidden border border-border bg-card'
          : 'absolute z-0 overflow-hidden border border-border/60 bg-card'
      }
      style={{
        width,
        height,
        borderRadius: PIP_RADIUS,
        left: 0,
        top: 0,
        boxShadow: isFront ? undefined : '0 8px 24px rgb(0 0 0 / .28)',
      }}
    >
      {frame === null ? (
        <div className="absolute inset-[10px] grid place-items-center rounded-md border border-dashed border-border text-muted-foreground">
          <MonitorIcon />
        </div>
      ) : (
        <img
          ref={imgRef}
          data-pip-frame={card.key}
          alt={label}
          draggable={false}
          decoding="async"
          className="h-full w-full object-contain"
          style={{ imageRendering: 'auto' }}
          onError={() => {
            if (!warnedFrames.has(card.key)) {
              warnedFrames.add(card.key)
              console.warn('Computer Use PiP 画面无法解码', card.key)
            }
            setBroken(true)
          }}
        />
      )}
      {card.appName === null ? null : (
        <span className="pointer-events-none absolute left-1.5 top-1.5 z-[2] max-w-[calc(100%-12px)] truncate rounded bg-card/85 px-1.5 py-0.5 text-[10px] leading-tight text-muted-foreground">
          {card.appName}
        </span>
      )}
      <PipPointer
        pointer={card.pointer}
        action={card.action}
        shown={badge}
        box={content}
      />
    </article>
  )
}

function MonitorIcon() {
  return (
    <svg width="16" height="16" viewBox="0 0 16 16" fill="none" aria-hidden>
      <rect x="1.5" y="2.5" width="13" height="9" rx="1.5" stroke="currentColor" />
      <path d="M6 13.5h4M8 11.5v2" stroke="currentColor" strokeLinecap="round" />
    </svg>
  )
}
