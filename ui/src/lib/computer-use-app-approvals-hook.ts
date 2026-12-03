/**
 * The stored per-app approvals behind Computer Use settings.
 *
 * The host owns the map (`tools.computerUseAppApprovals`), the app name and the
 * icon; this hook only reads the map, resolves one display name and one icon
 * per bundle id, and sends revoke requests. It never invents an approval: a row
 * exists only because the host stored one.
 */
import { useCallback, useEffect, useMemo, useRef, useState } from 'react'
import {
  computerUseAppApprovalsGet,
  computerUseAppApprovalsRevoke,
  computerUseAppIcon,
  computerUseAppName,
  computerUseDshDesktopAvailable,
} from './computer-use-desktop'
import {
  appApprovalEntries,
  appApprovalsFromHost,
  type ComputerUseAppApprovalEntry,
  type ComputerUseAppApprovals,
  type ComputerUseAppNames,
} from './computer-use-app-approvals'
import { shellFailure } from '../shell'

export interface ComputerUseAppApprovalsModel {
  /** One row per stored approval, already labelled and sorted. */
  entries: ComputerUseAppApprovalEntry[]
  /** bundle id → data URI, only for apps whose icon the host could read. */
  icons: ReadonlyMap<string, string>
  /** macOS desktop window with the shell; the browser preview is false. */
  desktopAvailable: boolean
  /** The map is being read; rows from the previous read stay visible. */
  loading: boolean
  /** The bundle id whose revoke is in flight. */
  revoking: string | null
  error: string | null
  /** Nothing is stored yet, so the panel explains the first-ask flow. */
  empty: boolean
  revoke: (bundleId: string) => Promise<void>
}

export function useComputerUseAppApprovals(
  computerUseEnabled: boolean,
): ComputerUseAppApprovalsModel {
  const desktopAvailable = computerUseDshDesktopAvailable()
  const [approvals, setApprovals] = useState<ComputerUseAppApprovals>({})
  const [names, setNames] = useState<ComputerUseAppNames>({})
  const [icons, setIcons] = useState<ReadonlyMap<string, string>>(() => new Map())
  const [loading, setLoading] = useState(false)
  const [revoking, setRevoking] = useState<string | null>(null)
  const [error, setError] = useState<string | null>(null)
  const mounted = useRef(true)
  const request = useRef(0)
  // `undefined` means "not asked yet", null means "the host has no answer".
  const namesCache = useRef(new Map<string, string | null>())
  const iconsCache = useRef(new Map<string, string | null>())

  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      request.current += 1
    }
  }, [])

  // One name and one icon per bundle id, cached: neither changes during a run.
  const resolveMeta = useCallback(async (bundleIds: string[]) => {
    for (const bundleId of bundleIds) {
      if (!namesCache.current.has(bundleId)) {
        namesCache.current.set(bundleId, await computerUseAppName(bundleId))
      }
      if (!iconsCache.current.has(bundleId)) {
        iconsCache.current.set(bundleId, await computerUseAppIcon(bundleId))
      }
      if (!mounted.current) return
      const name = namesCache.current.get(bundleId) ?? null
      const icon = iconsCache.current.get(bundleId) ?? null
      if (name !== null) {
        setNames((current) => (current[bundleId] === name ? current : { ...current, [bundleId]: name }))
      }
      if (icon !== null) {
        setIcons((current) => {
          if (current.get(bundleId) === icon) return current
          const next = new Map(current)
          next.set(bundleId, icon)
          return next
        })
      }
    }
  }, [])

  // Re-read when the tool switch changes, like the other Computer Use switches:
  // the panel must show the map the host stores, not the one it last drew.
  useEffect(() => {
    if (!desktopAvailable) return
    const requestId = ++request.current
    let alive = true
    setLoading(true)
    setError(null)
    void (async () => {
      try {
        const view = await computerUseAppApprovalsGet()
        if (!mounted.current || !alive || requestId !== request.current) return
        const next = appApprovalsFromHost(view?.approvals)
        setApprovals(next)
        await resolveMeta(Object.keys(next))
      } catch (failure) {
        if (mounted.current && alive && requestId === request.current) {
          setError(shellFailure(failure))
        }
      } finally {
        if (mounted.current && alive && requestId === request.current) setLoading(false)
      }
    })()
    return () => {
      alive = false
      request.current += 1
    }
  }, [desktopAvailable, computerUseEnabled, resolveMeta])

  const revoke = useCallback(
    async (bundleId: string) => {
      if (!desktopAvailable || !computerUseEnabled) return
      const requestId = ++request.current
      setRevoking(bundleId)
      setError(null)
      // A revoke cancels the in-flight read; the host map below is newer.
      setLoading(false)
      try {
        const view = await computerUseAppApprovalsRevoke(bundleId)
        if (!mounted.current || requestId !== request.current) return
        setApprovals(appApprovalsFromHost(view?.approvals))
      } catch (failure) {
        if (mounted.current && requestId === request.current) setError(shellFailure(failure))
      } finally {
        if (mounted.current && requestId === request.current) setRevoking(null)
      }
    },
    [desktopAvailable, computerUseEnabled],
  )

  const entries = useMemo(() => appApprovalEntries(approvals, names), [approvals, names])

  return {
    entries,
    icons,
    desktopAvailable,
    loading,
    revoking,
    error,
    empty: entries.length === 0,
    revoke,
  }
}
