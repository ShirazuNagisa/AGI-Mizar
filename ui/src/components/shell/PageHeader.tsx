import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'
import { isMac, isWindows } from '@/platform'

interface PageHeaderProps {
  title: string
  icon?: ReactNode
  leading?: ReactNode
  badge?: ReactNode
  center?: ReactNode
  actions?: ReactNode
}

/**
 * The strip every page shares, the same height as the sidebar's top so the two
 * read as one toolbar. On macOS and Windows it is also the window's grip.
 */
export function PageHeader({ title, icon, leading, badge, center, actions }: PageHeaderProps) {
  const drag = isMac() || isWindows() ? { 'data-tauri-drag-region': 'deep' } : {}
  return (
    <header
      {...drag}
      className={cn(
        'relative flex h-(--header-h) shrink-0 items-center gap-2 border-b px-6',
        // Windows paints its three caption buttons into this corner.
        isWindows() && 'pr-[144px]',
      )}
    >
      {leading}
      {icon && <span className="flex items-center [&_svg]:size-[18px]" aria-hidden>{icon}</span>}
      <h1 className="truncate text-headline">{title}</h1>
      {badge}
      {center && <div className="absolute left-1/2 -translate-x-1/2">{center}</div>}
      <div className="flex-1" />
      {actions && <div className="flex items-center gap-2">{actions}</div>}
    </header>
  )
}