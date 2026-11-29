import { ListGroup, ListRow } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { Switch } from '@/components/ui/switch'
import type { ShellSettingsState } from '@/lib/use-shell-settings'
import type { DesktopPlatform } from '@/platform'
import { shellSettingRows } from '@/shell'

/** How this computer behaves once it is closed and reopened. */
export function PreferenceStep({
  shell,
  platform,
}: {
  shell: ShellSettingsState
  platform: DesktopPlatform
}) {
  const unavailable = !shell.available
  return (
    <section>
      <h2 className="text-xl">这台电脑怎么启动</h2>
      <p className="mt-2 text-sm text-muted-foreground">
        默认只显示{platform === 'macos' ? '程序坞' : '任务栏'}图标，另外两项是关的；
        随时可以在「设置 → 启动与窗口」里改，改动立即生效。
      </p>
      <div className="mt-4">
        <ListGroup
          footer={
            unavailable
              ? '这三个开关由桌面窗口负责（仅桌面窗口可用）。'
              : shell.loading
                ? '正在读取…'
                : undefined
          }
        >
          {shellSettingRows(platform).map((row) => (
            <ListRow
              key={row.field}
              title={row.title}
              description={row.detail}
              trailing={
                <Switch
                  aria-label={row.title}
                  checked={shell.settings?.[row.field] ?? false}
                  disabled={unavailable || shell.settings === null || shell.busy === row.field}
                  onCheckedChange={(next) => shell.set(row.field, next)}
                />
              }
            />
          ))}
        </ListGroup>
        {shell.error === null ? null : (
          <div className="mt-3">
            <Notice tone="error">{shell.error}</Notice>
          </div>
        )}
      </div>
    </section>
  )
}
