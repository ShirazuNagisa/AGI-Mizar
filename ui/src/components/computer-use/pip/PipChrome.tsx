import type { ReactNode } from 'react'
import { PIP_CHROME_BTN, PIP_CHROME_ICON, PIP_CHROME_INSET } from '../../../lib/computer-use-pip'

/**
 * The two controls that appear on hover: dismiss this call, or open the
 * running-control panel. They do not start a drag and they do not take focus.
 */
export function PipChrome({
  visible,
  onDismiss,
  onOpen,
  controlAvailable,
}: {
  visible: boolean
  onDismiss: () => void
  onOpen: () => void
  controlAvailable: boolean
}) {
  return (
    <div
      data-drag="off"
      className="absolute z-[3] flex gap-1"
      style={{
        top: PIP_CHROME_INSET,
        left: PIP_CHROME_INSET,
        opacity: visible ? 1 : 0,
        transition: 'opacity 200ms ease-out',
        pointerEvents: visible ? 'auto' : 'none',
      }}
    >
      <ChromeButton label="隐藏" onClick={onDismiss}>
        <path d="M3 3 9 9 M9 3 3 9" stroke="currentColor" strokeWidth="1.4" strokeLinecap="round" />
      </ChromeButton>
      <ChromeButton
        label="运行控制"
        disabled={!controlAvailable}
        title={controlAvailable ? '运行控制' : '运行控制不可用'}
        onClick={onOpen}
      >
        <circle cx="2.2" cy="6" r="0.9" fill="currentColor" />
        <circle cx="6" cy="6" r="0.9" fill="currentColor" />
        <circle cx="9.8" cy="6" r="0.9" fill="currentColor" />
      </ChromeButton>
    </div>
  )
}

function ChromeButton({
  label,
  title,
  disabled = false,
  onClick,
  children,
}: {
  label: string
  title?: string
  disabled?: boolean
  onClick: () => void
  children: ReactNode
}) {
  return (
    <button
      type="button"
      tabIndex={-1}
      aria-label={label}
      title={title ?? label}
      disabled={disabled}
      className="grid place-items-center rounded-md bg-muted/70 text-muted-foreground outline-none hover:text-foreground focus-visible:ring-2 focus-visible:ring-ring disabled:opacity-40"
      style={{ width: PIP_CHROME_BTN, height: PIP_CHROME_BTN }}
      onMouseDown={(event) => event.preventDefault()}
      onPointerDown={(event) => event.stopPropagation()}
      onClick={(event) => {
        event.stopPropagation()
        event.preventDefault()
        if (!disabled) onClick()
      }}
    >
      <svg width={PIP_CHROME_ICON} height={PIP_CHROME_ICON} viewBox="0 0 12 12" aria-hidden>
        {children}
      </svg>
    </button>
  )
}
