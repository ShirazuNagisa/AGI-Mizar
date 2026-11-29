import { useState, type ReactNode } from 'react'
import { AnimatePresence, motion } from 'motion/react'
import type {
  AccountUser,
  DatasetState,
  EngineId,
  EngineStatus,
  Kernel,
  ModelState,
  ServerPrefs,
  ServerProbeResult,
  ServerView,
} from '@/api'
import { Notice } from '@/components/mizar/notice'
import { WindowControls } from '@/components/WindowControls'
import { WindowResizeHandles } from '@/components/WindowResizeHandles'
import { Button } from '@/components/ui/button'
import { Card } from '@/components/ui/card'
import { ScrollArea } from '@/components/ui/scroll-area'
import { Spinner } from '@/components/ui/spinner'
import { useShellSettings } from '@/lib/use-shell-settings'
import { EASE_OUT_QUICK, SPRING_SNAPPY } from '@/lib/motion'
import { failureMessage } from '@/lib/utils'
import { AGENTS } from '@/navigation'
import type { DesktopPlatform } from '@/platform'
import { AgentStep } from './steps/AgentStep'
import { DoneStep } from './steps/DoneStep'
import { LoginStep } from './steps/LoginStep'
import { ModelStep } from './steps/ModelStep'
import { PreferenceStep } from './steps/PreferenceStep'
import { ServerStep } from './steps/ServerStep'
import { SharingStep } from './steps/SharingStep'
import { ToolboxStep } from './steps/ToolboxStep'
import { WelcomeStep } from './steps/WelcomeStep'

/** Every step the guide can draw, in the order it walks them. */
const STEP_ORDER = [
  'welcome',
  'server',
  'login',
  'choose',
  'model',
  'toolbox',
  'preferences',
  'sharing',
  'finish',
] as const

type StepId = (typeof STEP_ORDER)[number]

/** The titles, keyed by step so a hidden step cannot shift the others' names. */
const STEP_TITLES: Record<StepId, string> = {
  welcome: '欢迎',
  server: '服务器',
  login: '登录',
  choose: '选择 Agent',
  model: '下载模型',
  toolbox: '工具箱',
  preferences: '偏好',
  sharing: '共享会话数据',
  finish: '完成',
}

/**
 * The steps a self-hosted install does not walk.
 *
 * No account service means no sign-in, and no dataset endpoint means the sharing
 * question has no recipient. Everything else — agents, model, remote policy,
 * startup — is local and stays.
 */
const SELF_HOSTED_HIDDEN: readonly StepId[] = ['login', 'sharing']

const stepMotion = {
  enter: (direction: number) => ({ opacity: 0, x: direction * 16 }),
  center: { opacity: 1, x: 0 },
  exit: (direction: number) => ({ opacity: 0, x: direction * -16 }),
}

/**
 * The first-run guide: a server question, then everything local and, on the
 * official server, the account.
 *
 * The list of steps is not fixed: a self-hosted install skips 登录 and 共享会话数据
 * because its relay runs neither service. Progress and the footer's next/back
 * buttons walk the visible list, so "第 3 步 / 共 7 步" counts what this person
 * will actually see.
 *
 * The official flow is unchanged: the account is what makes the phone side work,
 * so on that path the login step will not let the window past without one.
 *
 * State lives where it is used: the server choice and the verification are this
 * component's (the guide is the only place that asks before saving), the account
 * comes down from the window, the engines from the snapshot, a download's
 * progress from the kernel's events, and the three shell switches from IPC.
 */
