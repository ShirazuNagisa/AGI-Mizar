import { useCallback, useEffect, useRef, useState, type Dispatch, type SetStateAction } from 'react'
import type { DshPluginView, StateSnapshot } from '@/api'

export function usePluginPrompt(
  snapshot: StateSnapshot | null,
  setSnapshot: Dispatch<SetStateAction<StateSnapshot | null>>,
): {
  pluginPrompt: DshPluginView | null
  dismissPluginPrompt: () => void
  pluginUpdated: (plugin: DshPluginView) => void
} {
  const [pluginPrompt, setPluginPrompt] = useState<DshPluginView | null>(null)
  const pluginDismissed = useRef<string | null>(null)

  useEffect(() => {
    const plugin = snapshot?.dshPlugin
    if (!plugin || !plugin.updateAvailable || snapshot?.onboarding?.done === false) {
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

  const pluginUpdated = useCallback(
    (plugin: DshPluginView) => {
      setSnapshot((current) =>
        current === null ? current : { ...current, dshPlugin: plugin },
      )
    },
    [setSnapshot],
  )

  return { pluginPrompt, dismissPluginPrompt, pluginUpdated }
}