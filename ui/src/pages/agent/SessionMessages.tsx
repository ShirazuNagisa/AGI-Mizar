import { useEffect, useMemo, useRef, useState } from 'react'
import type { Kernel, TurnRecord } from '@/api'
import { Notice } from '@/components/mizar/notice'
import { failureMessage } from '@/lib/utils'
import {
  frameWithinAge,
  groupTurns,
  type CuCard,
  type TurnBlock,
} from '@/lib/computer-use-inline'
import {
  pipActivityForSession,
  pipAppNameFor,
  pipSnapshot,
  pipStillFor,
  type PipSnapshot,
} from '@/lib/computer-use-pip'
import { computerUseDshStatus } from '@/lib/computer-use-desktop'
import { SessionTranscript } from './SessionTranscript'

const MESSAGE_POLL_MS = 1500
const PREVIEW_POLL_MS = 1500

/** The last messages of one session, refreshed while the row stays open. */
export function SessionMessages({ kernel, session }: { kernel: Kernel; session: string }) {
  const [rows, setRows] = useState<TurnRecord[] | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [cards, setCards] = useState<Map<number, CuCard>>(new Map())
  const [icons, setIcons] = useState<Map<string, string>>(new Map())
  const iconCache = useRef(new Map<string, string | null>())
  const profile = useRef('')

  useEffect(() => {
    let cancelled = false
    let timer: number | undefined

    async function load() {
      try {
        const next = await kernel.send<TurnRecord[]>({
          op: 'messages',
          session,
          limit: 50,
        })
        if (!cancelled) {
          setRows(next)
          setError(null)
        }
      } catch (reason) {
        if (!cancelled) setError(failureMessage(reason, '读不到消息'))
      }
      if (!cancelled) {
        timer = window.setTimeout(() => void load(), MESSAGE_POLL_MS)
      }
    }

    setRows(null)
    void load()
    return () => {
      cancelled = true
      if (timer !== undefined) window.clearTimeout(timer)
    }
  }, [kernel, session])

  useEffect(() => {
    return kernel.subscribe((event) => {
      if (event.type !== 'record_appended' || event.session !== session) return
      setRows((current) => {
        const next = (current ?? []).filter((row) => row.seq !== event.record.seq)
        next.push(event.record)
        next.sort((left, right) => left.seq - right.seq)
        return next.slice(-50)
      })
    }, () => {})
  }, [kernel, session])

  // The preview frames live in the broker, not in the transcript: poll the
  // same snapshot the PiP uses and keep the newest frame for the live turn.
  useEffect(() => {
    let alive = true
    let timer: number | undefined
    const read = async () => {
      try {
        if (profile.current === '') {
          const status = await computerUseDshStatus(null)
          profile.current = status.profile?.trim() ?? ''
        }
        if (profile.current !== '') {
          const snapshot = await pipSnapshot(profile.current, 0)
          if (!alive) return
          const card = cardFromSnapshot(snapshot, session)
          if (card !== null) {
            setCards((current) => {
              const previous = current.get(card.turn)
              if (previous !== undefined && previous.capturedAtMs > card.capturedAtMs) return current
              const next = new Map(current)
              next.set(card.turn, card)
              return next
            })
          }
        }
      } catch {
        // No desktop shell, no broker, or no preview yet: the transcript still
        // renders, it just has no picture.
      }
      if (alive) timer = window.setTimeout(() => void read(), PREVIEW_POLL_MS)
    }
    void read()
    return () => {
      alive = false
      if (timer !== undefined) window.clearTimeout(timer)
    }
  }, [session])

  // App icons are per bundle id and never change during a run: fetch once.
  useEffect(() => {
    let alive = true
    const wanted = new Set<string>()
    for (const card of cards.values()) {
      if (card.appBundleId !== null && !iconCache.current.has(card.appBundleId)) {
        wanted.add(card.appBundleId)
      }
    }
    if (wanted.size === 0) return
    void (async () => {
      for (const bundleId of wanted) {
        const icon = await appIcon(bundleId)
        iconCache.current.set(bundleId, icon)
        if (!alive) return
        if (icon !== null) {
          setIcons((current) => {
            const next = new Map(current)
            next.set(bundleId, icon)
            return next
          })
        }
      }
    })()
    return () => {
      alive = false
    }
  }, [cards])

  const blocks: TurnBlock[] = useMemo(() => {
    const grouped = groupTurns(rows ?? [])
    return grouped.map((block) => {
      const card = cards.get(block.turn)
      if (card === undefined) return block
      return { ...block, card: { ...card, status: block.status } }
    })
  }, [rows, cards])

  if (error !== null) {
    return <Notice tone="error">{error}</Notice>
  }
  if (rows === null) {
    return <p className="text-sm text-muted-foreground">读取中…</p>
  }
  return (
    <div className="mt-2 max-h-[420px] overflow-y-auto rounded-lg border bg-card p-3">
      <SessionTranscript blocks={blocks} icons={icons} />
    </div>
  )
}

/** The newest preview frame for the live call in this session, if any. */
function cardFromSnapshot(snapshot: PipSnapshot, session: string): CuCard | null {
  const activity = pipActivityForSession(snapshot, session)
  if (activity === null) return null
  const frames = (snapshot.frames ?? []).filter(
    (frame) => frame.sessionId === activity.identity.sessionId,
  )
  const first = frames[0]
  if (first === undefined) return null
  const windowId = activity.windowId ?? first.windowId
  let newest = first
  for (const frame of frames) {
    if (frame.windowId !== windowId) continue
    if (frame.capturedAtUnixMs >= newest.capturedAtUnixMs) newest = frame
  }
  // The PiP drops a frame older than FRAME_STALE_MS; the transcript must not
  // paint a picture the broker has already stopped vouching for.
  if (!frameWithinAge(newest.capturedAtUnixMs, Date.now())) return null
  const still = pipStillFor(snapshot, activity.identity.sessionId, windowId)
  const status: CuCard['status'] =
    activity.phase === 'completed' ? 'ok' : activity.phase === 'failed' ? 'failed' : 'running'
  return {
    turn: activity.identity.turn,
    windowId,
    appBundleId: activity.appBundleId ?? still?.appBundleId ?? null,
    appName: pipAppNameFor(snapshot, activity.identity.sessionId, windowId),
    src: `data:image/jpeg;base64,${newest.jpegBase64}`,
    frameWidth: newest.width,
    frameHeight: newest.height,
    capturedAtMs: newest.capturedAtUnixMs,
    status,
  }
}

async function appIcon(bundleId: string): Promise<string | null> {
  try {
    const internals = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: unknown } })
      .__TAURI_INTERNALS__
    const invoke = internals?.invoke
    if (typeof invoke !== 'function') return null
    const bytes = (await invoke('computer_use_app_icon', { bundleId })) as number[] | null
    if (!Array.isArray(bytes) || bytes.length === 0) return null
    return `data:image/png;base64,${toBase64(new Uint8Array(bytes))}`
  } catch {
    return null
  }
}

function toBase64(bytes: Uint8Array): string {
  let binary = ''
  const chunk = 0x8000
  for (let offset = 0; offset < bytes.length; offset += chunk) {
    binary += String.fromCharCode(...bytes.subarray(offset, offset + chunk))
  }
  return btoa(binary)
}
