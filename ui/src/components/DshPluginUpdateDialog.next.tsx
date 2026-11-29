import { useState } from 'react'
import type { DshPluginView, Kernel } from '@/api'
import { Notice } from '@/components/mizar/notice'
import { Button } from '@/components/ui/button'
import {
  Dialog,
  DialogContent,
  DialogDescription,
  DialogFooter,
  DialogHeader,
  DialogTitle,
} from '@/components/ui/dialog'
import { Spinner } from '@/components/ui/spinner'
import { failureMessage } from '@/lib/utils'

interface DshPluginUpdateDialogProps {
  plugin: DshPluginView
  kernel: Kernel
  /** Close without updating; the same release is not asked about again this session. */
  onDismiss: () => void
  /** The kernel's answer after a successful install. */
  onUpdated: (plugin: DshPluginView) => void
}

/**
 * The one popup the background check is allowed to open.
 *
 * It appears at launch (or when a later check finds a release) and offers the
 * same install the DSH page does. The plugin is on disk when the button
 * returns, but DSH keeps the version it loaded until it restarts. Escape and
 * the scrim belong to the dialog; both are ignored while an install is running.
 */
export function DshPluginUpdateDialog({
  plugin,
  kernel,
  onDismiss,
  onUpdated,
}: DshPluginUpdateDialogProps) {
  const [busy, setBusy] = useState(false)
  const [done, setDone] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  async function update() {
    setBusy(true)
    setError(null)
    try {
      const next = await kernel.send<DshPluginView>({ op: 'dsh_plugin_update' })
      onUpdated(next)
      setDone(next.installed ?? next.latest ?? '最新版本')
    } catch (failure) {
      setError(failureMessage(failure, '更新插件没有成功'))
    } finally {
      setBusy(false)
    }
  }

  const installed = plugin.installed === null ? '未安装' : plugin.installed
  const canUpdate = plugin.cli
  const installing = plugin.installed === null

  return (
    <Dialog
      open
      onOpenChange={(next) => {
        if (!next && !busy) onDismiss()
      }}
    >
      <DialogContent
        className="max-w-[440px] sm:max-w-[440px]"
        showCloseButton={false}
        onEscapeKeyDown={(event) => {
          if (busy) event.preventDefault()
        }}
        onPointerDownOutside={(event) => {
          if (busy) event.preventDefault()
        }}
      >
        <DialogHeader>
          <p className="text-xs font-medium text-muted-foreground">DSH 插件更新</p>
          <DialogTitle>{installing ? '安装 dsh-mizar 插件' : 'dsh-mizar 有新版本'}</DialogTitle>
          <DialogDescription>
            本机 {installed} · npm 最新 {plugin.latest}。{installing ? '安装' : '更新'}会通过 DSH
            自己的插件命令完成；完成后需要重启 DeepSeek Harness 才会加载新版本。
          </DialogDescription>
        </DialogHeader>
        {canUpdate ? null : (
          <Notice tone="warning">
            没有找到 dsh 命令行，无法一键安装。请确认 DeepSeek Harness 已安装，或按 DSH
            页面上的命令手动安装。
          </Notice>
        )}
        {done === null ? null : (
          <Notice tone="success">
            已{installing ? '安装' : '更新'}到 {done}，重启 DeepSeek Harness 后生效。
          </Notice>
        )}
        {error === null ? null : <Notice tone="error">{error}</Notice>}
        <DialogFooter>
          <Button type="button" variant="ghost" onClick={onDismiss} disabled={busy}>
            {done === null ? '稍后' : '关闭'}
          </Button>
          {done === null && canUpdate ? (
            <Button type="button" onClick={() => void update()} disabled={busy}>
              {busy ? <Spinner /> : null}
              {busy ? (installing ? '正在安装…' : '正在更新…') : installing ? '现在安装' : '现在更新'}
            </Button>
          ) : null}
        </DialogFooter>
      </DialogContent>
    </Dialog>
  )
}
