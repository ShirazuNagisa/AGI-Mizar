import type { ReactNode } from 'react'
import { Check } from 'lucide-react'
import { cn } from '@/lib/utils'

interface ChoiceCardProps {
  title: ReactNode
  detail?: ReactNode
  hint?: ReactNode
  icon?: ReactNode
  selected: boolean
  disabled?: boolean
  onClick: () => void
}

export function ChoiceCard({ title, detail, hint, icon, selected, disabled, onClick }: ChoiceCardProps) {
  return (
    <button
      type="button"
      aria-pressed={selected}
      disabled={disabled}
      onClick={onClick}
      className={cn(
        'relative rounded-xl border-2 bg-card p-4 text-left outline-none transition-colors duration-120 focus-visible:ring-2 focus-visible:ring-ring disabled:pointer-events-none disabled:opacity-50',
        selected ? 'border-primary' : 'border-border hover:bg-accent/50',
      )}
    >
      {selected && (
        <span className="absolute right-3 top-3 flex size-5 items-center justify-center rounded-full bg-primary text-primary-foreground">
          <Check className="size-3" strokeWidth={2.5} aria-hidden />
        </span>
      )}
      {icon && <div className="mb-2 text-muted-foreground">{icon}</div>}
      <div className="text-sm font-medium">{title}</div>
      {detail && <p className="mt-1 text-footnote text-muted-foreground">{detail}</p>}
      {hint && <p className="mt-2 text-xs text-muted-foreground">{hint}</p>}
    </button>
  )
}