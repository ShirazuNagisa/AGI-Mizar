import type { DesktopPlatform } from '@/platform'
import { Card } from '@/components/ui/card'

/**
 * The toolbox, shown once before the guide ends.
 *
 * The guide used to ask the remote-agent questions here. Those now live in the
 * window's toolbox page, beside the other tools, so this step is a signpost
 * instead of a form: it says what the tools are and where the switches are.
 * Nothing on this page writes anything.
 */
export function ToolboxStep({ platform }: { platform: DesktopPlatform }) {
  const mac = platform === 'macos'
  const tools: { name: string; summary: string; detail: string }[] = [
    {
      name: 'Agent 互联',
      summary: '让一个 Agent 把任务交给 DSH 子代理：本机可以，另一台电脑也可以。',
      detail: '开关、可用线路、工作区白名单和配对，都在它的设置页里。',
    },
    {
      name: 'computer use',
      summary: '让 Agent 读界面、点按钮、打字，操作这台电脑上的应用。',
      detail: mac
        ? '需要「辅助功能」和「屏幕录制」两项权限；第一次开启前可以在这里做一次依赖检查。'
        : '目前只在 macOS 上提供。',
    },
  ]
  return (
    <section>
      <h2 className="text-xl">工具箱</h2>
      <p className="mt-2 text-sm text-muted-foreground">
        这个应用把能力做成可以单独开关的工具。进入应用后打开左侧栏的「工具箱」：每个工具一行，
        右边的开关决定用不用它，箭头进入它的设置页。设置页里也有同样的入口。
      </p>
      <div className="mt-4 flex flex-col gap-2">
        {tools.map((tool) => (
          <Card key={tool.name} className="gap-1 p-4">
            <div className="text-sm">{tool.name}</div>
            <p className="text-sm text-muted-foreground">{tool.summary}</p>
            <p className="text-footnote text-muted-foreground">{tool.detail}</p>
          </Card>
        ))}
      </div>
      <p className="mt-3 text-footnote text-muted-foreground">
        现在不用选。工具默认是关的，进入应用后随时可以打开或关掉，也可以在这里的设置页里改。
      </p>
    </section>
  )
}
