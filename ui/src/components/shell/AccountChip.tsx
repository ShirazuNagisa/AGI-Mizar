import { useState, type ReactNode } from 'react'
import { Power, UserRound } from 'lucide-react'
import type { AccountUser, ServerMode } from '@/api'
import { StatusDot } from '@/components/mizar/status-dot'
import { Kbd } from '@/components/ui/kbd'
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover'
import { Separator } from '@/components/ui/separator'
import { cn } from '@/lib/utils'
import type { SettingsTabId } from '@/lib/settings-window'
import { isMac } from '@/platform'
import { quitApp, shellAvailable } from '@/shell'

interface AccountChipProps {
  account: AccountUser | null
  serverConnected: boolean
  serverMode: ServerMode
  serverOrigin: string | null
  relayUrl: string | null
  openSettings: (tab?: SettingsTabId) => void | Promise<void>
  rerunOnboarding: () => Promise<void>
}

function hostFromOrigin(origin: string | null): string {
  if (!origin) return ''
  try {
    return new URL(origin).hostname
  } catch {
    return origin
  }
}

function chipLine1(account: AccountUser | null, serverMode: ServerMode): string {
  if (serverMode === 'selfHosted') return '自建服务器'
  if (account) return account.username
  return '未登录'
}

function chipLine2(serverConnected: boolean, serverMode: ServerMode, host: string): string {
  if (serverMode === 'official') {
    return serverConnected ? '已连接 · 官方服务器' : '未连接 · 官方服务器'
  }
  return serverConnected ? `已连接 · ${host}` : `未连接 · ${host}`
}

function serverLabel(serverConnected: boolean, serverMode: ServerMode): string {
  if (serverMode === 'selfHosted') {
    return serverConnected ? '已连接到自建服务器' : '未连接到自建服务器'
  }
  return serverConnected ? '已连接到服务器' : '未连接'
}

function subscriptionLine(account: AccountUser): string {
  if (account.plan === 'paid') {
    return account.paidUntil === null
      ? '付费'
      : `付费 · 至 ${new Date(account.paidUntil).toLocaleDateString('zh-CN')}`
  }
  return '免费'
}

function PopoverMenuItem({
  children,
  className,
  onClick,
  disabled,
}: {
  children: ReactNode
  className?: string
  onClick: () => void
  disabled?: boolean
}) {
  return (
    <button
      type="button"
      disabled={disabled}
      onClick={onClick}
      className={cn(
        'flex h-8 w-full items-center gap-2 rounded-md px-2.5 text-sm outline-none transition-colors duration-120 hover:bg-accent disabled:pointer-events-none disabled:opacity-50',
        className,
      )}
    >
      {children}
    </button>
  )
}

export function AccountChip({
  account,
  serverConnected,
  serverMode,
  serverOrigin,
  relayUrl,
  openSettings,
  rerunOnboarding,
}: AccountChipProps) {
  const [open, setOpen] = useState(false)
  const [rerunning, setRerunning] = useState(false)
  const host = hostFromOrigin(serverOrigin ?? relayUrl)
  const title = serverMode === 'selfHosted' ? (serverOrigin ?? '') : (relayUrl ?? '')
  const popoverServer = serverLabel(serverConnected, serverMode)
  const showAccountEntry = serverMode !== 'selfHosted'
  const showQuit = shellAvailable()
  const settingsMod = isMac() ? '⌘,' : 'Ctrl,'

  async function handleRerun() {
    if (rerunning) return
    setRerunning(true)
    try {
      await rerunOnboarding()
      setOpen(false)
    } finally {
      setRerunning(false)
    }
  }

  const showInitial = account && serverMode !== 'selfHosted'

  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <button
          type="button"
          title={title || undefined}
          className="flex h-12 w-full items-center gap-2.5 rounded-lg px-2 hover:bg-sidebar-foreground/6"
        >
          {showInitial ? (
            <span className="flex size-7 shrink-0 items-center justify-center rounded-full bg-primary/12 text-footnote font-semibold text-primary">
              {account.username.slice(0, 1).toUpperCase()}
            </span>
          ) : (
            <span className="flex size-7 shrink-0 items-center justify-center rounded-full bg-sidebar-foreground/8 text-muted-foreground">
              <UserRound className="size-4" aria-hidden />
            </span>
          )}
          <span className="min-w-0 flex-1 text-left">
            <span className="block truncate text-sm font-medium">{chipLine1(account, serverMode)}</span>
            <span className="mt-0.5 flex items-center gap-1.5 text-xs text-muted-foreground">
              <StatusDot state={serverConnected ? 'on' : 'off'} />
              <span className="truncate">{chipLine2(serverConnected, serverMode, host)}</span>
            </span>
          </span>
        </button>
      </PopoverTrigger>
      <PopoverContent side="top" align="start" sideOffset={8} className="w-72 p-1">
        <div className="px-3 py-2.5">
          {account ? (
            <div className="flex items-center gap-3">
              <span className="flex size-9 shrink-0 items-center justify-center rounded-full bg-primary/12 text-sm font-semibold text-primary">
                {account.username.slice(0, 1).toUpperCase()}
              </span>
              <div className="min-w-0">
                <p className="truncate text-sm font-medium">{account.username}</p>
                <p className="truncate text-xs text-muted-foreground">{account.email ?? '—'}</p>
                <p className="mt-0.5 text-xs text-muted-foreground">{subscriptionLine(account)}</p>
              </div>
            </div>
          ) : (
            <div>
              <p className="text-sm font-medium">未登录</p>
              <p className="mt-1 text-xs text-muted-foreground">登录后，手机端可以远程连接这台电脑。</p>
            </div>
          )}
        </div>
        <Separator className="my-1" />
        <div className="px-3 py-2">
          <div className="flex items-center gap-2 text-sm">
            <StatusDot state={serverConnected ? 'on' : 'off'} />
            <span>{popoverServer}</span>
          </div>
          {(serverMode === 'selfHosted' || relayUrl) && (serverOrigin ?? relayUrl) && (
            <p className="mt-1 truncate font-mono text-xs text-muted-foreground">{serverOrigin ?? relayUrl}</p>
          )}
        </div>
        <Separator className="my-1" />
        <div className="flex flex-col gap-0.5 p-1">
          {showAccountEntry && (
            <PopoverMenuItem
              onClick={() => {
                void openSettings('account')
                setOpen(false)
              }}
            >
              {account ? '账户…' : '登录…'}
            </PopoverMenuItem>
          )}
          <PopoverMenuItem
            onClick={() => {
              void openSettings()
              setOpen(false)
            }}
          >
            <span className="flex-1 text-left">设置…</span>
            <Kbd>{settingsMod}</Kbd>
          </PopoverMenuItem>
          <PopoverMenuItem className="text-muted-foreground" disabled={rerunning} onClick={() => void handleRerun()}>
            {rerunning ? '正在重新进入…' : '重新运行新手引导'}
          </PopoverMenuItem>
          {showQuit && (
            <PopoverMenuItem
              onClick={() => {
                setOpen(false)
                void quitApp().catch(() => {})
              }}
            >
              <Power className="size-4" aria-hidden />
              退出 AGI Mizar
            </PopoverMenuItem>
          )}
        </div>
      </PopoverContent>
    </Popover>
  )
}