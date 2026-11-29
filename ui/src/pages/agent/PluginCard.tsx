import { useEffect, useState } from 'react'
import { toast } from 'sonner'
import type { DshPluginView, Kernel } from '@/api'
import { Notice } from '@/components/mizar/notice'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Spinner } from '@/components/ui/spinner'
import { failureMessage } from '@/lib/utils'

/**
 * The plugin's own version check, kept separate from the dependency list because
 * it is the one thing here that is also an update: a person can come back after
 * a release and ask npm without repairing anything else.
 */
export function PluginCard({ kernel, plugin }: { kernel: Kernel; plugin: DshPluginView | null }) {
  const [view, setView] = useState<DshPluginView | null>(plugin)
  const [busy, setBusy] = useState<'check' | 'update' | null>(null)
  const [note, setNote] = useState<string | null>(null)

  useEffect(() => {
    setView(plugin)
  }, [plugin])

  async function check() {
    setBusy('check')
    setNote(null)
    try {
      setView(await kernel.send<DshPluginView>({ op: 'dsh_plugin_check' }))
    } catch (failure) {
      setNote(failureMessage(failure, '检查插件更新失败'))
    } finally {
      setBusy(null)
    }
  }

  async function update() {
    const installing = view?.installed === null
    setBusy('update')
    setNote(null)
    try {
      const next = await kernel.send<DshPluginView>({ op: 'dsh_plugin_update' })
      setView(next)
      toast.success(
        `已${installing ? '安装' : '更新'}到 ${next.installed ?? next.latest ?? '最新版本'}，重启 DeepSeek Harness 后生效`,
      )
    } catch (failure) {
      setNote(failureMessage(failure, '更新插件没有成功'))
    } finally {
      setBusy(null)
    }
  }

  const canUpdate = view?.updateAvailable === true

  return (
    <Card className="gap-0 p-5">
      <div className="flex items-baseline gap-2">
        <h3 className="text-headline">插件更新</h3>
        <span className="font-mono text-footnote">dsh-mizar</span>
      </div>
      <p className="mt-2 text-sm text-muted-foreground">{pluginLine(view)}</p>
      {note === null ? null : (
        <div className="mt-3">
          <Notice tone="error">{note}</Notice>
        </div>
      )}
      <div className="mt-4 flex flex-wrap gap-2">
        {canUpdate ? (
          <Button type="button" size="sm" onClick={() => void update()} disabled={busy !== null}>
            {busy === 'update' ? <Spinner /> : null}
            {view?.installed === null ? '安装' : '更新到'} {view?.latest}
          </Button>
        ) : null}
        <Button
          type="button"
          size="sm"
          variant="outline"
          onClick={() => void check()}
          disabled={busy !== null}
        >
          {busy === 'check' ? <Spinner /> : null}
          检查插件更新
        </Button>
      </div>
    </Card>
  )
}

/** The one sentence under "dsh-mizar". */
function pluginLine(view: DshPluginView | null): string {
  if (view === null) return '正在读取版本…'
  const installed = view.installed === null ? '本机未安装' : `本机 ${view.installed}`
  const latest =
    view.latest === null
      ? view.error === null
        ? '还没有检查 npm'
        : `无法检查 npm（${view.error}）`
      : `npm 最新 ${view.latest}`
  const suffix = view.cli ? '' : ' · 未找到 dsh 命令行，无法一键安装'
  return `${installed} · ${latest}${suffix}`
}
