import type { ButtonHTMLAttributes, ReactNode } from 'react'
import { cn } from '../../lib/utils'

interface HoverButtonProps extends ButtonHTMLAttributes<HTMLButtonElement> {
  contentClassName?: string
  children: ReactNode
}

/** Sidebar and segmented controls: soft background on hover instead of a sweep. */
export function HoverButton({
  contentClassName,
  className,
  children,
  type = 'button',
  ...props
}: HoverButtonProps) {
  return (
    <button
      type={type}
      className={cn('rounded-lg outline-none transition-colors hover:bg-muted', className)}
      {...props}
    >
      <span className={cn('flex items-center', contentClassName)}>{children}</span>
    </button>
  )
}