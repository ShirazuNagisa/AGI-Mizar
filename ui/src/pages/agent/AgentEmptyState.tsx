import { useState } from 'react'
import { toast } from 'sonner'
import type { DependencyReport, EngineId, Kernel } from '@/api'
import { DshPluginHint } from '@/components/DshPluginHint'
import { Notice } from '@/components/mizar/notice'
import { Button } from '@/components/ui/button'
import { Spinner } from '@/components/ui/spinner'
import { ENGINE_INSTALL_HINTS } from '@/engines'
import { ENGINE_MARKS } from '@/icons'
import { failureMessage } from '@/lib/utils'

interface AgentEmptyStateProps {
  engine: EngineId
  name: string
  installed: boolean
  kernel: Kernel
  busy: boolean
  /** Failure from configure / rescan / reconnect. Success is a toast. */
  notice: string | null
  onConfigure: () => void
  onRescan: () => void
}

/**
 * The screen before an agent can be used.
 *
 * Not installed and installed-but-never-configured are different problems:
 * one sends the operator to a terminal, the other is one click. The dependency
 * check stays on this screen so a missing hook is found without a second trip
 * through the configured page after "一键配置" fails.
 */
export function AgentEmptyState({
  engine,
  name,
  installed,
  kernel,
  busy,
  notice,
  onConfigure,
  onRescan,
}: AgentEmptyStateProps) {
  const Mark = ENGINE_MARKS[engine]
  const [depsBusy, setDepsBusy] = useState(false)
  const [depsNotice, setDepsNotice] = useState<string | null>(null)

  async function repairDependencies() {
    setDepsBusy(true)
    setDepsNotice(null)
    try {
      const report = await kernel.send<DependencyReport>({
        op: 'dependencies_repair',
        engine,
      })
      const lines = [report.summary, ...report.changed].filter((line) => line.trim() !== '')
      if (report.error !== null) {
        setDepsNotice([...lines, report.error].join(' · '))
      } else if (lines.length > 0) {
        toast.success(lines.join(' · '))
      }
    } catch (error) {
      setDepsNotice(failureMessage(error, '检查依赖完整性没有成功'))
    } finally {
      setDepsBusy(false)
    }
  }

  return (
    <div className="mx-auto w-full max-w-[440px] pt-16 text-center">
      <Mark size={32} className="mx-auto text-muted-foreground" />
      {installed ? (
        <>
          <h2 className="mt-5 text-xl">尚未配置该 Agent</h2>
          <p className="mt-2 text-sm text-muted-foreground">
            {name} 已经装在这台电脑上，但还没有在这里启用。启用后它的会话才会出现在左侧。
          </p>
          <div className="mt-6 flex justify-center gap-2">
            <Button type="button" onClick={onConfigure} disabled={busy}>
              {busy ? <Spinner /> : null}
              一键配置
            </Button>
            <Button
              type="button"
              variant="outline"
              onClick={() => void repairDependencies()}
              disabled={depsBusy}
            >
              {depsBusy ? <Spinner /> : null}
              检查依赖完整性
            </Button>
          </div>
        </>
      ) : (
        <>
          <h2 className="mt-5 text-xl">本机未检测到该 Agent</h2>
          <p className="mt-2 text-sm text-muted-foreground">{ENGINE_INSTALL_HINTS[engine]}</p>
          <p className="mt-1 text-sm text-muted-foreground">
            装好后回到这里点「重新检测」，不用重启应用。
          </p>
          <div className="mt-6 flex justify-center gap-2">
            <Button type="button" onClick={onRescan} disabled={busy}>
              {busy ? <Spinner /> : null}
              重新检测
            </Button>
          </div>
        </>
      )}
      {depsNotice === null && notice === null ? null : (
        <div className="mt-3 flex flex-col gap-2 text-left">
          {depsNotice === null ? null : <Notice tone="error">{depsNotice}</Notice>}
          {notice === null ? null : <Notice tone="error">{notice}</Notice>}
        </div>
      )}
      {installed && engine === 'dsh' ? (
        <DshPluginHint className="mt-6 text-left" kernel={kernel} />
      ) : null}
    </div>
  )
}
