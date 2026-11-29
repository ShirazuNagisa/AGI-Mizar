/**
 * The Agent-interconnect settings surface.
 *
 * Two directions on one page: what this computer does with the subagents it
 * delegates (auto-archive, the dependency check) and what other computers may do
 * with it (who may use it, in which folders). The delegation list, the LAN
 * certificate and the audit tail live in the agent surfaces and the log export;
 * repeating them here made the page a dashboard instead of a setting.
 */
import { useEffect, useState } from 'react'
import { Check, ExternalLink } from 'lucide-react'
import { toast } from 'sonner'
import type {
  Kernel,
  PairingView,
  RemoteHealthReport,
  RemotePeerRow,
  RemotePeerView,
  RemotePrefs,
  SelfHostDesktopsResult,
} from '@/api'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { Section } from '@/components/mizar/section'
import { StatusDot } from '@/components/mizar/status-dot'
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
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { RadioGroup, RadioGroupItem } from '@/components/ui/radio-group'
import { Spinner } from '@/components/ui/spinner'
import { Switch } from '@/components/ui/switch'
import { Textarea } from '@/components/ui/textarea'
import { failureMessage } from '@/lib/utils'
import { desktopPlatform } from '@/platform'
import { exportText, shellAvailable } from '@/shell'
import { cn } from '@/lib/utils'

/** What removing a paired computer does, and does not, do. */
const REMOVE_NOTE =
  '移除只删除本机的配对记录，不会撤销对方电脑上已经发出的令牌；要彻底撤销，请在对方电脑的「已被远程使用」设备列表里移除这台电脑。'

