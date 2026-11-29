import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

interface ListGroupProps {
  title?: string
  description?: ReactNode
  /** A control beside the title, e.g. a refresh button. */
  actions?: ReactNode
  footer?: ReactNode
  className?: string
  children: ReactNode
}

/** An inset group of rows: the settings-window shape, used everywhere a list is. */
export function ListGroup({ title, description, actions, footer, className, children }: ListGroupProps) {
  return (
    <section className={cn('flex flex-col gap-2', className)}>
      {(title || description || actions) && (
        <header className="flex items-end gap-3 px-1">
          <div className="min-w-0 flex-1">
            {title && <h3 className="text-footnote font-medium text-muted-foreground">{title}</h3>}
            {description && <p className="mt-0.5 text-xs text-muted-foreground">{description}</p>}
          </div>
          {actions}
        </header>
      )}
      <div className="divide-y divide-border overflow-hidden rounded-xl border bg-card text-card-foreground">
        {children}
      </div>
      {footer && <p className="px-1 text-xs text-muted-foreground">{footer}</p>}
    </section>
  )
}

interface ListRowProps {
  icon?: ReactNode
  title?: ReactNode
  description?: ReactNode
  trailing?: ReactNode
  /** Makes the whole row a button; controls inside must stop propagation. */
  onClick?: () => void
  disabled?: boolean
  className?: string
  children?: ReactNode
}

/** One row: what it is on the left, what it does on the right. */
export function ListRow({ icon, title, description, trailing, onClick, disabled, className, children }: ListRowProps) {
  const body = (
    <>
      {icon && <span className="flex shrink-0 items-center justify-center text-muted-foreground">{icon}</span>}
      <span className="min-w-0 flex-1 text-left">
        {title && <span className="block truncate text-sm">{title}</span>}
        {description && <span className="mt-0.5 block text-footnote text-muted-foreground">{description}</span>}
        {children}
      </span>
      {trailing && (
        <span className="flex min-w-0 max-w-[75%] shrink items-center justify-end gap-2 text-right">
          {trailing}
        </span>
      )}
    </>
  )
  const shape = 'flex min-h-13 w-full items-center gap-3 px-4 py-3'
  if (onClick) {
    return (
      <button
        type="button"
        onClick={onClick}
        disabled={disabled}
        className={cn(
          shape,
          'outline-none transition-colors duration-120 hover:bg-accent/60 focus-visible:bg-accent/60 disabled:pointer-events-none disabled:opacity-50',
          className,
        )}
      >
        {body}
      </button>
    )
  }
  return <div className={cn(shape, className)}>{body}</div>
}

/**
 * The value on the right of a row.
 *
 * It wraps instead of ellipsizing. A `max-w-[60%]` (or any percentage) on this
 * text used to resolve against a shrink-wrapped slot and collapse to a few
 * characters ("0…", "Miza…").
 */
export function ListValue({
  children,
  muted = false,
  selectable = false,
  className,
}: {
  children: ReactNode
  muted?: boolean
  selectable?: boolean
  className?: string
}) {
  return (
    <span
      className={cn(
        'min-w-0 text-right text-sm break-all',
        muted ? 'text-muted-foreground' : 'text-foreground',
        selectable && 'selectable',
        className,
      )}
    >
      {children}
    </span>
  )
}