/**
 * The toolbox: the capabilities this app ships, one row each.
 *
 * A row is three things at once — what the tool is, a switch that turns it on,
 * and a way into the tool's own settings. They are separate controls on
 * purpose: flipping a switch must not also navigate, and opening the settings
 * must not toggle anything.
 */
import { ChevronRight, MousePointerClick, Network, Wrench } from 'lucide-react'
import type { ToolDependencyReport, ToolView } from '@/api'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { PageHeader } from '@/components/shell/PageHeader'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import { ScrollArea } from '@/components/ui/scroll-area'
import { Switch } from '@/components/ui/switch'

/** The mark each built-in tool draws beside its name. */
function ToolMark({ id }: { id: string }) {
  if (id === 'interconnect') return <Network className="size-[18px]" aria-hidden />
  if (id === 'computer-use') return <MousePointerClick className="size-[18px]" aria-hidden />
  return <Wrench className="size-[18px]" aria-hidden />
}

export function ToolboxPage({
  tools,
  busy,
  reports,
  onOpen,
  onToggle,
  onOpenPane,
  onRecheck,
}: {
  tools: ToolView[]
  /** The tool whose switch is in flight, if any. */
  busy: string | null
  /** What enabling a tool repaired, or what it still needs. */
  reports: Record<string, ToolDependencyReport>
  onOpen: (tool: ToolView) => void
  onToggle: (tool: ToolView, enabled: boolean) => void
  onOpenPane: (tool: ToolView, item?: string) => void
  onRecheck: (tool: ToolView) => void
}) {
  return (
    <div className="flex h-full min-w-0 flex-1 flex-col">
      <PageHeader title="工具箱" />
      <ScrollArea className="min-h-0 flex-1">
        <div className="mx-auto flex w-full max-w-[960px] flex-col gap-8 px-8 pt-6 pb-10">
          <p className="text-sm text-muted-foreground">
            这台电脑内置的 agent 工具。每个工具可以单独开关，点右侧箭头进入它的设置。
          </p>
          {tools.length === 0 ? (
            <ListGroup>
              <ListRow description="这个版本没有内置工具。" />
            </ListGroup>
          ) : (
            <ListGroup>
              {tools.map((tool) => {
                const report = reports[tool.id]
                const missing = report?.items.filter(
                  (entry) => entry.status === 'missing' || entry.status === 'outdated',
                )
                return (
                  <div key={tool.id}>
                    <ListRow
                      onClick={() => onOpen(tool)}
                      icon={
                        <span className="flex size-8 items-center justify-center rounded-lg bg-muted text-foreground">
                          <ToolMark id={tool.id} />
                        </span>
                      }
                      title={
                        <span className="flex items-center gap-2">
                          <span className="truncate">{tool.name}</span>
                          {tool.available ? null : (
                            <Badge variant="secondary" size="sm">
                              本平台不可用
                            </Badge>
                          )}
                        </span>
                      }
                      description={tool.summary}
                      trailing={
                        <>
                          <Switch
                            checked={tool.enabled}
                            disabled={!tool.available || busy === tool.id}
                            aria-label={`${tool.name}${tool.enabled ? '已开启' : '已关闭'}`}
                            onClick={(event) => event.stopPropagation()}
                            onPointerDown={(event) => event.stopPropagation()}
                            onKeyDown={(event) => event.stopPropagation()}
                            onCheckedChange={(next) => onToggle(tool, next)}
                          />
                          <ChevronRight className="size-4 text-muted-foreground" aria-hidden />
                        </>
                      }
                    />
                    {report === undefined ? null : (
                      <div className="border-t bg-muted/40 px-4 py-3 text-footnote">
                        {report.repaired.length === 0 ? null : (
                          <p className="text-muted-foreground">已自动补全：{report.repaired.join('；')}</p>
                        )}
                        {missing !== undefined && missing.length === 0 ? (
                          report.repaired.length === 0 ? (
                            <p className="text-muted-foreground">{report.summary}</p>
                          ) : null
                        ) : (
                          <div className="flex flex-wrap items-center gap-2">
                            {(missing?.filter(
                              (entry) => entry.id === 'screen' || entry.id === 'accessibility',
                            ).length ?? 0) > 1 ? (
                              <p className="w-full text-muted-foreground">
                                这两项权限在两个不同的面板里，分别点下面的按钮勾选。
                              </p>
                            ) : null}
                            <p className="text-muted-foreground">
                              还需要：{missing?.map((entry) => entry.label).join('、')}
                            </p>
                            {/* One button per pane: the two grants live in two different
                                panels, and sending both to the same one is how people end
                                up with half a permission. */}
                            {(missing ?? []).map((entry) => {
                              const pane =
                                entry.id === 'screen' ? '屏幕录制' : entry.id === 'accessibility' ? '辅助功能' : null
                              if (pane === null) return null
                              return (
                                <Button
                                  key={entry.id}
                                  size="sm"
                                  variant="outline"
                                  onClick={() => onOpenPane(tool, entry.id)}
                                >
                                  打开「{pane}」
                                </Button>
                              )
                            })}
                            <Button
                              size="sm"
                              variant="ghost"
                              disabled={busy === tool.id}
                              onClick={() => onRecheck(tool)}
                            >
                              重新检查
                            </Button>
                          </div>
                        )}
                      </div>
                    )}
                  </div>
                )
              })}
            </ListGroup>
          )}
        </div>
      </ScrollArea>
    </div>
  )
}
