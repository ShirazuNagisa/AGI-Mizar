/**
 * The "ask before every Computer Use call" switch.
 *
 * The host owns the preference; this hook only reads it and sends writes. The
 * host also owns the safety gate: with the switch off it still refuses to act
 * while the screen is locked or nobody is logged in.
 */
import { useEffect, useRef, useState } from 'react'
import {
  computerUseAskEachCallGet,
  computerUseAskEachCallSet,
  computerUseDshDesktopAvailable,
} from './computer-use-desktop'
import { askEachCallBackfill, askEachCallEditable, askEachCallSummary } from './computer-use-ask-each-call'
import { shellFailure } from '../shell'

export interface ComputerUseAskEachCallModel {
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

export function useComputerUseAskEachCall(
  computerUseEnabled: boolean,
): ComputerUseAskEachCallModel {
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

  // Re-read when the tool switch changes: the host rejects turning the switch
  // on while the tool is off, so the panel must show what is stored.
  useEffect(() => {
    if (!desktopAvailable) return
    const requestId = ++request.current
    setError(null)
    void computerUseAskEachCallGet()
      .then((next) => {
        if (!mounted.current || requestId !== request.current) return
        setEnabledState(askEachCallBackfill(next))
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
    if (!desktopAvailable || !askEachCallEditable(computerUseEnabled, saving)) return
    const requestId = ++request.current
    setSaving(true)
    setError(null)
    try {
      const answer = await computerUseAskEachCallSet(next)
      if (!mounted.current || requestId !== request.current) return
      setEnabledState(askEachCallBackfill(answer))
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
    summary: askEachCallSummary(enabled),
    editable: askEachCallEditable(computerUseEnabled, saving),
    setEnabled,
  }
}
