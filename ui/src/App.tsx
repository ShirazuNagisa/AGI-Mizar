import { useCallback, useEffect, useRef, useState } from 'react'
import {
  Kernel,
  type AccountUser,
  type ApiEvent,
  type DshPluginView,
  type EngineId,
  type ServerView,
  type StateSnapshot,
  type ToolDependencyReport,
  type ToolView,
  type UsageOverview,
} from './api'
import { agentTab, type Page } from './navigation'
import { applyPlatform, platformOf, isWindows } from './platform'
import { applyTheme, hasRetiredTheme, onSystemThemeChange, storeTheme, storedTheme, type ThemePreference } from './theme'
import { Sidebar } from './components/Sidebar'
import { HomePage } from './components/HomePage'
import { AgentPage } from './components/AgentPage'
import { DshPluginUpdateDialog } from './components/DshPluginUpdateDialog'
import { LoginPage } from './components/LoginPage'
import { Onboarding } from './components/Onboarding'
import { SettingsPage } from './components/SettingsPage'
import { ToolboxPage } from './components/ToolboxPage'
import { ToolSettingsPage } from './components/ToolSettingsPage'
import { TrayPanel } from './components/TrayPanel'
import { WindowControls } from './components/WindowControls'
import { WindowResizeHandles } from './components/WindowResizeHandles'

const kernel = new Kernel()

/** How often the dashboard rereads the logs while it is open. */
const USAGE_INTERVAL_MS = 60_000

