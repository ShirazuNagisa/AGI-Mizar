import type { CuCard } from '@/lib/computer-use-inline'
import { cn } from '@/lib/utils'

/** Card geometry measured from the Codex reference frames. */
const CARD_W = 177
const CARD_MIN_H = 96
const CARD_MAX_H = 160
const CARD_EMPTY_H = 114
const CARD_RADIUS = 8

const ICON_BLOCK = 60
const ICON_BLOCK_RADIUS = 13
const ICON = 44
const ICON_RADIUS = 10
const BADGE = 24

/**
 * The height of one card: the window's aspect at the fixed width, clamped to
 * the range the transcript leaves room for. A card without a frame falls back
 * to the empty height.
 */
function cardHeight(card: CuCard | null): number {
  if (card === null) return CARD_EMPTY_H
  const { frameWidth, frameHeight } = card
  if (!(frameWidth > 0) || !(frameHeight > 0)) return CARD_EMPTY_H
  const scaled = Math.round((CARD_W * frameHeight) / frameWidth)
  return Math.min(CARD_MAX_H, Math.max(CARD_MIN_H, scaled))
}

/**
 * The inline Computer Use preview in the transcript: one frame, the operated
 * app's icon over it, and the turn's status on that icon. No text, no
 * controls — it is a still, not a player.
 */
export function ComputerUseCard({
  card,
  appIcon,
  className,
}: {
  card: CuCard | null
  appIcon: string | null
  className?: string
}) {
  const hasIcon = appIcon !== null && appIcon !== ''
  return (
    <div
      className={cn(
        'relative shrink-0 overflow-hidden',
        card === null ? 'bg-muted' : 'bg-card',
        className,
      )}
      style={{
        width: CARD_W,
        height: cardHeight(card),
        borderRadius: CARD_RADIUS,
        boxShadow: '0 5px 20px rgba(0,0,0,.14)',
      }}
    >
      {card !== null ? (
        <img
          src={card.src}
          alt=""
          draggable={false}
          decoding="async"
          className="absolute inset-0 h-full w-full object-cover"
        />
      ) : null}
      <div
        className="absolute left-1/2 top-1/2 flex -translate-x-1/2 -translate-y-1/2 items-center justify-center bg-card"
        style={{
          width: ICON_BLOCK,
          height: ICON_BLOCK,
          borderRadius: ICON_BLOCK_RADIUS,
          boxShadow: '0 2px 8px rgba(0,0,0,.18)',
        }}
      >
        {hasIcon ? (
          <img
            src={appIcon}
            alt=""
            draggable={false}
            className="object-cover"
            style={{ width: ICON, height: ICON, borderRadius: ICON_RADIUS }}
          />
        ) : (
          <span className="text-muted-foreground">
            <MonitorIcon />
          </span>
        )}
        {card !== null && card.status !== 'running' ? (
          <StatusBadge status={card.status} />
        ) : null}
      </div>
    </div>
  )
}

const BADGE_COLOR = {
  ok: '#34C759',
  failed: '#FF3B30',
} as const

/** The status dot on the icon block's bottom-right corner. */
function StatusBadge({ status }: { status: 'ok' | 'failed' }) {
  return (
    <span
      aria-hidden
      className="absolute bottom-0 right-0 flex translate-x-1/3 translate-y-1/3 items-center justify-center rounded-full"
      style={{ width: BADGE, height: BADGE, backgroundColor: BADGE_COLOR[status] }}
    >
      {status === 'ok' ? <CheckIcon /> : <CrossIcon />}
    </span>
  )
}

/** A 28px monitor outline for a card whose app has no icon. */
function MonitorIcon() {
  return (
    <svg width="28" height="28" viewBox="0 0 28 28" fill="none" aria-hidden>
      <rect x="3" y="5" width="22" height="15" rx="2.5" stroke="currentColor" strokeWidth="2" />
      <path d="M11 24h6M14 20v4" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
    </svg>
  )
}

function CheckIcon() {
  return (
    <svg width="13" height="13" viewBox="0 0 13 13" fill="none" aria-hidden>
      <path
        d="m2.5 6.8 2.8 2.8 5.2-5.2"
        stroke="#fff"
        strokeWidth="2.5"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
    </svg>
  )
}

function CrossIcon() {
  return (
    <svg width="13" height="13" viewBox="0 0 13 13" fill="none" aria-hidden>
      <path
        d="m3.2 3.2 6.6 6.6M9.8 3.2 3.2 9.8"
        stroke="#fff"
        strokeWidth="2.5"
        strokeLinecap="round"
      />
    </svg>
  )
}
