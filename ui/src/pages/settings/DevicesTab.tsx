import { useState } from 'react'
import { Ellipsis, Monitor, Smartphone, Trash2 } from 'lucide-react'
import { toast } from 'sonner'
import type { AccountDevice, AccountUser, DeviceStatus } from '@/api'
import { Badge } from '@/components/ui/badge'
import { Button } from '@/components/ui/button'
import {
  AlertDialog,
  AlertDialogAction,
  AlertDialogCancel,
  AlertDialogContent,
  AlertDialogDescription,
  AlertDialogFooter,
  AlertDialogHeader,
  AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import {
  DropdownMenu,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuTrigger,
} from '@/components/ui/dropdown-menu'
import { Spinner } from '@/components/ui/spinner'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { StatusDot } from '@/components/mizar/status-dot'
import { failureMessage } from '@/lib/utils'

/**
 * Desktops of the account, and the phones that can reach this computer.
 *
 * Removing a row asks in a dialog. The account's own list goes to the relay;
 * a phone that was only paired on this computer is forgotten locally.
 */
export function DevicesTab({
  selfHosted,
  account,
  devices,
  running,
  serverConnected,
  onlineDesktops,
  onRemoveDevice,
}: {
  selfHosted: boolean
  account: AccountUser | null
  devices: DeviceStatus[]
  running: boolean
  serverConnected: boolean
  onlineDesktops: Set<string>
  onRemoveDevice: (id: string, accountDevice: boolean) => Promise<void>
}) {
  const [pending, setPending] = useState<RemoveTarget | null>(null)
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)

  const desktops = selfHosted
    ? []
    : (account?.devices.filter((device) => device.platform !== 'ios') ?? [])
  const phones = selfHosted
    ? devices.map((device) => ({
        id: device.id,
        name: device.name,
        model: device.model ?? '',
        platform: 'ios',
        loginAt: 0,
        lastSeenAt: device.lastSeenMs,
        current: false,
      }))
    : (account?.devices.filter((device) => device.platform === 'ios') ?? [])
  const phoneOnline = selfHosted
    ? new Set(devices.filter((device) => device.online).map((device) => device.id))
    : phoneOnlineIds(account, devices, running)

  function ask(device: AccountDevice, accountDevice: boolean) {
    setError(null)
    setPending({ id: device.id, name: device.name, accountDevice })
  }

  async function confirm() {
    if (pending === null || busy) return
    setBusy(true)
    setError(null)
    try {
      await onRemoveDevice(pending.id, pending.accountDevice)
      const name = pending.name
      setPending(null)
      toast.success(`已删除「${name}」`)
    } catch (failure) {
      setError(failureMessage(failure, '删除失败'))
    } finally {
      setBusy(false)
    }
  }

  const connectionHint = selfHosted
    ? '自建服务器'
    : account === null
      ? '登录后自动连接'
      : '中继由账户决定'

  return (
    <>
      <DeviceGroup
        title="AGI Mizar 桌面端"
        icon={Monitor}
        devices={desktops}
        online={onlineDesktops}
        empty={
          selfHosted
            ? '自建服务器不提供账户设备列表'
            : account === null
              ? '登录后可查看同一账户下的桌面端'
              : '这个账户下还没有桌面端'
        }
        onRemove={selfHosted ? undefined : (device) => ask(device, true)}
      />
      <DeviceGroup
        title="Mizar 手机端"
        icon={Smartphone}
        devices={phones}
        online={phoneOnline}
        empty={
          selfHosted
            ? '还没有配对的手机'
            : account === null
              ? '登录后可查看同一账户下的手机'
              : '这个账户下还没有手机'
        }
        onRemove={(device) => ask(device, !selfHosted)}
      />
      <ListGroup title="连接状态">
        <ListRow
          icon={
            <StatusDot
              state={serverConnected ? 'on' : 'off'}
              label={serverConnected ? '已连接' : '未连接'}
            />
          }
          title={serverConnected ? '已连接' : '未连接'}
          trailing={<span className="text-sm text-muted-foreground">{connectionHint}</span>}
        />
      </ListGroup>

      <AlertDialog
        open={pending !== null}
        onOpenChange={(next) => {
          if (busy) return
          if (!next) {
            setPending(null)
            setError(null)
          }
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>删除「{pending?.name ?? ''}」？</AlertDialogTitle>
            <AlertDialogDescription>
              {pending?.accountDevice
                ? '它会从这个账户的设备列表中移除，该设备需要重新登录才会再出现。'
                : '它会从这台电脑的配对记录中移除，需要重新配对才能再连接。'}
            </AlertDialogDescription>
          </AlertDialogHeader>
          {error === null ? null : <Notice tone="error">{error}</Notice>}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={busy}>取消</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              disabled={busy}
              onClick={(event) => {
                event.preventDefault()
                void confirm()
              }}
            >
              {busy ? <Spinner /> : null}
              删除
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}

interface RemoveTarget {
  id: string
  name: string
  /** True when the relay owns the row; false for a phone paired only here. */
  accountDevice: boolean
}

function DeviceGroup({
  title,
  icon: Icon,
  devices,
  online,
  empty,
  onRemove,
}: {
  title: string
  icon: typeof Monitor
  devices: AccountDevice[]
  online: Set<string>
  empty: string
  /** Absent when this list cannot remove rows (a self-hosted install's desktops). */
  onRemove?: (device: AccountDevice) => void
}) {
  return (
    <ListGroup title={title}>
      {devices.length === 0 ? (
        <p className="px-4 py-3 text-sm text-muted-foreground">{empty}</p>
      ) : (
        devices.map((device) => (
          <ListRow
            key={device.id}
            icon={<Icon className="size-4" aria-hidden />}
            title={
              <span className="inline-flex max-w-full items-center gap-1.5">
                <span className="truncate">{device.name}</span>
                {device.current ? (
                  <Badge variant="secondary" size="sm">
                    本机
                  </Badge>
                ) : null}
              </span>
            }
            description={`${device.model} · 最近 ${relative(device.lastSeenAt)}`}
            trailing={
              <span className="flex items-center gap-1">
                <StatusDot state={online.has(device.id) ? 'on' : 'off'} label={online.has(device.id) ? '在线' : '离线'} />
                {onRemove !== undefined && !device.current ? (
                  <DeviceMenu name={device.name} onDelete={() => onRemove(device)} />
                ) : null}
              </span>
            }
          />
        ))
      )}
    </ListGroup>
  )
}

function DeviceMenu({ name, onDelete }: { name: string; onDelete: () => void }) {
  return (
    <DropdownMenu>
      <DropdownMenuTrigger asChild>
        <Button type="button" variant="ghost" size="icon-sm" aria-label={`${name} 的更多操作`}>
          <Ellipsis />
        </Button>
      </DropdownMenuTrigger>
      <DropdownMenuContent align="end">
        <DropdownMenuItem variant="destructive" onSelect={onDelete}>
          <Trash2 />
          删除…
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenu>
  )
}

/**
 * Which of the account's phones this computer can reach right now.
 *
 * The account list knows names and models, not sockets; the kernel knows
 * sockets and live-activity registrations, not account ids. The model is the
 * honest join (`iPhone17,1`), with the name as the fallback for a phone that
 * never reported one. A known model that disagrees blocks the name fallback:
 * two iPhones are both called "iPhone".
 */
function phoneOnlineIds(
  account: AccountUser | null,
  devices: DeviceStatus[],
  running: boolean,
): Set<string> {
  const reachable = devices.filter(
    (device) => device.online || (running && device.liveActivity === true),
  )
  const ids = new Set<string>()
  for (const device of account?.devices ?? []) {
    if (device.platform !== 'ios') continue
    const model = device.model?.toLowerCase()
    const name = device.name?.toLowerCase()
    const matches = reachable.some((local) => {
      const localModel = local.model?.toLowerCase()
      if (model !== undefined && localModel !== undefined) {
        return model === localModel
      }
      return name !== undefined && local.name.toLowerCase() === name
    })
    if (matches) ids.add(device.id)
  }
  return ids
}

function relative(at: number): string {
  const minutes = Math.round((Date.now() - at) / 60_000)
  if (minutes < 1) return '刚刚'
  if (minutes < 60) return `${minutes} 分钟前`
  const hours = Math.round(minutes / 60)
  if (hours < 24) return `${hours} 小时前`
  return new Date(at).toLocaleDateString('zh-CN')
}