export function App() {
  const [snapshot, setSnapshot] = useState<StateSnapshot | null>(null)
  const [page, setPage] = useState<Page>({ kind: 'home' })
  const [usage, setUsage] = useState<UsageOverview | null>(null)
  const [usageLoading, setUsageLoading] = useState(true)
  const [usageError, setUsageError] = useState<string | null>(null)
  const [theme, setTheme] = useState<ThemePreference>(() => storedTheme())
  // What is painted right now, so the first render does not animate and a real
  // change does.
  const painted = useRef<ThemePreference | null>(null)
  const retiredOnce = useRef(false)
  const [account, setAccount] = useState<AccountUser | null>(null)
  const [accountBusy, setAccountBusy] = useState(false)
  const [accountError, setAccountError] = useState<string | null>(null)
  const [banner, setBanner] = useState<string | null>(null)
  // The tool whose switch is in flight, so its row can show a busy state and
  // the rest of the toolbox keeps working.
  const [toolBusy, setToolBusy] = useState<string | null>(null)
  // What turning each tool on repaired (or still needs). Keyed by tool id so a
  // row can explain itself right where the switch was flipped.
  const [toolReports, setToolReports] = useState<Record<string, ToolDependencyReport>>({})
  const [serverConnected, setServerConnected] = useState(false)
  // The origin the tunnel is actually on. It comes from the kernel rather than
  // from the stored preference: a failed dial still leaves the preference in
  // place, and the status row should name what is running, not what was chosen.
  const [relayUrl, setRelayUrl] = useState<string | null>(null)
  const [onlineDesktops, setOnlineDesktops] = useState<Set<string>>(new Set())
  // The DSH plugin update popup. The release it was dismissed for is kept in a
  // ref, not state: forgetting it on the next snapshot poll would reopen the
  // dialog every five seconds.
  const [pluginPrompt, setPluginPrompt] = useState<DshPluginView | null>(null)
  const pluginDismissed = useRef<string | null>(null)

  // The window's appearance is a class; following the system means listening for
  // macOS changing its mind while this window stays open.
  useEffect(() => {
    if (!retiredOnce.current && hasRetiredTheme()) {
      retiredOnce.current = true
      storeTheme('dark')
      void kernel.send({ op: 'set_theme', theme: 'dark' }).catch(() => {})
      if (theme !== 'dark') {
        setTheme('dark')
        return
      }
    }
    const animate = painted.current !== null && painted.current !== theme
    painted.current = theme
    applyTheme(theme, { animate })
    storeTheme(theme)
    if (theme !== 'system') return
    // The system changing under the window is not a choice being made here, so
    // it is not animated: the desktop around the window changes instantly too.
    return onSystemThemeChange(() => applyTheme(theme))
  }, [theme])

  // The tray cannot navigate a React page from outside the window, so it asks:
  // it shows the window and dispatches this event.
  useEffect(() => {
    const onNavigate = (event: Event) => {
      const detail = (event as CustomEvent<string>).detail
      if (detail === 'settings') setPage({ kind: 'settings' })
      if (detail === 'home') setPage({ kind: 'home' })
    }
    window.addEventListener('mizar:navigate', onNavigate)
    return () => window.removeEventListener('mizar:navigate', onNavigate)
  }, [])

  const refreshAccount = useCallback(async () => {
    try {
      const answer = await kernel.send<{ user: AccountUser | null } | null>({ op: 'account' })
      setAccount(answer?.user ?? null)
      setAccountError(null)
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '账户读取失败')
    }
  }, [])

  useEffect(() => {
    void refreshAccount()
  }, [refreshAccount])

  // Which computers of the account are reachable right now. Read when the
  // settings page is opened, and every half minute while it is on screen.
  useEffect(() => {
    if (page.kind !== 'settings' || account === null) {
      setOnlineDesktops(new Set())
      return
    }
    const read = () => {
      void kernel
        .send<{ desktops: { deviceId: string; online: boolean }[] }>({ op: 'account_desktops' })
        .then((answer) =>
          setOnlineDesktops(
            new Set(answer.desktops.filter((desk) => desk.online).map((desk) => desk.deviceId)),
          ),
        )
        .catch(() => setOnlineDesktops(new Set()))
    }
    read()
    const timer = window.setInterval(read, 30_000)
    return () => window.clearInterval(timer)
  }, [page.kind, account])

  // The tunnel comes and goes without the window asking; reading it on a slow
  // timer is enough for a status light.
  const readRelayStatus = useCallback(async () => {
    try {
      const answer = await kernel.send<{ connected: boolean; url?: string | null }>({
        op: 'relay_status',
      })
      setServerConnected(answer.connected)
      setRelayUrl(answer.url ?? null)
    } catch {
      setServerConnected(false)
      setRelayUrl(null)
    }
  }, [])

  useEffect(() => {
    void readRelayStatus()
    const timer = window.setInterval(() => void readRelayStatus(), 5_000)
    return () => window.clearInterval(timer)
  }, [readRelayStatus])

  useEffect(() => {
    let cancelled = false
    void kernel
      .state()
      .then((next) => {
        if (cancelled) return
        // The URL already carried the platform for the first paint; this keeps
        // `<html data-platform>` honest if a browser page was opened without it.
        applyPlatform(next.platform)
        setSnapshot(next)
      })
      .catch((error: unknown) => {
        if (!cancelled) setBanner(error instanceof Error ? error.message : '内核没有应答')
      })
    return () => {
      cancelled = true
    }
  }, [])

  // The lamp is drawn from a snapshot, and the plugin attaches seconds after
  // the window opens. A status event covers most of that; this covers the case
  // where the event arrives before the subscription does.
  useEffect(() => {
    const read = () => {
      void kernel
        .state()
        .then((next) => {
          applyPlatform(next.platform)
          setSnapshot(next)
        })
        .catch(() => {})
    }
    // The first minute is when the engines are still finding their sessions;
    // after that, a slow poll is only there to catch a machine going to sleep.
    const fast = window.setInterval(read, 5_000)
    const slow = window.setInterval(read, 30_000)
    const settle = window.setTimeout(() => window.clearInterval(fast), 60_000)
    return () => {
      window.clearInterval(fast)
      window.clearInterval(slow)
      window.clearTimeout(settle)
    }
  }, [])

  useEffect(() => {
    return kernel.subscribe(
      (event: ApiEvent) => {
        switch (event.type) {
          case 'engine_status':
            setSnapshot((current) => {
              if (current === null) return current
              const engines = current.engines.filter(
                (entry) => entry.engine !== event.status.engine,
              )
              engines.push(event.status)
              return { ...current, engines }
            })
            return
          case 'model_progress':
            // A download moves faster than the poll; the event carries the bar.
            setSnapshot((current) =>
              current === null
                ? current
                : { ...current, model: { ...current.model, download: event.download } },
            )
            return
          case 'model_changed':
            setSnapshot((current) =>
              current === null ? current : { ...current, model: event.model },
            )
            return
          case 'onboarding_changed':
            setSnapshot((current) =>
              current === null ? current : { ...current, onboarding: { done: event.done } },
            )
            return
          case 'dsh_plugin_changed':
            setSnapshot((current) =>
              current === null ? current : { ...current, dshPlugin: event.plugin },
            )
            return
          default:
            return
        }
      },
      () => setBanner('与内核的连接已断开'),
    )
  }, [])

  // The background check lands a few seconds after launch and then every six
  // hours. Only a release newer than the one on disk opens the dialog, and only
  // for a person who is actually using DSH: a machine that has never configured
  // DSH gets the button on the agent page, not a popup at every launch.
  useEffect(() => {
    const plugin = snapshot?.dshPlugin
    if (!plugin || !plugin.updateAvailable || snapshot?.onboarding?.done === false) {
      // Do not close an open dialog here: after a successful update the event
      // arrives before the person has read the result, and the dialog owns its
      // own "done" state. It closes when they dismiss it.
      return
    }
    const dsh = snapshot?.engines.find((engine) => engine.engine === 'dsh')
    if (plugin.installed === null && dsh?.configured !== true) return
    if (pluginDismissed.current === (plugin.latest ?? '')) return
    setPluginPrompt((current) => current ?? plugin)
  }, [snapshot?.dshPlugin, snapshot?.engines, snapshot?.onboarding?.done])

  const dismissPluginPrompt = useCallback(() => {
    pluginDismissed.current = pluginPrompt?.latest ?? ''
    setPluginPrompt(null)
  }, [pluginPrompt])

  const pluginUpdated = useCallback((plugin: DshPluginView) => {
    setSnapshot((current) =>
      current === null ? current : { ...current, dshPlugin: plugin },
    )
  }, [])

  const refreshUsage = useCallback(async () => {
    setUsageLoading(true)
    try {
      const next = await kernel.send<UsageOverview>({ op: 'usage_overview' })
      setUsage(next)
      setUsageError(null)
    } catch (error) {
      setUsageError(error instanceof Error ? error.message : '统计读取失败')
    } finally {
      setUsageLoading(false)
    }
  }, [])

  // The dashboard is the first screen, so it asks before the engines have
  // finished listing their sessions and would otherwise show the first fold
  // only. When the counts change, ask again — debounced, because a listing of
  // three hundred sessions arrives one event at a time.
  const sessionCounts = (snapshot?.engines ?? [])
    .map((engine) => `${engine.engine}:${engine.sessions}`)
    .join(',')
  useEffect(() => {
    if (page.kind !== 'home') return
    const timer = window.setTimeout(() => void refreshUsage(), 1500)
    return () => window.clearTimeout(timer)
  }, [sessionCounts, page.kind, refreshUsage])

  // Read once on opening the dashboard, keep it current while it is on screen,
  // and take a fresh reading when the window comes back to the front.
  useEffect(() => {
    if (page.kind !== 'home') return
    void refreshUsage()
    const timer = window.setInterval(() => void refreshUsage(), USAGE_INTERVAL_MS)
    // The first fold takes a while on a host with hundreds of sessions; asking
    // every thirty seconds until it settles is what turns a partial folder into
    // the real number without a reload.
    const warmup = window.setInterval(() => void refreshUsage(), 30_000)
    const settle = window.setTimeout(() => window.clearInterval(warmup), 180_000)
    const onFocus = () => void refreshUsage()
    window.addEventListener('focus', onFocus)
    return () => {
      window.clearInterval(timer)
      window.clearInterval(warmup)
      window.clearTimeout(settle)
      window.removeEventListener('focus', onFocus)
    }
  }, [page.kind, refreshUsage])

  const refreshState = useCallback(async () => {
    const next = await kernel.state()
    applyPlatform(next.platform)
    setSnapshot(next)
  }, [])

  // A saved server choice rebuilds the tunnel in the kernel. The window rereads
  // the snapshot (the server view is in it) and the tunnel status, so the
  // sidebar's lamp and the settings page agree within one round trip.
  const serverChanged = useCallback(async () => {
    await refreshState()
    await readRelayStatus()
  }, [refreshState, readRelayStatus])

  const reconnect = useCallback(
    async (_engine: EngineId) => {
      // Until the engines expose a real reconnect, a fresh snapshot is the honest
      // thing this window can do: it re-asks the kernel what it can reach now.
      try {
        await refreshState()
        setBanner(null)
      } catch (error) {
        setBanner(error instanceof Error ? error.message : '内核没有应答')
      }
    },
    [refreshState],
  )

  // The guide is driven by the snapshot, so re-arming it is one command and one
  // reread: the window then shows the guide because `done` is false again.
  const rerunOnboarding = useCallback(async () => {
    await kernel.send({ op: 'onboarding_reset' })
    await refreshState()
    setPage({ kind: 'home' })
  }, [refreshState])

  const finishOnboarding = useCallback(async () => {
    await refreshState()
    setPage({ kind: 'home' })
  }, [refreshState])

  const chooseTheme = (next: ThemePreference) => {
    setTheme(next)
    // The kernel remembers it for the next launch; the local copy only smooths
    // over a reload of this same window.
    void kernel.send({ op: 'set_theme', theme: next }).catch(() => {})
  }

  const login = useCallback(
    async (identifier: string, password: string) => {
      setAccountBusy(true)
      setAccountError(null)
      try {
        const answer = await kernel.send<{ user: AccountUser }>({
          op: 'account_login',
          identifier,
          password,
        })
        setAccount(answer.user)
      } catch (error) {
        setAccountError(error instanceof Error ? error.message : '登录失败')
      } finally {
        setAccountBusy(false)
      }
    },
    [],
  )

  const githubStart = useCallback(async () => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ authorizeUrl: string; state: string }>({
        op: 'account_github_start',
      })
      await kernel.send({ op: 'open_external', url: answer.authorizeUrl })
      // The browser cannot call into this window, so the kernel waits on the
      // relay for the round-trip to finish and signs in by itself.
      const done = await kernel.send<{ user: AccountUser }>({
        op: 'account_github_await',
        state: answer.state,
      })
      setAccount(done.user)
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '无法打开 GitHub')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const githubExchange = useCallback(async (handoff: string) => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ user: AccountUser }>({
        op: 'account_github_exchange',
        handoff,
      })
      setAccount(answer.user)
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : 'GitHub 登录失败')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const appleStart = useCallback(async () => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ authorizeUrl: string; state: string }>({
        op: 'account_apple_start',
      })
      await kernel.send({ op: 'open_external', url: answer.authorizeUrl })
      const done = await kernel.send<{ user: AccountUser }>({
        op: 'account_apple_await',
        state: answer.state,
      })
      setAccount(done.user)
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '无法打开 Apple 登录')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const appleExchange = useCallback(async (handoff: string) => {
    setAccountBusy(true)
    setAccountError(null)
    try {
      const answer = await kernel.send<{ user: AccountUser }>({
        op: 'account_apple_exchange',
        handoff,
      })
      setAccount(answer.user)
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : 'Apple 登录失败')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  const logout = useCallback(async () => {
    setAccountBusy(true)
    try {
      await kernel.send({ op: 'account_logout' })
      setAccount(null)
    } catch (error) {
      setAccountError(error instanceof Error ? error.message : '退出失败')
    } finally {
      setAccountBusy(false)
    }
  }, [])

  // Removing a device has two sources of truth. An account device is removed
  // from the relay first, and that answer already carries the fresh account
  // object; a locally paired one only exists in this computer's roster. Either
  // way the kernel has dropped the token by the time the command answers, so one
  // snapshot reread is enough for the list.
  const removeDevice = useCallback(
    async (id: string, accountDevice: boolean) => {
      setAccountError(null)
      try {
        if (accountDevice) {
          const answer = await kernel.send<{ removed: boolean; user: AccountUser | null }>({
            op: 'account_device_remove',
            deviceId: id,
          })
          // Paint the row away with the answer, then let the shared account
          // state settle on the same reading.
          setAccount(answer.user)
          await refreshAccount()
        } else {
          await kernel.send({ op: 'device_forget', id })
        }
        await refreshState()
      } catch (error) {
        setAccountError(error instanceof Error ? error.message : '删除设备失败')
        throw error
      }
    },
    [refreshAccount, refreshState],
  )

  // The platform the shell reported, for the copy that differs between the two
  // desktops. The pre-render attribute already answered it; this is the answer
  // the kernel owns, and it updates if a browser page was opened without one.
  const platform = platformOf(snapshot?.platform)
  // A kernel older than this window has no `server` field; official is what it
  // would have been, so the fallback is not a guess about the user's choice.
  /** Flip one built-in tool and refresh the rows it came from. */
  const toggleTool = useCallback(
    async (tool: ToolView, enabled: boolean) => {
      if (toolBusy !== null) return
      setToolBusy(tool.id)
      setBanner(null)
      try {
        await kernel.send<ToolView[]>({ op: 'set_tool_enabled', tool: tool.id, enabled })
        if (enabled) {
          // Turning a tool on runs its dependency check and repairs what this
          // machine can repair; whatever is left is a permission only the
          // operator can grant, so it is reported right here.
          const report = await kernel.send<ToolDependencyReport>({
            op: 'tool_dependencies',
            tool: tool.id,
            fix: true,
          })
          setToolReports((current) => ({ ...current, [tool.id]: report }))
        } else {
          setToolReports((current) => {
            const next = { ...current }
            delete next[tool.id]
            return next
          })
        }
        setSnapshot(await kernel.state())
      } catch (error) {
        setBanner(error instanceof Error ? error.message : '没有切换这个工具')
      } finally {
        setToolBusy(null)
      }
    },
    [toolBusy, kernel],
  )

  /** Open the system pane that owns one specific permission. */
  const openPermissionPane = useCallback(
    async (tool: ToolView, item?: string) => {
      try {
        await kernel.send({ op: 'tool_permission_pane', tool: tool.id, item })
      } catch (error) {
        setBanner(error instanceof Error ? error.message : '打不开系统设置')
      }
    },
    [kernel],
  )

  /** Re-read a tool's dependencies after the operator returns from System Settings. */
  const recheckTool = useCallback(
    async (tool: ToolView) => {
      setToolBusy(tool.id)
      try {
        const report = await kernel.send<ToolDependencyReport>({
          op: 'tool_dependencies',
          tool: tool.id,
          fix: true,
        })
        setToolReports((current) => ({ ...current, [tool.id]: report }))
      } catch (error) {
        setBanner(error instanceof Error ? error.message : '重新检查失败')
      } finally {
        setToolBusy(null)
      }
    },
    [kernel],
  )

  const serverView: ServerView = snapshot?.server ?? {
    mode: 'official',
    origin: '',
    hasPin: false,
    pinRequired: null,
  }

  // The tray page is a window of its own, loading this same bundle. It draws
  // nothing but the three lists.
  if (new URLSearchParams(window.location.search).get('panel') === 'tray') {
    return <TrayPanel kernel={kernel} />
  }

  // The guide owns the whole window while it runs: no sidebar, no toolbar, and
  // no route around it — the snapshot says whether it is still owed.
  if (snapshot !== null && snapshot.onboarding?.done === false) {
    return (
      <Onboarding
        kernel={kernel}
        account={account}
        serverConnected={serverConnected}
        serverInfo={serverView}
        engines={snapshot.engines}
        model={snapshot.model ?? null}
        dataset={snapshot.dataset ?? { enabled: false, policyVersion: 0, since: null, excludedProjects: [] }}
        platform={platform}
        accountBusy={accountBusy}
        accountError={accountError}
        onLogin={login}
        onGithubStart={githubStart}
        onGithubExchange={githubExchange}
        onAppleStart={appleStart}
        onAppleExchange={appleExchange}
        onRefreshState={refreshState}
        onFinished={finishOnboarding}
      />
    )
  }

  return (
    <>
    <div className="flex h-full w-full overflow-hidden bg-background text-foreground">
      <WindowControls />
      <WindowResizeHandles />
      <Sidebar
        engines={snapshot?.engines ?? []}
        page={page}
        serverConnected={serverConnected}
        serverMode={serverView.mode}
        serverOrigin={relayUrl ?? (serverView.mode === 'selfHosted' ? serverView.origin : null)}
        onNavigate={setPage}
        onRerunOnboarding={rerunOnboarding}
      />

      <main className="flex min-w-0 flex-1 flex-col">
        {banner === null ? null : (
          // The banner spans the window, so on Windows it also runs under the
          // page-drawn caption. Reserving the same 144px as the toolbar keeps a
          // long error string out from behind the three buttons.
          <div
            className={`border-b border-primary bg-card px-6 py-1.5 text-[12px] text-muted-foreground${isWindows() ? ' pr-[144px]' : ''}`}
          >
            {banner}
          </div>
        )}
        {page.kind === 'home' ? (
          <HomePage overview={usage} loading={usageLoading} error={usageError} />
        ) : null}
        {page.kind === 'agent' ? (
          (() => {
            const tab = agentTab(page.tab)
            return (
              <AgentPage
                tab={tab}
                status={snapshot?.engines.find((entry) => entry.engine === tab.engine)}
                kernel={kernel}
                plugin={snapshot?.dshPlugin ?? null}
                sessions={snapshot?.sessions ?? []}
                onReconnect={reconnect}
              />
            )
          })()
        ) : null}
        {page.kind === 'login' ? (
          <LoginPage
            account={account}
            serverConnected={serverConnected}
            busy={accountBusy}
            error={accountError}
            onLogin={login}
            onLogout={logout}
            onGithubStart={githubStart}
            onGithubExchange={githubExchange}
            onAppleStart={appleStart}
            onAppleExchange={appleExchange}
          />
        ) : null}
        {page.kind === 'toolbox' ? (
          <ToolboxPage
            tools={snapshot?.tools ?? []}
            busy={toolBusy}
            reports={toolReports}
            onOpen={(tool) => setPage({ kind: 'tool', id: tool.id })}
            onToggle={(tool, enabled) => void toggleTool(tool, enabled)}
            onOpenPane={(tool, item) => void openPermissionPane(tool, item)}
            onRecheck={(tool) => void recheckTool(tool)}
          />
        ) : null}
        {page.kind === 'tool' ? (
          (() => {
            const tool = (snapshot?.tools ?? []).find((entry) => entry.id === page.id)
            if (tool === undefined) {
              // A stale link (the tool was removed from this build): send the
              // window back rather than drawing an empty page.
              return (
                <div className="flex h-full flex-1 items-center justify-center text-[12px] text-muted-foreground">
                  这个工具不在当前版本里。
                </div>
              )
            }
            return (
              <ToolSettingsPage
                tool={tool}
                kernel={kernel}
                selfHosted={serverView.mode === 'selfHosted'}
                busy={toolBusy === tool.id}
                onBack={() => setPage({ kind: 'toolbox' })}
                onToggle={(enabled) => void toggleTool(tool, enabled)}
              />
            )
          })()
        ) : null}
        {page.kind === 'settings' ? (
          <SettingsPage
            version={snapshot?.version ?? ''}
            platform={platform}
            account={account}
            onlineDesktops={onlineDesktops}
            devices={snapshot?.devices ?? []}
            running={(snapshot?.sessions ?? []).some((session) => session.running)}
            serverConnected={serverConnected}
            server={serverView}
            onServerChanged={serverChanged}
            onRemoveDevice={removeDevice}
            theme={theme}
            onThemeChange={chooseTheme}
            kernel={kernel}
            model={snapshot?.model ?? null}
            dataset={snapshot?.dataset ?? { enabled: false, policyVersion: 0, since: null, excludedProjects: [] }}
            accountBusy={accountBusy}
            accountError={accountError}
            onLogin={login}
            onLogout={logout}
            onGithubStart={githubStart}
            onGithubExchange={githubExchange}
            onAppleStart={appleStart}
            onAppleExchange={appleExchange}
          />
        ) : null}
      </main>
    </div>
    {pluginPrompt === null ? null : (
      <DshPluginUpdateDialog
        plugin={pluginPrompt}
        kernel={kernel}
        onDismiss={dismissPluginPrompt}
        onUpdated={pluginUpdated}
      />
    )}
    </>
  )
}
