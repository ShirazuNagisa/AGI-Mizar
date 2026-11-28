/**
 * Step 1's body: the kernel's dependency report, verbatim.
 *
 * Missing and unknown items keep their own detail line (the kernel's sentence,
 * not a rewrite), and the two macOS grants get a button that lands on the exact
 * System Settings pane.
 */
import { useState } from 'react'
import type { DependencyItem, Kernel, ToolDependencyReport } from '../../api'
import { Spinner } from '../../icons'
import { failureMessage } from '../../lib/utils'
import { Button } from '../ui/button'
import { StatusMark } from './StatusMark'

const PANE_LABELS: Record<string, string> = {
  accessibility: '辅助功能',
  screen: '屏幕录制',
}

function toneOf(status: DependencyItem['status']): 'ok' | 'unknown' | 'missing' {
  if (status === 'ok') return 'ok'
  if (status === 'unknown') return 'unknown'
  return 'missing'
}

export function DependencyReport({
  kernel,
  report,
  error,
  checking,
}: {
  kernel: Kernel
  report: ToolDependencyReport | null
  error: string | null
  checking: boolean
}) {
  const [opening, setOpening] = useState<string | null>(null)
  const [paneError, setPaneError] = useState<string | null>(null)

  async function openPane(item: string) {
    if (opening !== null) return
    setOpening(item)
    setPaneError(null)
    try {
      await kernel.send({ op: 'tool_permission_pane', tool: 'computer-use', item })
    } catch (failure) {
      setPaneError(failureMessage(failure, '打不开系统设置'))
    } finally {
      setOpening(null)
    }
  }

  if (error !== null) {
    return (
      <p className="border border-border px-2.5 py-1.5 text-[12px] leading-5 text-foreground" role="alert">
        依赖检查没有完成：{error}
      </p>
    )
  }
  if (report === null) {
    return (
      <p className="text-[12px] leading-5 text-muted-foreground" role="status" aria-live="polite">
        {checking ? '正在读取组件和权限状态…' : '还没有检查结果。'}
      </p>
    )
  }

  const needsPane = report.items.filter(
    (item) => PANE_LABELS[item.id] !== undefined && item.status !== 'ok',
  )
  return (
    <div className="flex flex-col gap-2" aria-busy={checking}>
      <p className="text-[12px] leading-5">{report.summary}</p>
      <ul className="flex flex-col">
        {report.items.map((item) => (
          <li key={item.id} className="mz-divide-t flex items-start gap-3 py-2">
            <span className="mt-1.5">
              <StatusMark tone={toneOf(item.status)} />
            </span>
            <span className="flex min-w-0 flex-col gap-0.5">
              <span className="text-[12px]">{item.label}</span>
              <span className="break-words text-[11px] leading-4 text-muted-foreground">{item.detail}</span>
              {item.fix === null ? null : (
                <span className="text-[11px] leading-4 text-muted-foreground">修复：{item.fix}</span>
              )}
            </span>
          </li>
        ))}
      </ul>
      {report.repaired.length === 0 ? null : (
        <ul className="flex flex-col gap-1">
          {report.repaired.map((line) => (
            <li key={line} className="text-[11px] leading-4">
              · {line}
            </li>
          ))}
        </ul>
      )}
      {report.hint === null ? null : (
        <p className="text-[11px] leading-5 text-muted-foreground">{report.hint}</p>
      )}
      {needsPane.length === 0 ? null : (
        <div className="flex flex-wrap gap-2">
          {needsPane.map((item) => {
            const pane = PANE_LABELS[item.id] ?? item.label
            return (
              <Button
                key={item.id}
                size="sm"
                variant="outline"
                disabled={opening !== null}
                onClick={() => void openPane(item.id)}
              >
                {opening === item.id ? <Spinner /> : null}
                打开「{pane}」
              </Button>
            )
          })}
        </div>
      )}
      {paneError === null ? null : (
        <p className="border border-border px-2.5 py-1.5 text-[11px] leading-5" role="alert">
          {paneError}
        </p>
      )}
    </div>
  )
}
