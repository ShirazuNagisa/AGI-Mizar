import { useMemo, useState, type ReactNode } from 'react'
import { motion } from 'motion/react'
import type { UsageOverview } from '@/api'
import { CountFlow } from '@/components/mizar/count-flow'
import { MetricCard } from '@/components/mizar/metric-card'
import { Notice } from '@/components/mizar/notice'
import { Section } from '@/components/mizar/section'
import { Segmented } from '@/components/mizar/segmented'
import { EASE_OUT_QUICK } from '@/lib/motion'
import { cn } from '@/lib/utils'
import { daysInRange, heatmapWindow, hourLabel, RANGES, summarize, type Range } from '@/usage'
import { Heatmap } from './Heatmap'
import { ModelTable } from './ModelTable'

type UsageView = 'overview' | 'models'

const VIEWS: { value: UsageView; label: string }[] = [
  { value: 'overview', label: '总览' },
  { value: 'models', label: '模型' },
]

const HEAT_LEGEND = ['bg-heat-0', 'bg-heat-1', 'bg-heat-2', 'bg-heat-3', 'bg-heat-4'] as const

interface UsageSectionProps {
  overview: UsageOverview | null
  loading: boolean
  error: string | null
}

/** One metric card, staggered after the three agent cards (indexes 3–8). */
function Metric({
  index,
  label,
  muted,
  children,
}: {
  index: number
  label: string
  muted: boolean
  children: ReactNode
}) {
  return (
    <motion.div
      className="min-w-0"
      initial={{ opacity: 0, y: 8 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.28, ease: EASE_OUT_QUICK, delay: 0.04 * index }}
    >
      <MetricCard label={label} muted={muted}>
        {children}
      </MetricCard>
    </motion.div>
  )
}

/**
 * Usage for the selected range, plus the year heatmap (the heatmap ignores the range).
 *
 * Session count is the kernel's `overview.sessions`, not a fold of the days:
 * `summarize` has no session total, and the previous page read it the same way.
 */
export function UsageSection({ overview, loading, error }: UsageSectionProps) {
  const [view, setView] = useState<UsageView>('overview')
  const [range, setRange] = useState<Range>('all')
  const days = useMemo(() => daysInRange(overview, range), [overview, range])
  const summary = useMemo(() => summarize(days), [days])
  const heat = useMemo(() => heatmapWindow(overview?.days ?? []), [overview])
  const pending = loading && overview === null
  const topModel = overview === null ? null : summary.topModel

  return (
    <Section
      title="用量"
      actions={
        <Segmented
          value={range}
          onValueChange={setRange}
          options={RANGES.map((entry) => ({ value: entry.id, label: entry.label }))}
          size="sm"
          ariaLabel="时间范围"
        />
      }
    >
      <Segmented
        value={view}
        onValueChange={setView}
        options={VIEWS}
        size="sm"
        ariaLabel="用量视图"
      />
      {error === null ? null : <Notice tone="error">统计暂时读不到：{error}</Notice>}
      {view === 'overview' ? (
        <>
          <div className="@container">
            <div className="grid grid-cols-2 gap-3 @min-[720px]:grid-cols-3">
              <Metric index={3} label="会话" muted={pending}>
                <CountFlow value={overview === null ? null : overview.sessions} />
              </Metric>
              <Metric index={4} label="消息" muted={pending}>
                <CountFlow value={overview === null ? null : summary.messages} />
              </Metric>
              <Metric index={5} label="总 token" muted={pending}>
                <CountFlow value={overview === null ? null : summary.tokens} />
              </Metric>
              <Metric index={6} label="活跃天数" muted={pending}>
                <CountFlow value={overview === null ? null : summary.activeDays} />
                <span className="text-sm font-normal text-muted-foreground"> 天</span>
              </Metric>
              <Metric index={7} label="高峰时段" muted={pending}>
                {overview === null ? '—' : hourLabel(summary.peakHour)}
              </Metric>
              <Metric index={8} label="常用模型" muted={pending}>
                <span className={topModel ? 'text-headline' : undefined} title={topModel || undefined}>
                  {topModel || '—'}
                </span>
              </Metric>
            </div>
          </div>
          <div className="min-w-0">
            <div className="flex items-center justify-between">
              <p className="text-footnote font-medium">过去一年</p>
              <div className="flex items-center gap-1 text-xs text-muted-foreground" aria-hidden>
                <span>少</span>
                {HEAT_LEGEND.map((shade) => (
                  <span key={shade} className={cn('size-2.5 rounded-[3px]', shade)} />
                ))}
                <span>多</span>
              </div>
            </div>
            <div className="mt-3">
              <Heatmap days={heat} />
            </div>
          </div>
        </>
      ) : (
        <ModelTable summary={summary} loading={loading} />
      )}
    </Section>
  )
}
