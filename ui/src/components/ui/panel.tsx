import type { HTMLAttributes } from 'react'
import { cn } from '../../lib/utils'
import { useIsOled } from '../../lib/oled'

/**
 * The one bordered surface this theme has.
 *
 * There is no shadow and no radius to separate a panel from the page, so the
 * border does all the work. Every card used to spell out `border
 * border-primary` by hand; routing them through here means the next theme change
 * touches one line.
 */
export function Panel({ className, ...props }: HTMLAttributes<HTMLDivElement>) {
 const oled = useIsOled()
 return (
    <div
      className={cn(
        oled ? 'mz-border' : 'rounded-xl border border-border bg-card',
        className,
      )}
      {...props}
    />
 )
}

/** A panel with a titled strip on top, for grouped settings. */
export function PanelGroup({
 title,
 className,
 children,
}: HTMLAttributes<HTMLDivElement> & { title: string }) {
 const oled = useIsOled()
 return (
    <div className={cn(oled ? 'mz-border' : 'rounded-xl border border-border bg-card', className)}>
      <div
        className={cn(
          'px-3.5 py-1.5',
          oled ? 'mz-divide-b' : 'border-b border-border text-muted-foreground',
        )}
      >
        {title}
      </div>
      <div className="px-3.5 py-2.5">{children}</div>
    </div>
 )
}
