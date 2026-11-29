import { useEffect, useRef, useState } from 'react'
import type { DependencyItem, DependencyReport, EngineId, Kernel } from '@/api'
import { Notice } from '@/components/mizar/notice'
import { StatusDot, type DotState } from '@/components/mizar/status-dot'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Spinner } from '@/components/ui/spinner'
import { failureMessage } from '@/lib/utils'

interface DependencyCardProps {
  kernel: Kernel
  engine: EngineId
  /** Changes when the link, the plugin, or the CLI moved. */
  revision: string
}

/**
 * The connection dependencies, and the one button that can fix them.
 *
 * The button does not stop at a diagnosis: it runs the same check, repairs what
 * this app knows how to repair (hooks, a plugin install, a reconnect) and then
 * re-reads, so a person who pressed it once sees either "完整" or the sentence
 * explaining why it is not.
 */
export function DependencyCard({ kernel, engine, revision }: DependencyCardProps) {
  const [report, setReport] = useState<DependencyReport | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  // A repair is itself the freshest read; letting the revision effect fire
  // while it runs would overwrite `changed` with a second, note-less report.
  const repairing = useRef(false)

  useEffect(() => {
    if (repairing.current) return
    setReport(null)
    setError(null)
    let cancelled = false
    void kernel
      .send<DependencyReport>({ op: 'dependencies', engine })
      .then((answer) => {
        if (!cancelled) setReport(answer)
      })
      .catch((failure) => {
        if (!cancelled) setError(failureMessage(failure, '依赖检查失败'))
      })
    return () => {
      cancelled = true
    }
  }, [kernel, engine, revision])

  async function checkAndRepair() {
    repairing.current = true
    setBusy(true)
    setError(null)
    try {
      setReport(await kernel.send<DependencyReport>({ op: 'dependencies_repair', engine }))
    } catch (failure) {
      setError(failureMessage(failure, '检查依赖完整性没有成功'))
    } finally {
      repairing.current = false
      setBusy(false)
    }
  }

  return (
    <Card className="gap-0 p-5">
      <div className="flex items-center gap-2">
        <h3 className="text-headline">连接依赖</h3>
        {report === null ? null : (
          <StatusDot className="ml-auto" state={reportDot(report)} label={report.summary} />
        )}
      </div>
      <p className="mt-1 text-footnote text-muted-foreground">
        一键检查缺失或过旧的依赖，并自动安装、更新或重新连接。
      </p>
      {report === null && error !== null ? null : (
        <p className="mt-4 text-sm">{report === null ? '正在读取依赖…' : report.summary}</p>
      )}
      {error === null ? null : (
        <div className="mt-3">
          <Notice tone="error">{error}</Notice>
        </div>
      )}
      <div className="mt-4 flex gap-2">
        <Button
          type="button"
          variant="outline"
          size="sm"
          onClick={() => void checkAndRepair()}
          disabled={busy}
        >
          {busy ? <Spinner /> : null}
          {busy ? '正在检查…' : '检查依赖完整性'}
        </Button>
        <Popover>
          <PopoverTrigger asChild>
            <Button type="button" variant="ghost" size="sm" disabled={report === null}>
              详情
            </Button>
          </PopoverTrigger>
          <PopoverContent align="start" sideOffset={8} collisionPadding={12} className="w-96">
            {report === null ? null : (
              <div className="flex flex-col">
                {report.items.map((item) => (
                  <div key={item.id} className="flex gap-2.5 py-1.5">
                    <StatusDot className="mt-1.5" state={itemDot(item.status)} label={item.label} />
                    <div className="min-w-0">
                      <div className="text-sm">{item.label}</div>
                      <div className="text-xs text-muted-foreground">{item.detail}</div>
                      {item.fix === null || item.status === 'ok' ? null : (
                        <div className="text-xs">会：{item.fix}</div>
                      )}
                    </div>
                  </div>
                ))}
                {report.changed.length === 0 ? null : (
                  <Notice tone="success" className="mt-2">
                    {report.changed.map((line) => (
                      <p key={line}>{line}</p>
                    ))}
                  </Notice>
                )}
                {report.error === null ? null : (
                  <div className="mt-2">
                    <Notice tone="error">{report.error}</Notice>
                  </div>
                )}
              </div>
            )}
          </PopoverContent>
        </Popover>
      </div>
    </Card>
  )
}

function reportDot(report: DependencyReport): DotState {
  if (report.ok) return 'on'
  if (report.items.some((item) => item.status === 'outdated' || item.status === 'unknown')) {
    return 'warn'
  }
  return 'off'
}

function itemDot(status: DependencyItem['status']): DotState {
  if (status === 'ok') return 'on'
  if (status === 'outdated' || status === 'unknown') return 'warn'
  return 'off'
}
