import { Switch } from '@/components/ui/switch'
import { ListGroup, ListRow } from '@/components/mizar/list'
import { Notice } from '@/components/mizar/notice'
import { useShellSettings } from '@/lib/use-shell-settings'
import type { DesktopPlatform } from '@/platform'
import { shellSettingRows } from '@/shell'

/**
 * The three switches the shell owns.
 *
 * The words come from `shell.ts`: the Dock and the menu bar on macOS, the
 * taskbar and the notification area on Windows. Outside the desktop shell there
 * is nothing to read or write, and the footer says so.
 */
export function StartupTab({ platform }: { platform: DesktopPlatform }) {
  const shell = useShellSettings()
  return (
    <>
      <ListGroup
        footer={
          shell.available ? undefined : '这三个开关由桌面窗口负责（仅桌面窗口可用）。'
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
                disabled={!shell.available || shell.settings === null || shell.busy === row.field}
                onCheckedChange={(next) => shell.set(row.field, next)}
              />
            }
          />
        ))}
      </ListGroup>
      {shell.loading ? <p className="text-sm text-muted-foreground">正在读取…</p> : null}
      {shell.error === null ? null : <Notice tone="error">{shell.error}</Notice>}
    </>
  )
}
