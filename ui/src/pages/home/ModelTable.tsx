import { Card } from '@/components/ui/card'
import { formatCount } from '@/format'
import type { Summary } from '@/usage'

/** Models, ranked by how much of the conversation they carried. */
export function ModelTable({ summary, loading }: { summary: Summary; loading: boolean }) {
  const top = Math.max(1, ...summary.models.map((model) => model.messages))
  return (
    <Card className="gap-0 overflow-hidden py-0 shadow-none">
      <div className="grid h-10 grid-cols-[1fr_88px_112px_160px] items-center border-b px-4 text-xs text-muted-foreground">
        <span>模型</span>
        <span className="text-right">消息</span>
        <span className="text-right">token</span>
        <span />
      </div>
      {summary.models.length === 0 ? (
        <p className="px-4 py-6 text-sm text-muted-foreground">
          {loading ? '正在读取…' : '这个时间范围内还没有可统计的会话。'}
        </p>
      ) : (
        <div className="divide-y">
          {summary.models.map((model) => (
            <div
              key={model.model}
              className="grid h-11 grid-cols-[1fr_88px_112px_160px] items-center px-4 text-sm"
            >
              <span className="min-w-0 truncate">{model.model}</span>
              <span className="text-right tabular-nums">{formatCount(model.messages)}</span>
              <span className="text-right tabular-nums">
                {formatCount(model.inputTokens + model.outputTokens)}
              </span>
              <span className="block h-1.5 overflow-hidden rounded-full bg-heat-0">
                <span
                  className="block h-full rounded-full bg-primary transition-[width] duration-(--duration-snappy) ease-(--ease-snappy)"
                  style={{ width: `${Math.max(2, (model.messages / top) * 100)}%` }}
                />
              </span>
            </div>
          ))}
        </div>
      )}
    </Card>
  )
}
