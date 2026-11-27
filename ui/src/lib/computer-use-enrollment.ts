/**
 * Draft state for the DSH enrollment form.
 *
 * Enrollment is a host-side write, so the form only ever holds a draft; the
 * write happens when the operator presses save. Late responses are dropped with
 * the same request counter the rest of the desktop surfaces use.
 */
import { useEffect, useRef, useState } from 'react'
import {
  computerUseDshConfigure,
  computerUseDshDesktopAvailable,
  computerUseDshStatus,
  type ComputerUseDshStatus,
} from './computer-use-desktop'
import { shellFailure } from '../shell'

export interface ComputerUseEnrollmentModel {
  /** A macOS desktop window with the shell; the browser preview is false. */
  desktopAvailable: boolean
  status: ComputerUseDshStatus | null
  /** The profile draft in the input. */
  profile: string
  checking: boolean
  configuring: 'enable' | 'disable' | null
  error: string | null
  notice: string | null
  /** No read and no write in flight. */
  idle: boolean
  /** The last read belongs to the current draft profile. */
  statusMatchesProfile: boolean
  setProfile: (value: string) => void
  readStatus: () => Promise<void>
  configure: (enabled: boolean) => Promise<void>
}

export function useComputerUseEnrollment(computerUseEnabled: boolean): ComputerUseEnrollmentModel {
  const desktopAvailable = computerUseDshDesktopAvailable()
  const [status, setStatus] = useState<ComputerUseDshStatus | null>(null)
  const [profile, setProfileState] = useState('')
  const [checking, setChecking] = useState(false)
  const [configuring, setConfiguring] = useState<'enable' | 'disable' | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [notice, setNotice] = useState<string | null>(null)
  const request = useRef(0)
  const mounted = useRef(true)

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      request.current += 1
    }
  }, [])

  useEffect(() => {
    if (!desktopAvailable) return
    let cancelled = false
    const requestId = ++request.current
    const selected = profile.trim()
    setChecking(true)
    setError(null)
    setNotice(null)
    void computerUseDshStatus(selected === '' ? null : selected)
      .then((next) => {
        if (cancelled || requestId !== request.current) return
        setStatus(next)
        if (selected === '') setProfileState(next.profile ?? '')
      })
      .catch((failure) => {
        if (!cancelled && requestId === request.current) setError(shellFailure(failure))
      })
      .finally(() => {
        if (!cancelled && requestId === request.current) setChecking(false)
      })
    return () => {
      cancelled = true
      request.current += 1
    }
    // `profile` is intentionally not a dependency: the input resets `status` on
    // edit and the operator re-reads explicitly, as before.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [computerUseEnabled, desktopAvailable])

  function setProfile(value: string) {
    setProfileState(value)
    setStatus(null)
    setError(null)
    setNotice(null)
  }

  async function readStatus() {
    if (!desktopAvailable || checking || configuring !== null) return
    const selected = profile.trim()
    const requestId = ++request.current
    setChecking(true)
    setError(null)
    setNotice(null)
    try {
      const next = await computerUseDshStatus(selected === '' ? null : selected)
      if (!mounted.current || requestId !== request.current) return
      setStatus(next)
      if (selected === '') setProfileState(next.profile ?? '')
    } catch (failure) {
      if (mounted.current && requestId === request.current) setError(shellFailure(failure))
    } finally {
      if (mounted.current && requestId === request.current) setChecking(false)
    }
  }

  async function configure(enabled: boolean) {
    const selected = profile.trim()
    const current = status
    if (
      !desktopAvailable ||
      configuring !== null ||
      checking ||
      selected === '' ||
      current === null ||
      current.profile !== selected ||
      (enabled
        ? !current.available || (current.enrolled && current.running)
        : !current.enrolled)
    ) {
      return
    }
    const requestId = ++request.current
    setConfiguring(enabled ? 'enable' : 'disable')
    setError(null)
    setNotice(null)
    try {
      const next = await computerUseDshConfigure(selected, enabled)
      if (!mounted.current || requestId !== request.current) return
      setStatus(next)
      setProfileState(next.profile ?? selected)
      setNotice(
        next.enrolled
          ? `已为 DSH profile「${next.profile ?? selected}」启用接入`
          : `已撤销 DSH profile「${next.profile ?? selected}」的接入`,
      )
    } catch (failure) {
      if (mounted.current && requestId === request.current) setError(shellFailure(failure))
    } finally {
      if (mounted.current) setConfiguring(null)
    }
  }

  const selected = profile.trim()
  return {
    desktopAvailable,
    status,
    profile,
    checking,
    configuring,
    error,
    notice,
    idle: !checking && configuring === null,
    statusMatchesProfile: status !== null && selected !== '' && status.profile === selected,
    setProfile,
    readStatus,
    configure,
  }
}
