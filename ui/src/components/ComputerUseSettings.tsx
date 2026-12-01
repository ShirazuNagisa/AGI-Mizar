/** Computer Use preferences and the first-run setup wizard. */
import type { Kernel, ToolView } from '../api'
import { useComputerUseEnrollment } from '../lib/computer-use-enrollment'
import { useComputerUseSessionApproval } from '../lib/computer-use-session-approval-hook'
import { isMac } from '../platform'
import { ComputerUseControlPanel } from './ComputerUseControlPanel'
import { ComputerUseSetupWizard } from './computer-use/ComputerUseSetupWizard'
import { PanelGroup } from './mizar/panel'
import { Badge } from './ui/badge'
import { Switch } from './ui/switch'

/**
 * Computer Use ships on macOS only; the host reports the tool as unavailable
 * elsewhere, and this page must not look broken on Windows and Linux.
 */
const MAC_ONLY_NOTE = 'Computer Use 目前仅在 macOS 提供，Windows / Linux 将在下个版本支持。'

export function ComputerUseSettings({
  tool,
  kernel,
  busy,
  onToggle,
}: {
  tool: ToolView
  kernel: Kernel
  busy: boolean
  onToggle: (enabled: boolean) => void
}) {
  // The switch, the wizard and the approval policy are all macOS-only for now.
  const macOS = isMac()
  const enrollment = useComputerUseEnrollment(tool.enabled)
  const sessionApproval = useComputerUseSessionApproval(tool.enabled)
  const selected = enrollment.profile.trim()
  const profileMatches = enrollment.status !== null && selected !== '' && enrollment.status.profile === selected
  const controlProfile = profileMatches ? selected : ''
  // Never present or report an enabled tool off macOS, whatever the snapshot says.
  const enabled = macOS && tool.enabled

  return (
    <div className="flex flex-col gap-6 pb-10">
      <p className="max-w-[52ch] text-[12px] leading-5 text-muted-foreground">
        {macOS
          ? '管理本机应用的电脑操作功能。下面的向导会逐步检查组件、系统权限和 DSH 接入。'
          : '管理本机应用的电脑操作功能。这个工具目前只在 macOS 桌面窗口里可设置。'}
      </p>

      <PanelGroup title="开关">
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            <p className="flex items-center gap-2 text-[12px]">
              <span>启用 computer use</span>
              <Badge variant="warning" size="sm">
                实验性
              </Badge>
            </p>
            <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
              {macOS
                ? tool.available
                  ? '初次使用前，请按向导完成依赖检查、系统授权和 DSH 接入。'
                  : tool.detail
                : MAC_ONLY_NOTE}
            </p>
          </div>
          <Switch
            checked={enabled}
            disabled={!macOS || !tool.available || busy}
            aria-label={`computer use${enabled ? '已开启' : '已关闭'}`}
            onCheckedChange={(next) => {
              // No host support yet: no code path may report an enable here.
              if (!macOS) return
              onToggle(next)
            }}
          />
        </div>
      </PanelGroup>

      {macOS ? (
        <>
          <PanelGroup title="确认方式">
            <div className="flex items-start justify-between gap-4">
              <div className="min-w-0">
                <p className="text-[12px]">本会话内不再逐次确认（同一会话首次仍需确认）</p>
                <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
                  {enabled
                    ? sessionApproval.summary
                    : '先启用 computer use，才能修改这个选项。'}
                </p>
                {enabled ? (
                  <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
                    只对本次运行有效：批准过的会话记在内存里，broker 重启后从逐次确认重新开始；
                    关掉开关立即恢复逐次确认。
                  </p>
                ) : null}
                {sessionApproval.error === null ? null : (
                  <p className="mt-1 break-words text-[11px] leading-5" role="alert">
                    {sessionApproval.error}
                  </p>
                )}
              </div>
              <Switch
                checked={sessionApproval.enabled}
                disabled={!sessionApproval.desktopAvailable || !sessionApproval.editable}
                aria-label={`本会话内不再逐次确认${sessionApproval.enabled ? '已开启' : '已关闭'}`}
                onCheckedChange={(next) => void sessionApproval.setEnabled(next)}
              />
            </div>
          </PanelGroup>

          <ComputerUseSetupWizard kernel={kernel} enrollment={enrollment} />

          {enrollment.desktopAvailable ? (
            <ComputerUseControlPanel
              profile={controlProfile}
              desktopAvailable={enrollment.desktopAvailable}
              computerUseEnabled={enabled}
            />
          ) : null}
        </>
      ) : null}
    </div>
  )
}
