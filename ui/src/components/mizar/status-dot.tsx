import { cn } from '@/lib/utils'

export type DotState = 'on' | 'off' | 'absent' | 'warn'

/**
 * A lamp. Colour is never the only difference: on is filled, off is a ring,
 * absent is a dashed ring, and warn is filled orange.
 */
export function StatusDot({
  state,
  label,
  pulse = false,
  className,
}: {
  state: DotState
  label?: string
  pulse?: boolean
  className?: string
}) {
  return (
    <span
      role="img"
      aria-label={label}
      title={label}
      className={cn(
        'relative inline-flex size-2 shrink-0 rounded-full',
        state === 'on' && 'bg-success',
        state === 'warn' && 'bg-warning',
        state === 'off' && 'border border-muted-foreground/70',
        state === 'absent' && 'border border-dashed border-muted-foreground/40',
        className,
      )}
    >
      {pulse && state === 'on' && (
        <span aria-hidden className="mz-breathe absolute inset-0 rounded-full bg-success" />
      )}
    </span>
  )
}