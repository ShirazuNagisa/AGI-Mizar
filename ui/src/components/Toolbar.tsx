import type { ReactNode } from 'react'
import { isMac, isWindows } from '../platform'

interface ToolbarProps {
 title: string
 children?: ReactNode
 /** A mark shown beside the title, e.g. an agent's connection lamp. */
 badge?: ReactNode
 /** A control before the title, e.g. the way back from a tool's page. */
 leading?: ReactNode
}

/**
 * The strip every page shares: what this page is, on the left, and what it can
 * do, on the right. On macOS and Windows it is also a drag region, so a window
 * without a title bar still moves by its top edge; Linux keeps its system title
 * bar and needs no drag region.
 *
 * 1-bit: the title is the same 12px as everything else, so a filled square
 * marks where it starts. Size alone cannot carry hierarchy in this theme.
 */
export function Toolbar({ title, badge, leading, children }: ToolbarProps) {
 const drag = isMac() || isWindows() ? { 'data-tauri-drag-region': 'deep' } : {}
 // Windows paints its window buttons into the top-right corner of the window;
 // reserve their 3 x 46px so the page's own actions stay clear of them. macOS
 // has no such strip on this side (its traffic lights sit over the sidebar).
 const reserved = isWindows() ? ' pr-[144px]' : ''
 return (
    <header
      {...drag}
      className={'flex h-12 shrink-0 items-center gap-2 mz-divide-b px-6' + reserved}
    >
      {leading}
      <span className="size-2 shrink-0 bg-primary" aria-hidden />
      <h1 className="text-[12px] tracking-[1px]">{title}</h1>
      {badge}
      <div className="flex-1" />
      {children}
    </header>
 )
}
