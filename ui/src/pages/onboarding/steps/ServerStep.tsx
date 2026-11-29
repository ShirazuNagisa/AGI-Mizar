import { Check } from 'lucide-react'
import type { ServerPrefs, ServerProbeResult } from '@/api'
import { Notice } from '@/components/mizar/notice'
import { Button } from '@/components/ui/button'
import { Field, FieldDescription, FieldLabel } from '@/components/ui/field'
import { Input } from '@/components/ui/input'
import { Spinner } from '@/components/ui/spinner'
import { probeFailureCopy, probeSuccessCopy } from '@/lib/server'
import { ChoiceCard } from './ChoiceCard'

/**
 * The second question the guide asks: which relay, and — for a self-hosted one —
 * whether it can be reached.
 *
 * The official card is the default and needs no check. The self-hosted card
 * requires a passing connectivity check before the footer's 下一步 unlocks: a
 * saved origin that does not answer would leave the person with a tunnel that
 * never comes up and no explanation on the next screen.
 */
export function ServerStep({
  mode,
  origin,
  pin,
  hasPin,
  probing,
  probe,
  probeError,
  onMode,
  onOrigin,
  onPin,
  onVerify,
}: {
  mode: ServerPrefs['mode']
  origin: string
  pin: string
  hasPin: boolean
  probing: boolean
  probe: ServerProbeResult | null
  probeError: string | null
  onMode: (mode: ServerPrefs['mode']) => void
  onOrigin: (origin: string) => void
  onPin: (pin: string) => void
  onVerify: () => void
}) {
  return (
    <section>
      <h2 className="text-xl">连接服务器</h2>
      <p className="mt-2 text-sm text-muted-foreground">
        手机通过一台服务器找到这台电脑。用官方服务器不用设置；有自己的 relay 就选自建，填域名和 PIN。
      </p>

      <div className="mt-4 grid grid-cols-2 gap-3">
        <ChoiceCard
          title="官方服务器"
          detail={<span className="font-mono">dshmizar-1.shirazu-nagisa.com</span>}
          hint="需要登录账户"
          selected={mode === 'official'}
          onClick={() => onMode('official')}
        />
        <ChoiceCard
          title="自建服务器"
          detail="你自己的 relay"
          hint="无需账户"
          selected={mode === 'selfHosted'}
          onClick={() => onMode('selfHosted')}
        />
      </div>

      {mode === 'official' ? (
        <div className="mt-4 rounded-xl border bg-card px-4 py-3">
          <div className="text-sm">官方服务器</div>
          <p className="mt-0.5 text-sm text-muted-foreground">
            手机与这台电脑登录同一个账户后就能互相找到；下一步是登录。
          </p>
        </div>
      ) : (
        <div className="mt-4 rounded-xl border bg-card">
          <div className="flex flex-col gap-4 px-4 py-3">
            <Field>
              <FieldLabel htmlFor="onboarding-origin">服务器域名</FieldLabel>
              <Input
                id="onboarding-origin"
                value={origin}
                onChange={(event) => onOrigin(event.target.value)}
                placeholder="relay.example.com"
                autoCapitalize="off"
                autoComplete="off"
                spellCheck={false}
                className="font-mono"
              />
              <FieldDescription>只填域名或 https://域名；必须使用 https，不能带路径。</FieldDescription>
            </Field>
            <Field>
              <FieldLabel htmlFor="onboarding-pin">服务器 PIN</FieldLabel>
              <Input
                id="onboarding-pin"
                type="password"
                value={pin}
                onChange={(event) => onPin(event.target.value)}
                autoComplete="off"
                placeholder={hasPin ? '已保存 PIN，留空保持不变' : '服务器没有 PIN 可以留空'}
                className="font-mono tracking-wider"
              />
            </Field>
          </div>
          <div className="flex items-center justify-between gap-4 border-t px-4 py-2.5">
            <Button size="sm" variant="outline" onClick={onVerify} disabled={probing || origin.trim() === ''}>
              {probing ? <Spinner /> : null}
              验证连通性
            </Button>
            <ProbeStatus probing={probing} probe={probe} error={probeError} />
          </div>
          <p className="border-t px-4 py-2 text-sm text-muted-foreground">
            自建服务器：无需登录，也不会启用账户、订阅和匿名数据共享。
          </p>
        </div>
      )}
    </section>
  )
}

/** What the last connectivity check said, in this page's words. */
function ProbeStatus({
  probing,
  probe,
  error,
}: {
  probing: boolean
  probe: ServerProbeResult | null
  error: string | null
}) {
  if (probing) {
    return (
      <span className="flex items-center gap-1.5 text-sm text-muted-foreground">
        <Spinner className="size-3" />
        正在验证…
      </span>
    )
  }
  if (error !== null) return <Notice tone="error">{error}</Notice>
  if (probe === null) return <span className="text-right text-sm text-muted-foreground">先验证再继续</span>
  if (probe.ok) {
    return (
      <span className="flex items-start justify-end gap-1.5 text-right text-sm">
        <Check className="size-3.5 shrink-0" aria-hidden />
        <span>{probeSuccessCopy(probe)}</span>
      </span>
    )
  }
  return <Notice tone="error">{probeFailureCopy(probe)}</Notice>
}
