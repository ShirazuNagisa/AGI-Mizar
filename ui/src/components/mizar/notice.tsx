import type { ReactNode } from 'react'
import { CircleAlert, CircleCheck, Info, TriangleAlert } from 'lucide-react'
import { cn } from '@/lib/utils'

interface NoticeProps {
  tone: 'info' | 'success' | 'warning' | 'error'
  title?: ReactNode
  children: ReactNode
  className?: string
}

const TONE_CLASS = {
  info: 'border-transparent bg-muted text-muted-foreground',
  success: 'border-success/25 bg-success/10 text-foreground',
  warning: 'border-warning/30 bg-warning/12 text-foreground',
  error: 'border-destructive/25 bg-destructive/8 text-destructive',
} as const

function ToneIcon({ tone }: { tone: NoticeProps['tone'] }) {
  const props = { className: 'size-3.5 shrink-0', 'aria-hidden': true as const }
  if (tone === 'success') return <CircleCheck {...props} />
  if (tone === 'warning') return <TriangleAlert {...props} />
  if (tone === 'error') return <CircleAlert {...props} />
  return <Info {...props} />
}

export function Notice({ tone, title, children, className }: NoticeProps) {
  return (
    <div
      role={tone === 'error' ? 'alert' : 'status'}
      className={cn(
        'flex gap-2 rounded-lg border px-3 py-2 text-footnote',
        TONE_CLASS[tone],
        className,
      )}
    >
      <ToneIcon tone={tone} />
      <div className="min-w-0 flex-1">
        {title && <p className="font-medium">{title}</p>}
        <div>{children}</div>
      </div>
    </div>
  )
}