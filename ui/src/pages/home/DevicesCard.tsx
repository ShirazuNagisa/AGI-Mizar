import { Server, Smartphone } from 'lucide-react'
import type { DeviceStatus, ServerMode, Session } from '@/api'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { ListRow } from '@/components/mizar/list'
import { Section } from '@/components/mizar/section'
import { StatusDot } from '@/components/mizar/status-dot'
import type { SettingsTabId } from '@/lib/settings-window'

interface DevicesCardProps {
  devices: DeviceStatus[]
  sessions: Session[]
  serverConnected: boolean
  serverMode: ServerMode
  relayUrl: string | null
  onOpenSettings: (tab: SettingsTabId) => void
}

/** Same wording as SettingsPage's `relative`. Kept here so that page stays untouched. */
function relative(at: number): string {
  const minutes = Math.round((Date.now() - at) / 60_000)
  if (minutes < 1) return '刚刚'
  if (minutes < 60) return `${minutes} 分钟前`
  const hours = Math.round(minutes / 60)
  if (hours < 24) return `${hours} 小时前`
  return new Date(at).toLocaleDateString('zh-CN')
}

/**
 * What the server row names.
 *
 * Official is a fixed label. Self-hosted names the live relay origin. When the
 * tunnel is down `relayUrl` is null, and the row says「自建」rather than「自建 · 」.
 */
function serverDetail(mode: ServerMode, relayUrl: string | null): string {
  if (mode !== 'selfHosted') return '官方服务器'
  if (relayUrl === null || relayUrl === '') return '自建'
  return `自建 · ${relayUrl}`
}

/** Phones paired to this computer, under the server they share. */
export function DevicesCard({
  devices,
  sessions,
  serverConnected,
  serverMode,
  relayUrl,
  onOpenSettings,
}: DevicesCardProps) {
  // A live-activity token only lights the lamp while something is running.
  const anyRunning = sessions.some((session) => session.running)
  const serverText = serverConnected ? '已连接' : '未连接'

  return (
    <Section
      title="手机与设备"
      actions={
        <Button type="button" variant="ghost" size="sm" onClick={() => onOpenSettings('devices')}>
          管理设备…
        </Button>
      }
    >
      <Card className="gap-0 divide-y overflow-hidden py-0 shadow-none">
        <ListRow
          icon={<Server size={16} />}
          title="服务器"
          description={serverDetail(serverMode, relayUrl)}
          trailing={
            <>
              <StatusDot state={serverConnected ? 'on' : 'off'} label={serverText} />
              <span className="text-footnote text-muted-foreground">{serverText}</span>
            </>
          }
        />
        {devices.length === 0 ? (
          <ListRow
            description={
              serverMode === 'selfHosted'
                ? '还没有配对的手机。'
                : '还没有手机连到这台电脑。在手机端 DSH Mizar 登录同一个账户即可。'
            }
          />
        ) : (
          devices.map((device) => {
            const online = device.online || (anyRunning && device.liveActivity === true)
            const text = online ? '在线' : `离线 · ${relative(device.lastSeenMs)}`
            return (
              <ListRow
                key={device.id}
                icon={<Smartphone size={16} />}
                title={device.name}
                description={device.model ? device.model : undefined}
                trailing={
                  <>
                    <StatusDot state={online ? 'on' : 'off'} pulse={online} label={text} />
                    <span className="text-footnote text-muted-foreground">{text}</span>
                  </>
                }
              />
            )
          })
        )}
      </Card>
    </Section>
  )
}
