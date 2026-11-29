import type { ReactNode } from 'react'
import { Check } from 'lucide-react'
import { cn } from '@/lib/utils'

/**
 * A selectable card. Matches the shared ChoiceCard shape in the redesign spec
 * so the guide's server and agent choices use one control.
 */
export function ChoiceCard({
  title,
  detail,
  hint,
  icon,
  selected,
  disabled,
  onClick,
  className,
}: {
  title: ReactNode
  detail?: ReactNode
  hint?: ReactNode
  icon?: ReactNode
  selected: boolean
  disabled?: boolean
  onClick: () => void
  className?: string
}) {
  return (
    <button
      type="button"
      aria-pressed={selected}
      disabled={disabled}
      onClick={onClick}
      className={cn(
        'relative flex w-full flex-col gap-2 rounded-xl border-2 bg-card p-4 text-left outline-none focus-visible:ring-2 focus-visible:ring-ring',
        selected ? 'border-primary' : 'border-border hover:bg-accent/50',
        disabled && 'cursor-not-allowed',
        className,
      )}
    >
      {selected ? (
        <span className="absolute top-3 right-3 flex size-5 items-center justify-center rounded-full bg-primary text-primary-foreground">
          <Check className="size-3" aria-hidden />
        </span>
      ) : null}
      {icon ? <span className="text-foreground">{icon}</span> : null}
      <span className="block pr-6 text-sm">{title}</span>
      {detail === undefined ? null : (
        <span className="block text-footnote text-muted-foreground">{detail}</span>
      )}
      {hint === undefined ? null : <span className="block text-xs text-muted-foreground">{hint}</span>}
    </button>
  )
}
