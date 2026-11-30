import { useEffect, useRef, useState } from 'react'
import { Power, Settings, Smartphone } from 'lucide-react'
import type { DeviceStatus, EngineStatus, Kernel, StateSnapshot } from '@/api'
import { StatusDot } from '@/components/mizar/status-dot'
import { useTheme } from '@/hooks/use-theme'
import { ENGINE_MARKS } from '@/icons'
import { AGENTS } from '@/navigation'
import { applyPlatform } from '@/platform'
import { Separator } from '@/components/ui/separator'

/**
 * The tray page.
 *
 * A separate window, not a native menu: the menu bar draws its own rows, and
 * these rows need an icon on the left, a lamp pinned to the right and a width
 * that hugs the text. A native menu can do none of the three.
 *
 * It is the same React bundle, served from the kernel with `?panel=tray`, so it
 * reads state the way the window does.
 */
export function TrayPanel({ kernel }: { kernel: Kernel }) {
  const [snapshot, setSnapshot] = useState<StateSnapshot | null>(null)

  // The same appearance authority as the window. This window is not a child of
  // `Providers`, but the hook needs none: it reads the stored preference,
  // paints `.dark`, sets this window's native theme, and listens to both the
  // other windows' broadcasts and the system. Calling it is the whole point —
  // without it the panel kept whatever appearance it was created with.
  useTheme()

  useEffect(() => {
    let cancelled = false
    const read = () =>
      void kernel
        .state()
        .then((next) => {
          if (cancelled) return
          applyPlatform(next.platform)
          setSnapshot(next)
        })
        .catch(() => {})
    read()
    const timer = window.setInterval(read, 2000)
    return () => {
      cancelled = true
      window.clearInterval(timer)
    }
  }, [kernel])

  // The window is sized to what it actually drew. Measuring the DOM rather than
  // predicting row heights is the only version that cannot drift.
  const root = useRef<HTMLDivElement | null>(null)
  useEffect(() => {
    const element = root.current
    if (element === null) return
    const frame = requestAnimationFrame(() => {
      const height = Math.ceil(element.getBoundingClientRect().height)
      void import('@/shell')
        .then(({ panelResize }) => panelResize(height))
        .catch(() => {})
    })
    return () => cancelAnimationFrame(frame)
  }, [snapshot])

  const engines: EngineStatus[] = snapshot?.engines ?? []
  const devices: DeviceStatus[] = snapshot?.devices ?? []
  // A phone with only a live-activity token is reachable through the lock
  // screen, but that is only worth a lit lamp while something is running.
  const running = (snapshot?.sessions ?? []).some((session) => session.running)

  return (
    <div ref={root} className="flex w-full flex-col gap-1 bg-card p-1.5 text-card-foreground">
      <div className="flex flex-col">
        {AGENTS.map((agent) => {
          const status = engines.find((entry) => entry.engine === agent.engine)
          // Same rule as the sidebar: enabled here and live now, not merely
          // "the adapter could accept a prompt".
          const engaged = status?.engaged === true
          const Mark = ENGINE_MARKS[agent.engine]
          const label = agent.engine === 'dsh' ? agent.name : `${agent.name}（实验性）`
          // Same wording as the window: only DSH is「已连接」while idle.
          const lamp =
            agent.engine === 'dsh'
              ? engaged
                ? '已连接'
                : '未连接'
              : engaged
                ? '运行中'
                : '空闲'
          return (
            <button
              key={agent.engine}
              type="button"
              onClick={() =>
                void import('@/shell')
                  .then(({ panelOpenAgent }) => panelOpenAgent(agent.engine))
                  .catch(() => {})
              }
              className="flex h-8 w-full items-center gap-2 rounded-md px-2 text-left text-sm outline-none hover:bg-accent focus-visible:ring-2 focus-visible:ring-ring"
            >
              <span className="inline-flex size-[15px] shrink-0 items-center justify-center text-muted-foreground">
                <Mark size={15} />
              </span>
              <span className="min-w-0 flex-1 truncate">{label}</span>
              <StatusDot state={engaged ? 'on' : 'off'} label={lamp} />
            </button>
          )
        })}
      </div>

      <Separator className="my-1" />

      <div className="flex flex-col">
        {devices.length === 0 ? (
          <div className="flex h-8 items-center rounded-md px-2 text-sm">
            <span className="min-w-0 flex-1 truncate">没有同账户的设备</span>
          </div>
        ) : (
          devices.map((device) => {
            const connected = device.online || (running && device.liveActivity === true)
            return (
              <div key={device.name} className="flex h-8 items-center gap-2 rounded-md px-2 text-sm">
                <Smartphone className="size-[15px] shrink-0 text-muted-foreground" aria-hidden />
                <span className="min-w-0 flex-1 truncate">{device.name}</span>
                <StatusDot state={connected ? 'on' : 'off'} label={connected ? '在线' : '离线'} />
              </div>
            )
          })
        )}
      </div>

      <Separator className="my-1" />

      <button
        type="button"
        onClick={() => void import('@/shell').then(({ panelOpenSettings }) => panelOpenSettings())}
        className="flex h-8 items-center justify-center gap-2 rounded-md text-sm outline-none hover:bg-accent"
      >
        <Settings className="size-3.5" aria-hidden />
        设置
      </button>
      <button
        type="button"
        onClick={() => void import('@/shell').then(({ quitApp }) => quitApp())}
        className="flex h-8 items-center justify-center gap-2 rounded-md text-sm outline-none hover:bg-accent"
      >
        <Power className="size-3.5" aria-hidden />
        退出 AGI Mizar
      </button>
    </div>
  )
}
