import { CircleAlert } from 'lucide-react'
import { cn } from '@/lib/utils'
import { isWindows } from '@/platform'
import { Button } from '@/components/ui/button'

interface ConnectionBannerProps {
  banner: string | null
  refreshState: () => void | Promise<void>
}

export function ConnectionBanner({ banner, refreshState }: ConnectionBannerProps) {
  if (!banner) return null
  return (
    <div
      className={cn(
        'flex h-8 shrink-0 items-center gap-2 border-b bg-warning/12 px-6 text-footnote',
        isWindows() && 'pr-[144px]',
      )}
    >
      <CircleAlert className="size-3.5 shrink-0 text-warning" aria-hidden />
      <span className="min-w-0 flex-1 truncate">{banner}</span>
      <Button variant="ghost" size="sm" onClick={() => void refreshState()}>
        重试
      </Button>
    </div>
  )
}