import { useCallback, useState, type Dispatch, type SetStateAction } from 'react'
import type { StateSnapshot, ToolDependencyReport, ToolView } from '@/api'
import { kernel } from '@/lib/kernel'

export function useTools({
  setSnapshot,
  setBanner,
}: {
  setSnapshot: Dispatch<SetStateAction<StateSnapshot | null>>
  setBanner: Dispatch<SetStateAction<string | null>>
}): {
  toolBusy: string | null
  toolReports: Record<string, ToolDependencyReport>
  toggleTool: (tool: ToolView, enabled: boolean) => Promise<void>
  openPermissionPane: (tool: ToolView, item?: string) => Promise<void>
  recheckTool: (tool: ToolView) => Promise<void>
} {
  const [toolBusy, setToolBusy] = useState<string | null>(null)
  const [toolReports, setToolReports] = useState<Record<string, ToolDependencyReport>>({})

  const toggleTool = useCallback(
    async (tool: ToolView, enabled: boolean) => {
      if (toolBusy !== null) return
      setToolBusy(tool.id)
      setBanner(null)
      try {
        await kernel.send<ToolView[]>({ op: 'set_tool_enabled', tool: tool.id, enabled })
        if (enabled) {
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
    [toolBusy, setBanner, setSnapshot],
  )

  const openPermissionPane = useCallback(
    async (tool: ToolView, item?: string) => {
      try {
        await kernel.send({ op: 'tool_permission_pane', tool: tool.id, item })
      } catch (error) {
        setBanner(error instanceof Error ? error.message : '打不开系统设置')
      }
    },
    [setBanner],
  )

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
    [setBanner],
  )

  return { toolBusy, toolReports, toggleTool, openPermissionPane, recheckTool }
}