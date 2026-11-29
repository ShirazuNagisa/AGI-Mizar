import { useEffect, useState } from 'react'
import type { PipAction } from '../../../lib/computer-use-pip'
import { PIP_BADGE, PIP_POINTER_H } from '../../../lib/computer-use-pip'

/**
 * The agent pointer and the success or failure mark.
 *
 * Both are absent unless the activity carried the data. A missing pointer is
 * not guessed from the element that was clicked.
 */
export function PipPointer({
  pointer,
  action,
  shown,
  size,
}: {
  pointer: { x: number; y: number } | null
  action: PipAction
  shown: boolean
  size: { w: number; h: number }
}) {
  const [pointerOn, setPointerOn] = useState(pointer !== null)
  useEffect(() => {
    if (pointer === null) {
      setPointerOn(false)
      return
    }
    setPointerOn(true)
    const timer = window.setTimeout(() => setPointerOn(false), 600)
    return () => window.clearTimeout(timer)
  }, [pointer?.x, pointer?.y])
  const badge = shown && (action === 'ok' || action === 'failed')
  return (
    <>
      {pointer === null ? null : (
        <svg
          width={PIP_POINTER_H}
          height={PIP_POINTER_H}
          viewBox="0 0 18 18"
          className="pointer-events-none absolute z-[2]"
          style={{
            left: pointer.x * size.w - 2,
            top: pointer.y * size.h - 2,
            opacity: pointerOn ? 1 : 0,
            transition: 'opacity 300ms ease-out',
          }}
          aria-hidden
        >
          <path
            d="M3 2.2 14.2 9.1 8.6 10.2 6.4 15.6Z"
            fill="#fff"
            stroke="rgb(0 0 0 / .55)"
            strokeWidth="1.5"
            strokeLinejoin="round"
          />
        </svg>
      )}
      {badge ? (
        <span
          className={
            action === 'ok'
              ? 'pointer-events-none absolute z-[2] grid place-items-center rounded-full bg-success text-background'
              : 'pointer-events-none absolute z-[2] grid place-items-center rounded-full border border-destructive bg-transparent text-destructive'
          }
          style={{
            width: PIP_BADGE,
            height: PIP_BADGE,
            left: (pointer === null ? size.w - PIP_BADGE - 6 : pointer.x * size.w) + (pointer === null ? 0 : 6),
            top: (pointer === null ? size.h - PIP_BADGE - 6 : pointer.y * size.h) + (pointer === null ? 0 : 6),
          }}
        >
          <span className="text-[10px] leading-none">{action === 'ok' ? '✓' : '×'}</span>
        </span>
      ) : null}
    </>
  )
}
