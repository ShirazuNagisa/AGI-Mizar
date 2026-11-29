import { motion } from 'motion/react'
import type { ReactNode } from 'react'
import { cn } from '@/lib/utils'
import { SPRING_SNAPPY } from '@/lib/motion'

interface NavItemProps {
  active: boolean
  icon: ReactNode
  label: ReactNode
  /** Beside the label, e.g. the experimental badge. */
  badge?: ReactNode
  /** At the row's end, e.g. a running count and a lamp. */
  trailing?: ReactNode
  onClick: () => void
}

/**
 * A sidebar row. The selection is one shared element (`sidebar-active`), so
 * moving between pages slides it rather than repainting two rows.
 */
export function NavItem({ active, icon, label, badge, trailing, onClick }: NavItemProps) {
  return (
    <button
      type="button"
      onClick={onClick}
      aria-current={active ? 'page' : undefined}
      className={cn(
        'relative isolate flex h-9 w-full items-center gap-2.5 rounded-lg px-2.5 text-sm outline-none transition-colors duration-120 focus-visible:ring-2 focus-visible:ring-sidebar-ring',
        active
          ? 'font-medium text-sidebar-accent-foreground'
          : 'text-sidebar-foreground hover:bg-sidebar-foreground/6',
      )}
    >
      {active && (
        <motion.span
          layoutId="sidebar-active"
          transition={SPRING_SNAPPY}
          className="absolute inset-0 -z-10 rounded-lg bg-sidebar-accent"
        />
      )}
      <span className="flex size-5 shrink-0 items-center justify-center [&_svg]:size-[18px]" aria-hidden>
        {icon}
      </span>
      <span className="min-w-0 truncate text-left">{label}</span>
      {badge}
      <span className="flex-1" />
      {trailing}
    </button>
  )
}