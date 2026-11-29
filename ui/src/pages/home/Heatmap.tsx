import { useMemo, useState } from 'react'
import type { UsageDay } from '@/api'
import { formatCount } from '@/format'
import { cn } from '@/lib/utils'

const LEVEL_CLASS = ['bg-heat-0', 'bg-heat-1', 'bg-heat-2', 'bg-heat-3', 'bg-heat-4'] as const

/** 0 is "nothing happened"; 1–4 scale with the busiest day of the year. */
function level(messages: number, max: number): number {
  if (messages === 0) return 0
  return Math.max(1, Math.min(4, Math.ceil((Math.log1p(messages) / Math.log1p(max)) * 4)))
}

/**
 * The past year as columns of weeks. The grid divides whatever width it is
 * given, so the window no longer has to be wide enough for fixed squares.
 */
export function Heatmap({ days }: { days: UsageDay[] }) {
  const [hovered, setHovered] = useState<UsageDay | null>(null)
  const { cells, weeks, max, total } = useMemo(() => {
    const first = days[0] ? new Date(`${days[0].date}T00:00:00`) : new Date()
    const lead = (first.getDay() + 6) % 7
    const padded: (UsageDay | null)[] = [...Array<null>(lead).fill(null), ...days]
    while (padded.length % 7 !== 0) padded.push(null)
    return {
      cells: padded,
      weeks: padded.length / 7,
      max: Math.max(1, ...days.map((day) => day.messages)),
      total: days.reduce((sum, day) => sum + day.messages, 0),
    }
  }, [days])

  return (
    <div>
      <div
        role="img"
        aria-label={`过去一年共 ${total} 条消息`}
        className="grid grid-flow-col grid-rows-7 gap-[3px]"
        style={{ gridTemplateColumns: `repeat(${weeks}, minmax(0, 1fr))` }}
        onPointerLeave={() => setHovered(null)}
      >
        {cells.map((day, index) => {
          const column = Math.floor(index / 7)
          if (day === null) return <span key={`pad-${index}`} className="aspect-square" />
          return (
            <span
              key={day.date}
              onPointerEnter={() => setHovered(day)}
              className={cn('mz-heat-in aspect-square rounded-[3px]', LEVEL_CLASS[level(day.messages, max)])}
              style={{ animationDelay: `${column * 6}ms` }}
            />
          )
        })}
      </div>
      <p className="mt-3 h-4 text-xs tabular-nums text-muted-foreground" aria-live="polite">
        {hovered
          ? `${hovered.date} · ${formatCount(hovered.messages)} 条消息`
          : `过去一年共 ${formatCount(total)} 条消息`}
      </p>
    </div>
  )
}