export function Onboarding({
  kernel,
  account,
  serverConnected,
  serverInfo,
  engines,
  model,
  dataset,
  platform,
  accountBusy,
  accountError,
  onLogin,
  onGithubStart,
  onGithubExchange,
  onAppleStart,
  onAppleExchange,
  onRefreshState,
  onFinished,
}: {
  kernel: Kernel
  account: AccountUser | null
  serverConnected: boolean
  /** The stored relay choice, which this guide may change on its server step. */
  serverInfo: ServerView
  engines: EngineStatus[]
  model: ModelState | null
  /** The operator's current answer about anonymous session sharing. */
  dataset: DatasetState
  /** Which desktop the words and the window chrome belong to. */
  platform: DesktopPlatform
  accountBusy: boolean
  accountError: string | null
  onLogin: (identifier: string, password: string) => Promise<void>
  onGithubStart: () => Promise<void>
  onGithubExchange: (handoff: string) => Promise<void>
  onAppleStart: () => Promise<void>
  onAppleExchange: (handoff: string) => Promise<void>
  onRefreshState: () => Promise<void>
  /** Called after the kernel has been told the guide is done. */
  onFinished: () => Promise<void>
}) {
  const [step, setStep] = useState<StepId>('welcome')
  const [direction, setDirection] = useState(1)
  const [server, setServer] = useState<ServerPrefs>(() => ({
    mode: serverInfo.mode,
    origin: serverInfo.origin,
    pin: '',
  }))
  const [probe, setProbe] = useState<ServerProbeResult | null>(null)
  const [probing, setProbing] = useState(false)
  const [probeError, setProbeError] = useState<string | null>(null)
  // Which origin+PIN pair a successful check was made with. Editing either field
  // changes the key, so a stale "verified" cannot let a different server through.
  const [verifiedFor, setVerifiedFor] = useState<string | null>(null)
  const [selected, setSelected] = useState<Set<EngineId>>(
    () => new Set(engines.filter((engine) => engine.configured).map((engine) => engine.engine)),
  )
  const [share, setShare] = useState(() => (dataset.policyVersion > 0 ? dataset.enabled : true))
  const [busy, setBusy] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const shell = useShellSettings()

  function toggle(engine: EngineId) {
    setSelected((current) => {
      const next = new Set(current)
      if (next.has(engine)) next.delete(engine)
      else next.add(engine)
      return next
    })
  }

  // What this person actually walks. A hidden step can never be the current one:
  // the mode changes on the server step, before either hidden step is reachable.
  const visible = STEP_ORDER.filter((id) =>
    server.mode === 'selfHosted' ? !SELF_HOSTED_HIDDEN.includes(id) : true,
  )
  const place = Math.max(visible.indexOf(step), 0)

  function neighbours(from: StepId) {
    const at = Math.max(visible.indexOf(from), 0)
    return {
      next: visible[Math.min(at + 1, visible.length - 1)] ?? 'finish',
      previous: visible[Math.max(at - 1, 0)] ?? 'welcome',
    }
  }

  const verificationKey = `${server.mode}|${server.origin.trim()}|${server.pin.trim()}`
  const serverVerified = server.mode === 'official' || verifiedFor === verificationKey

  function chooseMode(mode: ServerPrefs['mode']) {
    setServer((current) => ({ ...current, mode }))
    forgetVerification()
  }

  function changeOrigin(origin: string) {
    setServer((current) => ({ ...current, origin }))
    forgetVerification()
  }

  function changePin(pin: string) {
    setServer((current) => ({ ...current, pin }))
    forgetVerification()
  }

  function forgetVerification() {
    setProbe(null)
    setProbeError(null)
    setVerifiedFor(null)
  }

  async function verify() {
    setProbing(true)
    forgetVerification()
    try {
      const result = await kernel.send<ServerProbeResult>({
        op: 'server_probe',
        origin: server.origin,
        pin: server.pin.trim(),
      })
      setProbe(result)
      setVerifiedFor(result.ok ? verificationKey : null)
    } catch (failure) {
      setProbeError(failureMessage(failure, '验证失败'))
    } finally {
      setProbing(false)
    }
  }

  function back() {
    setError(null)
    setDirection(-1)
    setStep(neighbours(step).previous)
  }

  function forward() {
    setError(null)
    setDirection(1)
    void moveForward()
  }

  async function moveForward() {
    if (step === 'server') {
      setBusy(true)
      try {
        await kernel.send({
          op: 'set_server_prefs',
          mode: server.mode,
          origin: server.origin,
          // An untouched PIN field must not erase the stored one; a typed value
          // is the new PIN. Clearing it happens by switching servers and typing
          // a new one, which is the only case where an empty field is meaningful.
          ...(server.pin.trim() === '' ? {} : { pin: server.pin.trim() }),
        })
        // The tunnel is rebuilt by the kernel; the snapshot carries the new
        // server view the rest of the guide and the window draw from.
        await onRefreshState().catch(() => undefined)
        setStep(neighbours('server').next)
      } catch (failure) {
        setError(failureMessage(failure, '没有记住服务器设置'))
      } finally {
        setBusy(false)
      }
      return
    }
    if (step === 'choose') {
      setBusy(true)
      try {
        for (const { engine } of AGENTS) {
          if (!selected.has(engine)) continue
          const status = engines.find((candidate) => candidate.engine === engine)
          if (status?.available !== true) continue
          await kernel.send({ op: 'engine_configure', engine, enabled: true })
        }
        // A failed reread is not a reason to hold the guide: the window polls,
        // and the settings it just wrote are already on disk.
        await onRefreshState().catch(() => undefined)
        setStep(neighbours('choose').next)
      } catch (failure) {
        setError(failureMessage(failure, '没有记住所选的 Agent'))
      } finally {
        setBusy(false)
      }
      return
    }
    if (step === 'sharing') {
      setBusy(true)
      try {
        await kernel.send({ op: 'dataset_share', enabled: share })
        setStep(neighbours('sharing').next)
      } catch (failure) {
        setError(failureMessage(failure, '没有记住共享选择'))
      } finally {
        setBusy(false)
      }
      return
    }
    if (step === 'finish') {
      setBusy(true)
      try {
        await kernel.send({ op: 'onboarding_complete' })
        await onFinished()
      } catch (failure) {
        setError(failureMessage(failure, '没有完成引导'))
      } finally {
        setBusy(false)
      }
      return
    }
    setStep(neighbours(step).next)
  }

  const anyAvailable = engines.some((candidate) => candidate.available)
  const canAdvance =
    step === 'server'
      ? serverVerified
      : step === 'login'
        ? account !== null
        : step === 'choose'
          ? selected.size > 0 || !anyAvailable
          : true

  let body: ReactNode = null
  if (step === 'welcome') body = <WelcomeStep />
  else if (step === 'server') {
    body = (
      <ServerStep
        mode={server.mode}
        origin={server.origin}
        pin={server.pin}
        hasPin={serverInfo.hasPin}
        probing={probing}
        probe={probe}
        probeError={probeError}
        onMode={chooseMode}
        onOrigin={changeOrigin}
        onPin={changePin}
        onVerify={() => void verify()}
      />
    )
  } else if (step === 'login') {
    body = (
      <LoginStep
        kernel={kernel}
        account={account}
        serverConnected={serverConnected}
        busy={accountBusy}
        error={accountError}
        onLogin={onLogin}
        onGithubStart={onGithubStart}
        onGithubExchange={onGithubExchange}
        onAppleStart={onAppleStart}
        onAppleExchange={onAppleExchange}
      />
    )
  } else if (step === 'choose') {
    body = (
      <AgentStep
        kernel={kernel}
        engines={engines}
        selected={selected}
        onToggle={toggle}
        onRefreshState={onRefreshState}
      />
    )
  } else if (step === 'model') {
    body = (
      <ModelStep
        kernel={kernel}
        model={model}
        onLater={() => {
          setError(null)
          setDirection(1)
          setStep(neighbours('model').next)
        }}
      />
    )
  } else if (step === 'toolbox') body = <ToolboxStep platform={platform} />
  else if (step === 'preferences') body = <PreferenceStep shell={shell} platform={platform} />
  else if (step === 'sharing') body = <SharingStep kernel={kernel} share={share} onChange={setShare} />
  else if (step === 'finish') {
    body = (
      <DoneStep
        account={account}
        server={serverInfo}
        engines={engines}
        selected={selected}
        model={model}
        shell={shell}
        platform={platform}
        sharing={share}
      />
    )
  }

  const gateHint =
    step === 'server' && server.mode === 'selfHosted' && !serverVerified
      ? '验证连通性后才能继续'
      : step === 'login' && account === null
        ? '登录后才能继续'
        : step === 'choose' && selected.size === 0
          ? '至少选一个 Agent'
          : null

  return (
    <div className="flex h-full flex-col bg-background">
      {/* The window draws its own chrome on macOS and Windows: this first row
          is the drag strip. macOS overlays its traffic lights here; Windows
          paints its window buttons in the top-right corner instead. Linux
          keeps its title bar. */}
      {platform === 'macos' || platform === 'windows' ? (
        <div data-tauri-drag-region className="h-(--header-h) shrink-0" />
      ) : (
        <div className="h-2 shrink-0" />
      )}
      <WindowControls />
      <WindowResizeHandles />
      <ScrollArea className="min-h-0 flex-1">
        <div className="mx-auto flex w-full max-w-[560px] flex-col px-6 pb-8">
          <div className="flex gap-1.5" aria-hidden>
            {visible.map((id, index) => (
              <span key={id} className="h-1 flex-1 overflow-hidden rounded-full bg-muted">
                {index <= place ? (
                  <motion.div
                    className="h-full bg-primary"
                    initial={{ width: 0 }}
                    animate={{ width: '100%' }}
                    transition={SPRING_SNAPPY}
                  />
                ) : null}
              </span>
            ))}
          </div>
          <p className="mt-2 text-xs text-muted-foreground">
            第 {place + 1} 步 / 共 {visible.length} 步 · {STEP_TITLES[step] ?? ''}
          </p>

          <Card className="mt-6 gap-0 p-6">
            <AnimatePresence mode="popLayout" initial={false} custom={direction}>
              <motion.div
                key={step}
                custom={direction}
                variants={stepMotion}
                initial="enter"
                animate="center"
                exit="exit"
                transition={{ duration: 0.22, ease: EASE_OUT_QUICK }}
              >
                {body}
              </motion.div>
            </AnimatePresence>
          </Card>

          {error === null ? null : (
            <div className="mt-4">
              <Notice tone="error">{error}</Notice>
            </div>
          )}

          <footer className="mt-6 flex items-center gap-3">
            <Button variant="ghost" onClick={back} disabled={step === 'welcome' || busy}>
              上一步
            </Button>
            <p className="flex-1 text-footnote text-muted-foreground">{gateHint}</p>
            <Button size="lg" onClick={forward} disabled={!canAdvance || busy}>
              {busy ? <Spinner /> : null}
              {step === 'finish' ? '开始使用' : '下一步'}
            </Button>
          </footer>
        </div>
      </ScrollArea>
    </div>
  )
}
