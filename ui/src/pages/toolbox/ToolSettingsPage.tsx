/**
 * One tool's own settings page.
 *
 * The toolbox row opens this; the back control returns to the list. The bodies
 * are not rebuilt here — Agent 互联 reuses the surface that used to live in
 * Settings, and computer use has a page of its own — so there is one
 * implementation per tool no matter which door opened it.
 */
import { ChevronLeft } from 'lucide-react'
import type { Kernel, ToolView } from '@/api'
import { PageHeader } from '@/components/shell/PageHeader'
import { Button } from '@/components/ui/button'
import { ScrollArea } from '@/components/ui/scroll-area'
import { ComputerUseSettings } from './ComputerUseSettings'
import { RemoteAgentSettings } from './RemoteAgentSettings'

export function ToolSettingsPage({
  tool,
  kernel,
  selfHosted,
  busy,
  onBack,
  onToggle,
}: {
  /** `null` when the link names a tool this build does not ship. */
  tool: ToolView | null
  kernel: Kernel
  /** Which relay this install talks to; Agent 互联's pairing surface is self-hosted only. */
  selfHosted: boolean
  /** Whether this tool's switch is in flight. */
  busy: boolean
  onBack: () => void
  onToggle: (enabled: boolean) => void
}) {
  const back = (
    <Button variant="ghost" size="icon-sm" aria-label="返回工具箱" onClick={onBack}>
      <ChevronLeft />
    </Button>
  )

  return (
    <div className="flex h-full min-w-0 flex-1 flex-col">
      <PageHeader title={tool?.name ?? '工具箱'} leading={back} />
      <ScrollArea className="min-h-0 flex-1">
        <div className="mx-auto flex w-full max-w-[960px] flex-col gap-8 px-8 pt-6 pb-10">
          {tool === null ? (
            <p className="pt-16 text-center text-sm text-muted-foreground">这个工具不在当前版本里。</p>
          ) : null}
          {tool?.id === 'interconnect' ? (
            <RemoteAgentSettings kernel={kernel} selfHosted={selfHosted} />
          ) : null}
          {tool?.id === 'computer-use' ? (
            <ComputerUseSettings tool={tool} kernel={kernel} busy={busy} onToggle={onToggle} />
          ) : null}
          {tool !== null && tool.id !== 'interconnect' && tool.id !== 'computer-use' ? (
            <p className="pt-16 text-center text-sm text-muted-foreground">这个工具还没有设置页。</p>
          ) : null}
        </div>
      </ScrollArea>
    </div>
  )
}
