/**
 * The "stop asking inside this session" switch.
 *
 * The host owns both the stored preference and the memory-only set of approved
 * sessions, so this hook only ever reads the switch and writes a request. The
 * set itself is never sent to the page: whether a particular session will skip
 * the next prompt is not something the window can observe.
 */
import { useEffect, useRef, useState } from 'react'
import {
  computerUseDshDesktopAvailable,
  computerUseSessionApprovalGet,
  computerUseSessionApprovalSet,
} from './computer-use-desktop'
import {
  sessionApprovalEditable,
  sessionApprovalSummary,
} from './computer-use-session-approval'
import { shellFailure } from '../shell'

export interface ComputerUseSessionApprovalModel {
  /** The stored preference; off on a fresh install. */
  enabled: boolean
  /** macOS desktop window with the shell; the browser preview is false. */
  desktopAvailable: boolean
  /** A read or a write is in flight. */
  saving: boolean
  error: string | null
  summary: string
  editable: boolean
  setEnabled: (enabled: boolean) => Promise<void>
}

export function useComputerUseSessionApproval(
  computerUseEnabled: boolean,
): ComputerUseSessionApprovalModel {
  const desktopAvailable = computerUseDshDesktopAvailable()
  const [enabled, setEnabledState] = useState(false)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const mounted = useRef(true)
  const request = useRef(0)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      request.current += 1
    }
  }, [])

  // Re-read when the tool switch changes: the host rejects turning the shortcut
  // on while the tool is off, so the panel must show the state that is stored,
  // not the state it last drew.
  useEffect(() => {
    if (!desktopAvailable) return
    const requestId = ++request.current
    setError(null)
    void computerUseSessionApprovalGet()
      .then((next) => {
        if (!mounted.current || requestId !== request.current) return
        setEnabledState(next.enabled)
      })
      .catch((failure) => {
        if (!mounted.current || requestId !== request.current) return
        setError(shellFailure(failure))
      })
    return () => {
      request.current += 1
    }
  }, [desktopAvailable, computerUseEnabled])

  async function setEnabled(next: boolean) {
    if (!desktopAvailable || !sessionApprovalEditable(computerUseEnabled, saving)) return
    const requestId = ++request.current
    setSaving(true)
    setError(null)
    try {
      const answer = await computerUseSessionApprovalSet(next)
      if (!mounted.current || requestId !== request.current) return
      setEnabledState(answer.enabled)
    } catch (failure) {
      if (mounted.current && requestId === request.current) setError(shellFailure(failure))
    } finally {
      if (mounted.current) setSaving(false)
    }
  }

  return {
    enabled,
    desktopAvailable,
    saving,
    error,
    summary: sessionApprovalSummary(enabled),
    editable: sessionApprovalEditable(computerUseEnabled, saving),
    setEnabled,
  }
}