export function RemoteAgentSettings({
  kernel,
  selfHosted,
}: {
  kernel: Kernel
  /** Which server this install talks to; the pairing surface is self-hosted only. */
  selfHosted: boolean
}) {
  const [prefs, setPrefs] = useState<RemotePrefs | null>(null)
  const [workspaces, setWorkspaces] = useState('')
  const [blocked, setBlocked] = useState('')
  const [busy, setBusy] = useState<'save' | 'check' | 'export' | null>(null)
  const [health, setHealth] = useState<RemoteHealthReport | null>(null)
  const [healthFailed, setHealthFailed] = useState(false)
  const [checking, setChecking] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [exported, setExported] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    void (async () => {
      try {
        const next = await kernel.send<RemotePrefs>({ op: 'remote_target_settings' })
        if (cancelled) return
        setPrefs(next)
        setWorkspaces(next.workspaces.join('\n'))
        setBlocked(next.blocked.join('\n'))
      } catch (failure) {
        if (!cancelled) setError(failureMessage(failure, '读取 Agent 互联设置失败'))
      }
    })()
    // The check is read-only and is the first thing a person would press; run it
    // once so the page opens with a verdict instead of a blank box.
    void (async () => {
      try {
        const next = await kernel.send<RemoteHealthReport>({ op: 'remote_health' })
        if (!cancelled) setHealth(next)
      } catch {
        // The report box says so instead of waiting forever; the button retries
        // with the sentence in the page's error line.
        if (!cancelled) setHealthFailed(true)
      }
    })()
    return () => {
      cancelled = true
    }
  }, [kernel])

  async function save(next: RemotePrefs) {
    setPrefs(next)
    setBusy('save')
    setError(null)
    try {
      await kernel.send<RemotePrefs>({
        op: 'set_remote_target_settings',
        enabled: next.enabled,
        allow_lan: next.allowLan,
        allow_wan: next.allowWan,
        allow_all_workspaces: next.allowAllWorkspaces,
        auto_archive: next.autoArchive,
        workspaces: next.workspaces,
        blocked: next.blocked,
      })
      toast.success('已保存')
      // The policy is one of the items, so the verdict has to follow the switch
      // rather than wait for the next page visit. A failed re-read is not a
      // failed save: the switch stays where it was and the report says it
      // could not be read.
      try {
        setHealth(await kernel.send<RemoteHealthReport>({ op: 'remote_health' }))
        setHealthFailed(false)
      } catch {
        setHealthFailed(true)
      }
    } catch (failure) {
      setError(failureMessage(failure, '没有记住 Agent 互联设置'))
    } finally {
      setBusy(null)
    }
  }

  async function checkDependencies() {
    setChecking(true)
    setBusy('check')
    setError(null)
    try {
      setHealth(await kernel.send<RemoteHealthReport>({ op: 'remote_health', repair: true }))
      setHealthFailed(false)
    } catch (failure) {
      setError(failureMessage(failure, '检查依赖完整性没有成功'))
    } finally {
      setChecking(false)
      setBusy(null)
    }
  }

  async function exportLogs() {
    setBusy('export')
    setError(null)
    setExported(null)
    try {
      const log = await kernel.send<{ path: string; text: string }>({ op: 'remote_logs' })
      const name = `agi-mizar-remote-logs-${timestamp()}.txt`
      if (shellAvailable()) {
        // The shell owns the save dialog; a cancelled dialog is not a failure
        // and must not claim a file was written.
        const path = await exportText(name, log.text)
        if (path !== null) setExported(path)
        return
      }
      // A browser page has no shell (the dev loop): the download attribute is
      // the only way to hand the file over, and the audit file's path is still
      // shown so a terminal can find it.
      const url = URL.createObjectURL(new Blob([log.text], { type: 'text/plain;charset=utf-8' }))
      const link = document.createElement('a')
      link.href = url
      link.download = name
      link.click()
      URL.revokeObjectURL(url)
      setExported(name)
    } catch (failure) {
      setError(failureMessage(failure, '导出日志没有成功'))
    } finally {
      setBusy(null)
    }
  }

  return (
    <div className="flex flex-col gap-8">
      <p className="text-sm text-muted-foreground">
        Agent 互联让一个 Agent 把任务交给 DSH 子代理执行：可以在本机，也可以在另一台同账户的电脑上。
        在 Agent 中使用本功能提供的 skill（agi-mizar-remote）即可，支持 DSH、Claude Code 与 Codex。
        参考教程：
        <Button
          variant="link"
          className="h-auto p-0"
          onClick={() =>
            void kernel.send({
              op: 'open_external',
              url: 'https://dsh-mizar.shirazu-nagisa.com/docs/',
            })
          }
        >
          https://dsh-mizar.shirazu-nagisa.com/docs/
          <ExternalLink className="size-3" aria-hidden />
        </Button>
      </p>

      <Section
        title="依赖完整性"
        description="检查 agi-remote 工具、各 Agent（DSH / Claude Code / Codex）里的 MCP 条目与 skill、账户和两条线路；能修的部分会一并修好。"
        actions={
          <Button
            size="sm"
            variant="outline"
            onClick={() => void checkDependencies()}
            disabled={checking || busy !== null}
          >
            {checking ? <Spinner /> : null}
            {checking ? '正在检查…' : '检查依赖完整性'}
          </Button>
        }
      >
        <HealthReport report={health} failed={healthFailed} />
      </Section>

      <ListGroup title="派出的子代理">
        {prefs === null ? (
          <ListRow description="读取中…" />
        ) : (
          <>
            <ListRow
              title="任务结束后自动归档子代理会话"
              description="本机与远程委派都适用：任务完成或失败后把该子代理会话归档，不再堆在 DSH 会话列表里；被取消的任务保留。默认开启。"
              trailing={
                <Switch
                  checked={prefs.autoArchive}
                  aria-label="任务结束后自动归档子代理会话"
                  onCheckedChange={(autoArchive) => void save({ ...prefs, autoArchive })}
                />
              }
            />
            <p className="px-4 py-3 text-footnote text-muted-foreground">
              开启时每个子代理任务是一次性的：任务结束即归档，之后不能再向该会话追加；需要多轮追加就把这里关掉。
              归档只影响 DSH 的会话列表，不删除内容。
            </p>
          </>
        )}
      </ListGroup>

      {selfHosted ? <SelfHostedPairing kernel={kernel} /> : null}

      {prefs === null ? (
        <ListGroup title="被远程使用（这台电脑）">
          <ListRow description={error === null ? '读取中…' : '没有读到这台电脑的设置'} />
        </ListGroup>
      ) : (
        <ListGroup title="被远程使用（这台电脑）">
          <ListRow
            title="允许其他电脑把任务交给本机"
            description="关闭时 19393 不监听，任何 peer token 都不会被签发"
            trailing={
              <Switch
                checked={prefs.enabled}
                aria-label="允许其他电脑把任务交给本机"
                onCheckedChange={(enabled) => void save({ ...prefs, enabled })}
              />
            }
          />
          <ListRow
            title="允许局域网直连"
            description={
              selfHosted
                ? '自建服务器暂不支持局域网直连；配对与委派统一经过你自己的服务器'
                : '同账户、同一局域网；不经过 relay，免费'
            }
            trailing={
              <Switch
                checked={prefs.allowLan}
                disabled={selfHosted}
                aria-label="允许局域网直连"
                onCheckedChange={(allowLan) => void save({ ...prefs, allowLan })}
              />
            }
          />
          <ListRow
            title={selfHosted ? '允许跨网（自建服务器）' : '允许跨网（付费）'}
            description={
              selfHosted ? '通过你自己的 relay 转发；不需要账户，也不需要付费' : '通过账户 relay；需要付费账户'
            }
            trailing={
              <Switch
                checked={prefs.allowWan}
                aria-label={selfHosted ? '允许跨网（自建服务器）' : '允许跨网（付费）'}
                onCheckedChange={(allowWan) => void save({ ...prefs, allowWan })}
              />
            }
          />
          <ListRow
            title="对委派机开放所有工作区"
            description="打开后不再限制工作区白名单，委派机可查询本机 DSH 的全部工作区"
            trailing={
              <Switch
                checked={prefs.allowAllWorkspaces}
                aria-label="对委派机开放所有工作区"
                onCheckedChange={(allowAllWorkspaces) => void save({ ...prefs, allowAllWorkspaces })}
              />
            }
          />
          {prefs.allowAllWorkspaces ? (
            <div className="px-4 py-3">
              <Notice tone="info">
                已开放全部工作区。委派机将直接看到本机 DSH 的现有工作区，不再使用下面的白名单。
              </Notice>
            </div>
          ) : (
            <div className="px-4 py-3">
              <Field>
                <FieldLabel htmlFor="remote-workspaces">可远程使用的工作区</FieldLabel>
                <Textarea
                  id="remote-workspaces"
                  className="min-h-24 font-mono text-footnote"
                  value={workspaces}
                  spellCheck={false}
                  onChange={(event) => setWorkspaces(event.target.value)}
                  placeholder={desktopPlatform() === 'macos' ? '/Users/you/project' : 'C:\\Users\\you\\project'}
                />
                <FieldDescription>一行一个绝对路径。远程 peer 只能在这些目录里创建会话。</FieldDescription>
              </Field>
            </div>
          )}
          <div className="px-4 py-3">
            <Field>
              <FieldLabel htmlFor="remote-blocked">拒绝的设备</FieldLabel>
              <Textarea
                id="remote-blocked"
                className="min-h-24 font-mono text-footnote"
                value={blocked}
                spellCheck={false}
                onChange={(event) => setBlocked(event.target.value)}
                placeholder="device-id"
              />
              <FieldDescription>一行一个 deviceId。即使 token 有效，LAN/WAN 连接也会被拒绝。</FieldDescription>
            </Field>
          </div>
          <div className="flex items-center gap-2 px-4 py-3">
            <Button
              size="sm"
              disabled={busy !== null}
              variant="outline"
              onClick={() =>
                void save({
                  ...prefs,
                  workspaces: prefs.allowAllWorkspaces ? prefs.workspaces : lines(workspaces),
                  blocked: lines(blocked),
                })
              }
            >
              {prefs.allowAllWorkspaces ? '保存拒绝列表' : '保存工作区与拒绝列表'}
            </Button>
          </div>
        </ListGroup>
      )}

      <ListGroup>
        <ListRow
          description="导出 Agent 互联的全部日志：审计记录、委派记录和当时的依赖状态，不含 prompt 与回复正文。"
          trailing={
            <Button size="sm" variant="outline" onClick={() => void exportLogs()} disabled={busy !== null}>
              {busy === 'export' ? <Spinner /> : null}
              导出日志
            </Button>
          }
        />
      </ListGroup>

      {exported === null ? null : (
        <p className="selectable font-mono text-xs text-muted-foreground">{exported}</p>
      )}

      {error === null ? null : <Notice tone="error">{error}</Notice>}
    </div>
  )
}

