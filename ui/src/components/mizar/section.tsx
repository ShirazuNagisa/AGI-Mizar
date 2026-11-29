import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

interface SectionProps {
  title: string
  description?: ReactNode
  actions?: ReactNode
  children: ReactNode
  className?: string
}

export function Section({ title, description, actions, children, className }: SectionProps) {
  return (
    <section className={cn('flex flex-col gap-3', className)}>
      <header className="flex items-end gap-3">
        <div className="min-w-0 flex-1">
          <h2 className="text-headline">{title}</h2>
          {description && <p className="mt-0.5 text-footnote text-muted-foreground">{description}</p>}
        </div>
        {actions && <div className="ml-auto shrink-0">{actions}</div>}
      </header>
      {children}
    </section>
  )
}