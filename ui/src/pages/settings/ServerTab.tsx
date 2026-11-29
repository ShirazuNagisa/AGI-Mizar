import { useEffect, useState } from 'react'
import { CircleCheck } from 'lucide-react'
import { toast } from 'sonner'
import type { ServerMode, ServerProbeResult, ServerView } from '@/api'
import { Button } from '@/components/ui/button'
import { Field, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Spinner } from '@/components/ui/spinner'
import { ChoiceCard } from '@/components/mizar/choice-card'
import { ListGroup, ListRow, ListValue } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { kernel } from '@/lib/kernel'
import { probeFailureCopy, probeSuccessCopy } from '@/lib/server'
import { failureMessage } from '@/lib/utils'
import { announce } from '@/lib/window-bus'

/**
 * Which relay this install talks to, and the check that makes a self-hosted one
 * trustworthy.
 *
 * The current choice is drawn first, because the common visit is "which server
 * am I on?" rather than "change it". Saving says what will happen to the tunnel
 * and to the remote agent: switching servers is a reconnect, and a phone or peer
 * that paired on the old origin may have to pair again.
 */
export function ServerTab({
  server,
  onChanged,
}: {
  server: ServerView
  onChanged: () => Promise<void>
}) {
  const [mode, setMode] = useState<ServerMode>(server.mode)
  const [origin, setOrigin] = useState(server.origin)
  const [pin, setPin] = useState('')
  const [probing, setProbing] = useState(false)
  const [probe, setProbe] = useState<ServerProbeResult | null>(null)
  const [probeError, setProbeError] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)

  // A saved choice refreshes the snapshot; the form follows it without losing
  // the unsaved PIN field (which the snapshot never carries).
  useEffect(() => {
    setMode(server.mode)
    setOrigin(server.origin)
  }, [server.mode, server.origin])

  const selfHosted = mode === 'selfHosted'
  const dirty = mode !== server.mode || origin.trim() !== server.origin || pin !== ''
  const switching = dirty && (mode !== server.mode || origin.trim() !== server.origin)
  const verified = !selfHosted || probe?.ok === true

  function forgetCheck() {
    setProbe(null)
    setProbeError(null)
    setError(null)
  }

  function chooseMode(next: ServerMode) {
    setMode(next)
    forgetCheck()
  }

  function changeOrigin(next: string) {
    setOrigin(next)
    forgetCheck()
  }

  async function verify() {
    setProbing(true)
    setProbe(null)
    setProbeError(null)
    setError(null)
    try {
      const result = await kernel.send<ServerProbeResult>({
        op: 'server_probe',
        origin,
        pin: pin.trim(),
      })
      setProbe(result)
    } catch (failure) {
      setProbeError(failureMessage(failure, '验证失败'))
    } finally {
      setProbing(false)
    }
  }

  async function save() {
    setSaving(true)
    setError(null)
    try {
      await kernel.send({
        op: 'set_server_prefs',
        mode,
        origin,
        // An empty field means "the PIN did not change"; the kernel keeps the
        // stored one.
        ...(pin.trim() === '' ? {} : { pin: pin.trim() }),
      })
      setPin('')
      setProbe(null)
      toast.success('已保存。正在重新连接服务器；Agent 互联与手机可能需要重新配对。')
      announce({ type: 'server' })
      await onChanged()
    } catch (failure) {
      setError(failureMessage(failure, '没有保存服务器设置'))
    } finally {
      setSaving(false)
    }
  }

  const current =
    server.mode === 'selfHosted'
      ? `自建 · ${server.origin === '' ? '未填写域名' : server.origin}`
      : '官方'

  return (
    <>
      <ListGroup>
        <ListRow
          title="当前服务器"
          trailing={<ListValue>{current}</ListValue>}
        />
      </ListGroup>

      <div className="grid grid-cols-2 gap-3">
        <ChoiceCard
          title="官方服务器"
          detail="dshmizar-1.shirazu-nagisa.com"
          hint="账户、订阅与匿名数据共享"
          selected={mode === 'official'}
          onClick={() => chooseMode('official')}
        />
        <ChoiceCard
          title="自建服务器"
          detail="你自己的 relay"
          hint="无需账户"
          selected={selfHosted}
          onClick={() => chooseMode('selfHosted')}
        />
      </div>

      {selfHosted ? (
        <div className="flex flex-col gap-4">
          <Field>
            <FieldLabel htmlFor="settings-server-origin">服务器域名</FieldLabel>
            <Input
              id="settings-server-origin"
              value={origin}
              onChange={(event) => changeOrigin(event.target.value)}
              placeholder="relay.example.com"
              autoCapitalize="off"
              autoComplete="off"
              spellCheck={false}
              className="font-mono"
            />
          </Field>
          <Field>
            <FieldLabel htmlFor="settings-server-pin">服务器 PIN</FieldLabel>
            <Input
              id="settings-server-pin"
              type="password"
              value={pin}
              onChange={(event) => {
                setPin(event.target.value)
                forgetCheck()
              }}
              autoComplete="off"
              placeholder={server.hasPin ? '已保存 PIN，留空保持不变' : '服务器没有 PIN 可以留空'}
              className="font-mono tracking-wider"
            />
          </Field>
          <div className="flex items-center justify-between gap-4">
            <Button
              size="sm"
              variant="outline"
              onClick={() => void verify()}
              disabled={probing || origin.trim() === ''}
            >
              {probing ? <Spinner /> : null}
              验证连通性
            </Button>
            <div className="min-w-0 text-right text-sm leading-5">
              {probing ? (
                <span className="flex items-center justify-end gap-1.5 text-muted-foreground">
                  <Spinner className="size-3" />
                  正在验证…
                </span>
              ) : probeError !== null ? (
                <Notice tone="error">{probeError}</Notice>
              ) : probe === null ? (
                <span className="text-muted-foreground">修改域名或 PIN 后需要重新验证</span>
              ) : probe.ok ? (
                <span className="flex items-center justify-end gap-1.5 text-foreground">
                  <CircleCheck className="size-3.5 shrink-0 text-success" aria-hidden />
                  {probeSuccessCopy(probe)}
                </span>
              ) : (
                <Notice tone="error">{probeFailureCopy(probe)}</Notice>
              )}
            </div>
          </div>
        </div>
      ) : null}

      <div className="flex items-start justify-between gap-4">
        <p className="text-sm leading-5 text-muted-foreground">
          {switching
            ? '切换服务器会重新连接，Agent 互联与手机可能需要重新配对。'
            : selfHosted
              ? '自建服务器：无需登录，不启用账户、订阅和匿名数据共享。'
              : '官方服务器：账户、订阅和匿名数据共享按现有方式工作。'}
        </p>
        <Button
          className="shrink-0"
          onClick={() => void save()}
          disabled={!dirty || saving || (selfHosted && !verified)}
        >
          {saving ? <Spinner /> : null}
          保存并切换
        </Button>
      </div>

      {error === null ? null : <Notice tone="error">{error}</Notice>}
    </>
  )
}
