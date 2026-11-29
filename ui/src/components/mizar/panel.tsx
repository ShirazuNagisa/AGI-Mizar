import type { HTMLAttributes } from 'react'
import { cn } from '../../lib/utils'

/** A bordered card surface without extra padding or shadow. */
export function Panel({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
  return <div className={cn('rounded-xl border border-border bg-card', className)} {...props} />
}

/** A panel with a titled strip on top, for grouped settings. */
export function PanelGroup({
  title,
  className,
  children,
}: HTMLAttributes<HTMLDivElement> & { title: string }) {
  return (
    <div className={cn('rounded-xl border border-border bg-card', className)}>
      <div className="border-b border-border px-3.5 py-1.5 text-muted-foreground">{title}</div>
      <div className="px-3.5 py-2.5">{children}</div>
    </div>
  )
}