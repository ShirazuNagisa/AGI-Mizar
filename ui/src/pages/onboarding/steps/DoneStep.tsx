import type { AccountUser, EngineId, EngineStatus, ModelState, ServerView } from '@/api'
import { ListGroup, ListRow, ListValue } from '@/components/mizar/list'
import type { ShellSettingsState } from '@/lib/use-shell-settings'
import type { DesktopPlatform } from '@/platform'
import { AGENTS } from '@/navigation'

/** What is in place, so the window does not leave the guide quietly wrong. */
export function DoneStep({
  account,
  server,
  engines,
  selected,
  model,
  shell,
  platform,
  sharing,
}: {
  account: AccountUser | null
  /** The relay the guide just kept or chose. */
  server: ServerView
  engines: EngineStatus[]
  selected: Set<EngineId>
  model: ModelState | null
  shell: ShellSettingsState
  platform: DesktopPlatform
  sharing: boolean
}) {
  const selfHosted = server.mode === 'selfHosted'
  const serverText = selfHosted
    ? `自建 · ${server.origin === '' ? '未填写域名' : server.origin}`
    : '官方'

  const configured = AGENTS.filter(
    ({ engine }) =>
      selected.has(engine) || engines.find((candidate) => candidate.engine === engine)?.configured === true,
  )
  const active = model?.active ?? null

  const preferences: string[] = []
  if (shell.settings !== null) {
    if (shell.settings.launch_at_login) preferences.push('开机静默启动')
    if (shell.settings.show_dock_icon) {
      preferences.push(platform === 'macos' ? '程序坞图标' : '任务栏图标')
    }
    if (shell.settings.tray_menu_only) preferences.push('托盘只开快捷菜单')
  }

  const preferenceText =
    shell.settings === null
      ? shell.available
        ? '读取中…'
        : '仅桌面窗口可改'
      : preferences.length === 0
        ? '全部关闭'
        : preferences.join('、')

  return (
    <section>
      <h2 className="text-xl">都准备好了</h2>
      <p className="mt-2 text-sm text-muted-foreground">下面这些已经就绪；没准备好的，进主页后也能补。</p>
      <div className="mt-4">
        <ListGroup>
          <DoneRow label="服务器" value={serverText} />
          <DoneRow label="登录账户" value={selfHosted ? '自建服务器：无需登录' : (account?.username ?? '未登录')} />
          <DoneRow
            label="Agent"
            value={configured.length === 0 ? '未选择' : configured.map(({ name }) => name).join('、')}
          />
          <DoneRow label="模型" value={active === null ? '未下载' : `Mizarllm ${active.version}`} />
          <DoneRow label="偏好" value={preferenceText} />
          <DoneRow label="工具箱" value="进入应用后在左侧栏配置" />
          {selfHosted ? null : <DoneRow label="会话数据" value={sharing ? '匿名共享中' : '仅保留在本机'} />}
        </ListGroup>
      </div>
    </section>
  )
}

function DoneRow({ label, value }: { label: string; value: string }) {
  return (
    <ListRow
      title={<span className="text-muted-foreground">{label}</span>}
      trailing={<ListValue>{value}</ListValue>}
    />
  )
}
