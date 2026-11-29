import { useState } from 'react'
import type { EngineStatus, ServerMode } from '../api'
import { AGENT_TABS, inToolbox, type AgentTab, type Page, samePage } from '../navigation'
import { openSettings } from '../lib/settings-window'
import { ENGINE_MARKS, GearIcon, RingMark, ToolboxIcon } from '../icons'
import { cn } from '../lib/utils'
import { isMac, isWindows } from '../platform'
import { HoverButton } from './mizar/hover-button'

interface SidebarProps {
  engines: EngineStatus[]
  page: Page
  serverConnected: boolean
  /** Which relay the status row names: the official service or this install's. */
  serverMode: ServerMode
  /** The relay origin, shown as the row's tooltip so the domain is checkable. */
  serverOrigin: string | null
  onNavigate: (page: Page) => void
  /** Developer-only: put the first-run guide back on screen. */
  onRerunOnboarding: () => Promise<void>
}

function Lamp({ state, label }: { state: 'on' | 'off' | 'absent'; label?: string }) {
  const tone =
    state === 'on'
      ? 'bg-foreground'
      : state === 'off'
        ? 'border border-foreground bg-transparent'
        : 'border border-foreground/40 bg-transparent'
  return <span role="img" aria-label={label} title={label} className={cn('size-2 shrink-0 rounded-full', tone)} />
}

/** A CLI surface keeps its engine mark and adds a `>_` stamp at the corner. */
function AgentMark({ tab }: { tab: AgentTab }) {
  const Mark = ENGINE_MARKS[tab.engine]
  if (tab.surface !== 'cli') return <Mark size={18} />
  return (
    <span className="relative inline-flex size-[18px] shrink-0 items-center justify-center" aria-hidden>
      <Mark size={18} />
      <span className="absolute -bottom-1 -right-1 font-mono text-[6px] font-bold leading-none tracking-[-1px]">
        &gt;_
      </span>
    </span>
  )
}

const ROW_LABEL = 'flex w-full items-center gap-2.5 px-2'

/**
 * The window's left column: the mark that goes home, the five agent surfaces,
 * and the two places that are not agents. No rules between sections — spacing
 * is the separation.
 *
 * Only the current page is filled. Inverting every row would turn eight
 * navigation items into eight boxes.
 */
export function Sidebar({
  engines,
  page,
  serverConnected,
  serverMode,
  serverOrigin,
  onNavigate,
  onRerunOnboarding,
}: SidebarProps) {
  const [rerunning, setRerunning] = useState(false)
  const serverLabel =
    serverMode === 'selfHosted'
      ? serverConnected
        ? '已连接到自建服务器'
        : '未连接到自建服务器'
      : serverConnected
        ? '已连接到服务器'
        : '未连接'

  async function rerunGuide() {
    if (rerunning) return
    setRerunning(true)
    try {
      await onRerunOnboarding()
    } catch (error) {
      console.error('could not rerun onboarding', error)
    } finally {
      setRerunning(false)
    }
  }
  return (
    <aside className="flex h-full w-[240px] shrink-0 flex-col border-r border-border bg-background">
      {isMac() || isWindows() ? (
        <div data-tauri-drag-region className="h-8 shrink-0" />
      ) : (
        <div className="h-2 shrink-0" />
      )}

      <HoverButton
        onClick={() => onNavigate({ kind: 'home' })}
        className="mx-2 flex h-9 items-center text-left"
        contentClassName={cn(ROW_LABEL, 'gap-2')}
        aria-label="回到主页"
      >
        <RingMark />
        <span className="shrink-0 text-[12px] tracking-[1px]">AGI Mizar</span>
        <span className="flex-1" />
        <span
          className="flex min-w-0 items-center gap-1.5"
          title={serverOrigin ?? serverLabel}
          aria-label={serverLabel}
        >
          <Lamp state={serverConnected ? 'on' : 'off'} label={serverLabel} />
          <span
            className={cn(
              'shrink-0 text-[10px] leading-none tracking-[0.5px]',
              serverConnected ? 'text-foreground' : 'text-muted-foreground',
            )}
          >
            {serverConnected ? '已连接' : '未连接'}
          </span>
        </span>
      </HoverButton>

      <nav className="mt-3 flex flex-col px-2">
        {AGENT_TABS.map((tab) => {
          const status = engines.find((candidate) => candidate.engine === tab.engine)
          const engaged = status?.engaged === true
          const installed = status?.available ?? true
          const active = samePage(page, {
            kind: 'agent',
            engine: tab.engine,
            surface: tab.surface,
          })
          const lamp = engaged ? '已连接' : installed ? '未连接' : '本机未安装'
          return (
            <HoverButton
              key={tab.id}
              onClick={() =>
                onNavigate({ kind: 'agent', engine: tab.engine, surface: tab.surface })
              }
              className={cn('flex h-9 items-center text-left', active && 'bg-primary text-primary-foreground')}
              contentClassName={ROW_LABEL}
            >
              <AgentMark tab={tab} />
              <span className="min-w-0 truncate text-[12px]">{tab.name}</span>
              {tab.engine === 'dsh' ? null : (
                <span
                  className={cn(
                    'shrink-0 text-[9px] leading-none',
                    active ? 'text-primary-foreground/70' : 'text-muted-foreground',
                  )}
                >
                  （实验性）
                </span>
              )}
              <Lamp state={engaged ? 'on' : installed ? 'off' : 'absent'} label={lamp} />
            </HoverButton>
          )
        })}
      </nav>

      <div className="flex-1" />

      <div className="flex flex-col px-2 pb-2">
        <HoverButton
          onClick={() => onNavigate({ kind: 'toolbox' })}
          className={cn(
            'flex h-9 items-center text-left text-[12px]',
            inToolbox(page) && 'bg-primary text-primary-foreground',
          )}
          contentClassName={ROW_LABEL}
        >
          <ToolboxIcon size={17} />
          <span className="flex-1">工具箱</span>
        </HoverButton>

        <HoverButton
          onClick={() => void openSettings()}
          className="flex h-9 items-center text-left text-[12px]"
          contentClassName={ROW_LABEL}
        >
          <GearIcon size={17} />
          <span className="flex-1">设置</span>
        </HoverButton>

        <HoverButton
          onClick={() => void rerunGuide()}
          disabled={rerunning}
          className="flex h-8 items-center text-left text-[11px] text-muted-foreground"
          contentClassName={cn(ROW_LABEL, 'gap-2')}
        >
          <span className="flex-1">{rerunning ? '正在重新进入…' : '重新运行新手引导'}</span>
        </HoverButton>
      </div>
    </aside>
  )
}
