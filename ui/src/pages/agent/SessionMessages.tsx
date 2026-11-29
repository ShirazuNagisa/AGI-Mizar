import { useEffect, useState } from 'react'
import type { Kernel, TurnRecord } from '@/api'
import { Notice } from '@/components/mizar/notice'
import { failureMessage } from '@/lib/utils'

/** The last messages of one session, refreshed while the row stays open. */
export function SessionMessages({ kernel, session }: { kernel: Kernel; session: string }) {
  const [rows, setRows] = useState<TurnRecord[] | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    let timer: number | undefined

    async function load() {
      try {
        const next = await kernel.send<TurnRecord[]>({
          op: 'messages',
          session,
          limit: 50,
        })
        if (!cancelled) {
          setRows(next)
          setError(null)
        }
      } catch (reason) {
        if (!cancelled) setError(failureMessage(reason, '读不到消息'))
      }
      if (!cancelled) {
        timer = window.setTimeout(() => void load(), 1500)
      }
    }

    setRows(null)
    void load()
    return () => {
      cancelled = true
      if (timer !== undefined) window.clearTimeout(timer)
    }
  }, [kernel, session])

  useEffect(() => {
    return kernel.subscribe((event) => {
      if (event.type !== 'record_appended' || event.session !== session) return
      setRows((current) => {
        const next = (current ?? []).filter((row) => row.seq !== event.record.seq)
        next.push(event.record)
        next.sort((left, right) => left.seq - right.seq)
        return next.slice(-50)
      })
    }, () => {})
  }, [kernel, session])

  if (error !== null) {
    return <Notice tone="error">{error}</Notice>
  }
  if (rows === null) {
    return <p className="text-sm text-muted-foreground">读取中…</p>
  }
  const visible = rows
    .filter((row) => row.text !== null && row.text.trim() !== '')
    .slice(-20)
  if (visible.length === 0) {
    return <p className="text-sm text-muted-foreground">还没有可显示的消息。</p>
  }
  return (
    <div className="flex max-h-64 flex-col gap-3 overflow-y-auto rounded-lg border bg-card p-3">
      {visible.map((row) => (
        <div key={row.seq}>
          <div className="text-xs font-medium text-muted-foreground">
            {row.kind === 'user_message' ? '你' : row.kind === 'assistant_message' ? 'Agent' : '记录'}
          </div>
          <p className="selectable mt-0.5 text-sm whitespace-pre-wrap">{row.text}</p>
        </div>
      ))}
    </div>
  )
}