/** The verdict and its items; the same drawing the agent page uses. */
function HealthReport({
  report,
  failed,
}: {
  report: RemoteHealthReport | null
  failed: boolean
}) {
  if (report === null) {
    return (
      <Card className="p-4">
        <p className="text-sm text-muted-foreground">
          {failed ? '没有读到依赖状态，点上面的按钮重试。' : '正在读取依赖…'}
        </p>
      </Card>
    )
  }
  return (
    <Card className="gap-3 p-4">
      <div className="flex items-center gap-2">
        <StatusDot state={report.ok ? 'on' : 'off'} label={report.summary} />
        <span className="text-sm">{report.summary}</span>
      </div>
      <div className="flex flex-col gap-1.5">
        {report.items.map((item) => (
          <div key={item.id} className="flex items-start gap-2 text-sm">
            <span className="mt-1.5">
              <StatusDot
                state={item.status === 'ok' ? 'on' : item.status === 'outdated' ? 'warn' : 'off'}
                label={item.label}
              />
            </span>
            <span className="min-w-0">
              <span>{item.label}</span>
              <span className="text-muted-foreground"> · {item.detail}</span>
              {item.fix === null || item.status === 'ok' ? null : (
                <span className="text-muted-foreground">（会：{item.fix}）</span>
              )}
            </span>
          </div>
        ))}
      </div>
      {report.changed.length === 0 ? null : (
        <Notice tone="success">
          {report.changed.map((line) => (
            <p key={line}>{line}</p>
          ))}
        </Notice>
      )}
      {report.error === null ? null : <Notice tone="error">{report.error}</Notice>}
    </Card>
  )
}

