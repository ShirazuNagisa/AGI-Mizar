import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'

interface MetricCardProps {
  label: string
  children: ReactNode
  muted?: boolean
}

export function MetricCard({ label, children, muted }: MetricCardProps) {
  return (
    <div className="rounded-xl border bg-card p-5">
      <p className="text-footnote text-muted-foreground">{label}</p>
      <div className={cn('mt-2 text-display tabular-nums truncate', muted && 'text-muted-foreground')}>{children}</div>
    </div>
  )
}