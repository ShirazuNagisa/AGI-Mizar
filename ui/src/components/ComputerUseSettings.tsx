/** Computer Use preferences and the first-run setup wizard. */
import type { Kernel, ToolView } from '../api'
import { useComputerUseEnrollment } from '../lib/computer-use-enrollment'
import { useComputerUseSessionApproval } from '../lib/computer-use-session-approval-hook'
import { ComputerUseControlPanel } from './ComputerUseControlPanel'
import { ComputerUseSetupWizard } from './computer-use/ComputerUseSetupWizard'
import { PanelGroup } from './mizar/panel'
import { Switch } from './ui/switch'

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
  const enrollment = useComputerUseEnrollment(tool.enabled)
  const sessionApproval = useComputerUseSessionApproval(tool.enabled)
  const selected = enrollment.profile.trim()
  const profileMatches = enrollment.status !== null && selected !== '' && enrollment.status.profile === selected
  const controlProfile = profileMatches ? selected : ''

  return (
    <div className="flex flex-col gap-6 pb-10">
      <p className="max-w-[52ch] text-[12px] leading-5 text-muted-foreground">
        管理本机应用的电脑操作功能。下面的向导会逐步检查组件、系统权限和 DSH 接入。
      </p>

      <PanelGroup title="开关">
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            <p className="text-[12px]">启用 computer use</p>
            <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
              {tool.available
                ? '初次使用前，请按向导完成依赖检查、系统授权和 DSH 接入。'
                : tool.detail}
            </p>
          </div>
          <Switch
            checked={tool.enabled}
            disabled={!tool.available || busy}
            aria-label={`computer use${tool.enabled ? '已开启' : '已关闭'}`}
            onCheckedChange={(next) => onToggle(next)}
          />
        </div>
      </PanelGroup>

      <PanelGroup title="确认方式">
        <div className="flex items-start justify-between gap-4">
          <div className="min-w-0">
            <p className="text-[12px]">本会话内不再逐次确认（同一会话首次仍需确认）</p>
            <p className="mt-1 text-[11px] leading-5 text-muted-foreground">
              {tool.enabled
                ? sessionApproval.summary
                : '先启用 computer use，才能修改这个选项。'}
            </p>
            {tool.enabled ? (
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
          computerUseEnabled={tool.enabled}
        />
      ) : null}
    </div>
  )
}