/** One path per line, trimmed, as the kernel stores them. */
function lines(text: string): string[] {
  return text
    .split('\n')
    .map((line) => line.trim())
    .filter(Boolean)
}

/** `20261108-1842` for a filename that sorts by time. */
function timestamp(): string {
  const now = new Date()
  const pad = (value: number) => String(value).padStart(2, '0')
  return `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}-${pad(now.getHours())}${pad(now.getMinutes())}`
}

/** What the paired list needs; the token never reaches this file. */
interface PairedPeer {
  id: string
  name: string
  origin: string
}

/**
 * Pairing two computers on the operator's own relay.
 *
 * Both halves live in one card because they are one conversation: this computer
 * shows a code, the other one lists this computer and asks for it. A
 * self-hosted relay has no account to discover with, so the relay's directory
 * plus this code is the whole trust ceremony.
 */
function SelfHostedPairing({ kernel }: { kernel: Kernel }) {
  const [pairing, setPairing] = useState<PairingView | null>(null)
  const [pairingError, setPairingError] = useState<string | null>(null)
  const [codeBusy, setCodeBusy] = useState(false)

  const [directory, setDirectory] = useState<SelfHostDesktopsResult | null>(null)
  const [directoryBusy, setDirectoryBusy] = useState(false)

  const [peers, setPeers] = useState<PairedPeer[] | null>(null)
  const [peersError, setPeersError] = useState<string | null>(null)

  const [selectedRoom, setSelectedRoom] = useState('')
  const [code, setCode] = useState('')
  const [pairingBusy, setPairingBusy] = useState(false)
  const [removing, setRemoving] = useState<string | null>(null)
  const [pendingRemove, setPendingRemove] = useState<PairedPeer | null>(null)
  const [removeError, setRemoveError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)

  useEffect(() => {
    let cancelled = false
    // The code is reused while it lives, so opening the page must not
    // invalidate one somebody is reading off the screen.
    void (async () => {
      try {
        const next = await kernel.send<PairingView>({ op: 'pairing', refresh: false })
        if (!cancelled) setPairing(next)
      } catch (failure) {
        if (!cancelled) setPairingError(failureMessage(failure, '没有拿到这台电脑的配对码'))
      }
    })()
    return () => {
      cancelled = true
    }
  }, [kernel])

  async function loadPeers() {
    setPeersError(null)
    try {
      const answer = await kernel.send<{
        thisDeviceId: string | null
        peers: RemotePeerRow[]
      }>({ op: 'remote_peers' })
      // Self-hosted rows carry the id twice (`id` and `deviceId`); the
      // window's id is the host-issued one.
      setPeers(
        answer.peers.map((row) => ({
          id: row.id ?? row.deviceId,
          name: row.name,
          origin: row.origin ?? '',
        })),
      )
    } catch (failure) {
      setPeersError(failureMessage(failure, '没有读到已配对的电脑'))
      setPeers([])
    }
  }

  async function loadDirectory() {
    setDirectoryBusy(true)
    setError(null)
    try {
      const answer = await kernel.send<SelfHostDesktopsResult>({ op: 'selfhost_desktops' })
      setDirectory(answer)
      // A room that disappeared must not stay selected: pairing would 404.
      if (
        selectedRoom !== '' &&
        !answer.desktops.some((desktop) => desktop.room === selectedRoom)
      ) {
        setSelectedRoom('')
      }
    } catch (failure) {
      setDirectory({ desktops: [], error: { code: 'NETWORK', message: failureMessage(failure, '') } })
    } finally {
      setDirectoryBusy(false)
    }
  }

  useEffect(() => {
    void loadPeers()
    void loadDirectory()
    // Both are reads of the server this page is about; one run per mount is
    // enough and the buttons refresh them.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [kernel])

  async function refreshCode() {
    setCodeBusy(true)
    setPairingError(null)
    try {
      setPairing(await kernel.send<PairingView>({ op: 'pairing', refresh: true }))
    } catch (failure) {
      setPairingError(failureMessage(failure, '没有换到新的配对码'))
    } finally {
      setCodeBusy(false)
    }
  }

  async function pair() {
    if (selectedRoom === '' || code.trim() === '') return
    setPairingBusy(true)
    setError(null)
    setNotice(null)
    try {
      const answer = await kernel.send<{ peer: RemotePeerView }>({
        op: 'peer_pair',
        room: selectedRoom,
        code: code.trim(),
      })
      setCode('')
      setNotice(`已与「${answer.peer.name}」配对。现在可以让 Agent 把任务交给它。`)
      await loadPeers()
    } catch (failure) {
      setError(pairFailureCopy(failure))
    } finally {
      setPairingBusy(false)
    }
  }

  async function confirmRemove() {
    const peer = pendingRemove
    if (peer === null || removing !== null) return
    setRemoving(peer.id)
    setRemoveError(null)
    try {
      await kernel.send<{ removed: boolean }>({ op: 'peer_forget', id: peer.id })
      toast.success(`已从本机移除「${peer.name}」。对方电脑上的令牌仍然有效。`)
      setPendingRemove(null)
      await loadPeers()
    } catch (failure) {
      setRemoveError(failureMessage(failure, '没有移除这台电脑'))
    } finally {
      setRemoving(null)
    }
  }

  const chosen = directory?.desktops.find((desktop) => desktop.room === selectedRoom) ?? null
  const removeBusy = removing !== null

  return (
    <>
      <ListGroup title="本机的配对码">
        <div className="flex flex-col gap-2 px-4 py-3">
          <p className="text-footnote text-muted-foreground">
            在另一台电脑上打开「工具箱 → Agent 互联 → 配对另一台电脑」，选中这台电脑，再输入下面的码。
            码只能用一次。
          </p>
          <div className="flex flex-wrap items-center gap-3">
            <span className="selectable font-mono text-2xl tracking-widest">{pairing?.code ?? '—'}</span>
            <Button size="sm" variant="outline" onClick={() => void refreshCode()} disabled={codeBusy}>
              {codeBusy ? <Spinner /> : null}
              {codeBusy ? '正在生成…' : '换一个'}
            </Button>
          </div>
          {pairingError === null ? null : <Notice tone="error">{pairingError}</Notice>}
          <p className="text-footnote text-muted-foreground">
            {pairing === null
              ? '等待这台电脑的远程服务启动…'
              : pairing.uri.includes('u=')
                ? '配对码里已带自建服务器地址，局域网或跨网都能用。'
                : '自建服务器还没连上：对方需要能连到这台电脑所在的服务器，连上后二维码才会带服务器地址。'}
          </p>
        </div>
      </ListGroup>

      <ListGroup
        title="配对另一台电脑"
        actions={
          <Button
            size="sm"
            variant="outline"
            onClick={() => void loadDirectory()}
            disabled={directoryBusy || pairingBusy}
          >
            {directoryBusy ? <Spinner /> : null}
            {directoryBusy ? '正在读取…' : '刷新列表'}
          </Button>
        }
      >
        <div className="flex flex-col gap-3 px-4 py-3">
          <div className="min-w-0">
            <div className="text-sm">服务器上在线的电脑</div>
            <div className="text-footnote text-muted-foreground">
              只显示与当前自建服务器配对的电脑；列表来自服务器的在线目录。
            </div>
          </div>

          {directory === null ? (
            <p className="text-sm text-muted-foreground">正在读取服务器上的电脑…</p>
          ) : directory.error != null ? (
            <Notice tone="error">{directoryErrorCopy(directory.error.code)}</Notice>
          ) : directory.desktops.length === 0 ? (
            <p className="text-sm text-muted-foreground">
              服务器上没有在线的电脑。确认另一台电脑已经连上同一台自建服务器，再刷新。
            </p>
          ) : (
            <RadioGroup
              value={selectedRoom}
              onValueChange={setSelectedRoom}
              className="gap-1.5"
              aria-label="服务器上在线的电脑"
            >
              {directory.desktops.map((desktop) => {
                const active = desktop.room === selectedRoom
                return (
                  <label
                    key={desktop.room}
                    className={cn(
                      'flex cursor-pointer items-center justify-between gap-3 rounded-lg border px-3 py-2 text-sm',
                      active ? 'border-primary bg-primary/6' : 'border-border hover:bg-accent/50',
                    )}
                  >
                    <span className="flex min-w-0 items-center gap-2">
                      <RadioGroupItem value={desktop.room} />
                      <span className="truncate">{desktop.name}</span>
                    </span>
                    <span className="flex shrink-0 items-center gap-2 text-xs text-muted-foreground">
                      {platformName(desktop.platform)}
                      {active ? ' · 已选择' : ''}
                      {active ? <Check className="size-3.5 text-foreground" aria-hidden /> : null}
                    </span>
                  </label>
                )
              })}
            </RadioGroup>
          )}

          <div className="flex flex-wrap items-end gap-2">
            <Field className="w-44">
              <FieldLabel htmlFor="pairing-code" className="text-footnote font-normal text-muted-foreground">
                {chosen === null ? '先在列表里选一台电脑' : `${chosen.name} 上显示的配对码`}
              </FieldLabel>
              <Input
                id="pairing-code"
                className="font-mono tracking-wide"
                value={code}
                spellCheck={false}
                autoComplete="off"
                placeholder="K7QP-3M2X"
                onChange={(event) => setCode(event.target.value.toUpperCase())}
              />
            </Field>
            <Button
              size="sm"
              variant="outline"
              onClick={() => void pair()}
              disabled={pairingBusy || chosen === null || code.trim() === ''}
            >
              {pairingBusy ? <Spinner /> : null}
              {pairingBusy ? '正在配对…' : '配对'}
            </Button>
          </div>

          {notice === null ? null : <Notice tone="success">{notice}</Notice>}
          {error === null ? null : <Notice tone="error">{error}</Notice>}
        </div>
      </ListGroup>

      <ListGroup title="已配对的电脑" footer={REMOVE_NOTE}>
        {peersError !== null ? (
          <ListRow description={peersError} />
        ) : peers === null ? (
          <ListRow description="正在读取…" />
        ) : peers.length === 0 ? (
          <ListRow description="还没有配对。配对之后，这里的电脑就可以通过 Agent 互联接受任务。" />
        ) : (
          peers.map((peer) => (
            <ListRow
              key={peer.id}
              title={peer.name}
              description={peer.origin}
              trailing={
                <Button
                  size="sm"
                  variant="outline"
                  onClick={() => {
                    setRemoveError(null)
                    setPendingRemove(peer)
                  }}
                  disabled={removeBusy}
                >
                  {removing === peer.id ? <Spinner /> : null}
                  移除
                </Button>
              }
            />
          ))
        )}
      </ListGroup>

      <AlertDialog
        open={pendingRemove !== null}
        onOpenChange={(open) => {
          if (open || removeBusy) return
          setPendingRemove(null)
          setRemoveError(null)
        }}
      >
        <AlertDialogContent>
          <AlertDialogHeader>
            <AlertDialogTitle>移除「{pendingRemove?.name ?? ''}」？</AlertDialogTitle>
            <AlertDialogDescription>{REMOVE_NOTE}</AlertDialogDescription>
          </AlertDialogHeader>
          {removeError === null ? null : <Notice tone="error">{removeError}</Notice>}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={removeBusy}>取消</AlertDialogCancel>
            <AlertDialogAction
              variant="destructive"
              disabled={removeBusy}
              onClick={(event) => {
                event.preventDefault()
                void confirmRemove()
              }}
            >
              {removeBusy ? <Spinner /> : null}
              移除
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </>
  )
}

/** A server directory's platform, in the words this page uses. */
function platformName(platform: string): string {
  switch (platform) {
    case 'macos':
      return 'macOS'
    case 'windows':
      return 'Windows'
    case 'linux':
      return 'Linux'
    default:
      return '未知平台'
  }
}

/** Why the online list could not be read, said so it can be acted on. */
function directoryErrorCopy(code: string): string {
  switch (code) {
    case 'NO_SERVER':
      return '还没有填写自建服务器地址，先到「服务器」页设置。'
    case 'PIN_REQUIRED':
      return '这台服务器要求 PIN，先到「服务器」页填写。'
    case 'PIN_INVALID':
      return '服务器 PIN 不正确，到「服务器」页修改后重试。'
    case 'RATE_LIMITED':
      return 'PIN 错误次数过多，等 15 分钟再试。'
    case 'UNREACHABLE':
    case 'NETWORK':
      return '连不上自建服务器，检查网络、域名和证书。'
    case 'BAD_ANSWER':
      return '服务器返回的内容看不懂，确认这个地址确实是 DSH Mizar relay。'
    default:
      return '读取服务器上的电脑失败。'
  }
}

/** Why a pairing was refused, with the codes the host uses. */
function pairFailureCopy(failure: unknown): string {
  const text = failure instanceof Error ? failure.message : ''
  switch (text.split(':')[0]?.trim() ?? '') {
    case 'PAIRING_CODE_UNKNOWN':
      return '配对码不对，或者已经被用过了。请在对方电脑上换一个配对码。'
    case 'PAIRING_CODE_EXPIRED':
      return '配对码过期了。请在对方电脑上换一个。'
    case 'PAIRING_CODE_INVALID':
      return '这不是一个配对码，检查有没有多打字符。'
    case 'RATE_LIMITED':
      return '尝试次数过多，等一分钟再试。'
    case 'HOST_OFFLINE':
      return '对方电脑现在没有连到这台服务器。'
    case 'UNREACHABLE':
      return '连不上自建服务器，检查网络、域名和证书。'
    case 'NO_SERVER':
      return '还没有填写自建服务器地址，先到「服务器」页设置。'
    case 'NOT_SELF_HOSTED':
      return '当前不是自建服务器模式。'
    default:
      return failureMessage(failure, '配对没有成功')
  }
}
