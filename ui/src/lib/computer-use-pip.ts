/**
 * Pure geometry and mapping for the in-page Computer Use picture-in-picture.
 *
 * The floating layer is a sibling of the session page's scroller. Everything
 * that decides where it sits, which windows it draws, and whether it may
 * appear is a function of the broker snapshot and a page rectangle, so the
 * frame loop never has to ask React.
 */
import type { ComputerUsePhase } from './computer-use-desktop'
import type { HudSnapshot, HudThumbnail } from './computer-use-hud'

/** 16:9 的外框：卡片整体塞进这个框，但保持被共享窗口自己的形状。 */
export const PIP_BOX_W = 168
export const PIP_BOX_H = Math.round((PIP_BOX_W * 9) / 16)
export const PIP_CARD_MIN_W = 40
export const PIP_CARD_EMPTY_H = 112
// 旧名字保留导出，避免其它调用点一次性全改。
export const PIP_CARD_W = PIP_BOX_W
export const PIP_CARD_MIN_H = PIP_BOX_H
export const PIP_CARD_MAX_H = PIP_BOX_H
export const PIP_RADIUS = 10
export const PIP_PAGE_INSET = 8
export const PIP_STACK_OVERLAP = 12
export const PIP_CHROME_BTN = 24
export const PIP_CHROME_ICON = 12
export const PIP_CHROME_INSET = 6
export const PIP_POINTER_H = 18
export const PIP_BADGE = 16
/** How long a finished call's ✓/× badge stays painted. */
export const PIP_BADGE_MS = 1200
export const PIP_MAX_CARDS = 4
export const PIP_Z = 20
export const PIP_DEFAULT_MARGIN = 16
export const FRAME_STALE_MS = 1500
export const PIP_POLL_MS = 250
export const PIP_APPEAR_MS = 150
export const PIP_LEAVE_MS = 150
export const PIP_HOVER_MS = 200
export const PIP_RECENTER_MS = 260
export const PIP_DOUBLE_CLICK_MS = 400
export const PIP_DOUBLE_CLICK_SLOP = 4
export const PIP_POSITION_PREFIX = 'agi-mizar.cu.pip.position.'

const PNG_SIGNATURE_BASE64 = /^iVBORw0KGgo/
const JPEG_SIGNATURE_BASE64 = /^\/9j\//

/** One redacted JPEG preview frame from the broker's in-memory store. */
export interface PipPreviewFrame {
  clientId: string
  sessionId: string
  windowId: string
  width: number
  height: number
  scale: number
  jpegBase64: string
  capturedAtUnixMs: number
}

/** Broker view for PiP polling: control snapshot plus optional preview frames. */
export type PipSnapshot = HudSnapshot & {
  frames?: PipPreviewFrame[]
  /**
   * One still per action. Unlike the preview frames these carry the app's
   * display name and the snapshot they belong to, so the card can label
   * itself and the pointer can be tied to one snapshot.
   */
  stills?: HudThumbnail[]
}

type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>

function pipBridge(): Invoke | null {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: unknown } })
    .__TAURI_INTERNALS__
  const invoke = internals?.invoke
  return typeof invoke === 'function' ? (invoke as Invoke) : null
}

/** Broker view with redacted JPEG frames for the in-page PiP (main window). */
export function pipSnapshot(profile: string, auditLimit?: number): Promise<PipSnapshot> {
  const invoke = pipBridge()
  if (invoke === null) return Promise.reject(new Error('仅桌面窗口可用'))
  return invoke('computer_use_pip_snapshot', { profile, auditLimit }) as Promise<PipSnapshot>
}

export type PipAction = 'idle' | 'running' | 'ok' | 'failed'

export interface PipFrame {
  src: string
  width: number
  height: number
  scale: number
  capturedAtMs: number
  stale: boolean
}

export interface PipWindow {
  key: string
  appName: string | null
  windowTitle: string | null
  frame: PipFrame | null
  pointer: { x: number; y: number } | null
  action: PipAction
  actionAtMs: number | null
}

export interface PipView {
  sessionKey: string
  phase: ComputerUsePhase
  windows: PipWindow[]
  overflow: number
  frontKey: string | null
  updatedAtMs: number
}

export interface PageSize {
  w: number
  h: number
}

export interface Point {
  x: number
  y: number
}

export type PipRole = 'front' | 'back'
export type PipPresence = 'absent' | 'shown' | 'leaving'

const FRONT_REST = { x: 5, y: -5 }
const FRONT_OPEN = { x: 31, y: -27 }
const BACK_REST = { x: -7, y: 7 }
const BACK_OPEN = { x: -37, y: 31 }

export function clamp01(value: number): number {
  if (!Number.isFinite(value)) return 0
  return Math.min(1, Math.max(0, value))
}

export function lerp(from: number, to: number, t: number): number {
  return from + (to - from) * t
}

/** Ease-out used for the 150 ms appear and leave. Fan uses the spring instead. */
export function easeOut(t: number): number {
  const x = clamp01(t)
  return 1 - (1 - x) * (1 - x)
}

export interface PipCardSize {
  w: number
  h: number
}

/**
 * 卡片的形状跟被共享的窗口一致，整体缩放进 16:9 的框里。
 *
 * 这是 Codex 的行为：计算器那种竖长窗口出来的是一条窄条，Safari 那种宽窗口
 * 才接近满框；而不是把画面裁成固定比例。没有帧时退回空态尺寸。
 */
export function pipCardSize(frame: { width: number; height: number } | null): PipCardSize {
  if (frame === null || !(frame.width > 0) || !(frame.height > 0)) {
    return { w: PIP_BOX_W, h: PIP_CARD_EMPTY_H }
  }
  if (!Number.isFinite(frame.width) || !Number.isFinite(frame.height)) {
    return { w: PIP_BOX_W, h: PIP_CARD_EMPTY_H }
  }
  const aspect = frame.width / frame.height
  const boxAspect = PIP_BOX_W / PIP_BOX_H
  const w = aspect >= boxAspect ? PIP_BOX_W : PIP_BOX_H * aspect
  const h = aspect >= boxAspect ? PIP_BOX_W / aspect : PIP_BOX_H
  return { w: Math.max(PIP_CARD_MIN_W, Math.round(w)), h: Math.max(24, Math.round(h)) }
}

export function pipCardHeight(frame: { width: number; height: number } | null): number {
  return pipCardSize(frame).h
}

export function pipShadow(fan: number): string {
  const t = clamp01(fan)
  const y = lerp(8, 18, t)
  const blur = lerp(24, 40, t)
  const alpha = Math.round(lerp(0.28, 0.46, t) * 1000) / 1000
  return `0 ${y}px ${blur}px rgb(0 0 0 / ${alpha})`
}

/**
 * Where one card sits before the stage is normalized.
 *
 * The card under the pointer is the anchor: its rest offset does not move as
 * the fan opens, and the other cards travel the rest of the way.
 */
export function pipRoleOffset(role: PipRole, fan: number, anchor: PipRole): Point & { scale: number } {
  const t = clamp01(fan)
  const rest = role === 'front' ? FRONT_REST : BACK_REST
  const open = role === 'front' ? FRONT_OPEN : BACK_OPEN
  const anchorRest = anchor === 'front' ? FRONT_REST : BACK_REST
  const anchorOpen = anchor === 'front' ? FRONT_OPEN : BACK_OPEN
  const shiftX = lerp(anchorRest.x, anchorOpen.x, t) - anchorRest.x
  const shiftY = lerp(anchorRest.y, anchorOpen.y, t) - anchorRest.y
  return {
    x: lerp(rest.x, open.x, t) - shiftX,
    y: lerp(rest.y, open.y, t) - shiftY,
    scale: lerp(1, role === 'front' ? 1.05 : 0.98, t),
  }
}

function rawOffset(index: number, fan: number, anchorIndex: number): Point & { scale: number } {
  const t = clamp01(fan)
  const role: PipRole = index === 0 ? 'front' : 'back'
  const anchor: PipRole = anchorIndex === 0 ? 'front' : 'back'
  const base = pipRoleOffset(role, t, anchor)
  if (index <= 1) return base
  const spread = index - 1
  return { x: base.x - 10 * spread * t, y: base.y + 8 * spread * t, scale: base.scale }
}

export interface PipPlacement {
  x: number
  y: number
  scale: number
}

export interface PipStage {
  w: number
  h: number
  place: (index: number, fan: number) => PipPlacement
}

/**
 * The box the layer occupies for the whole gesture.
 *
 * Width and height stay constant while the fan moves, because the frame loop
 * is only allowed to write transforms. The box is the union of the closed and
 * open cards, so `contain: paint` does not clip the open stack.
 */
export function pipStage(cardW: number, cardH: number, count: number): PipStage {
  const width = Number.isFinite(cardW) && cardW > 0 ? cardW : PIP_CARD_MIN_W
  const height = Number.isFinite(cardH) && cardH > 0 ? cardH : PIP_CARD_EMPTY_H
  const n = Math.max(1, Math.min(PIP_MAX_CARDS, Math.floor(count) || 1))
  let minX = Infinity
  let minY = Infinity
  let maxX = -Infinity
  let maxY = -Infinity
  for (const fan of [0, 1]) {
    for (let index = 0; index < n; index++) {
      const card = rawOffset(index, fan, 0)
      minX = Math.min(minX, card.x)
      minY = Math.min(minY, card.y)
      maxX = Math.max(maxX, card.x + width * card.scale)
      maxY = Math.max(maxY, card.y + height * card.scale)
    }
  }
  return {
    w: maxX - minX,
    h: maxY - minY,
    place(index: number, fan: number): PipPlacement {
      const card = rawOffset(index, fan, 0)
      return { x: card.x - minX, y: card.y - minY, scale: card.scale }
    },
  }
}

export function clampToPage(x: number, y: number, size: PageSize, page: PageSize): Point {
  const width = Number.isFinite(size.w) ? size.w : 0
  const height = Number.isFinite(size.h) ? size.h : 0
  const pageW = Number.isFinite(page.w) ? page.w : 0
  const pageH = Number.isFinite(page.h) ? page.h : 0
  const maxX = Math.max(PIP_PAGE_INSET, pageW - width - PIP_PAGE_INSET)
  const maxY = Math.max(PIP_PAGE_INSET, pageH - height - PIP_PAGE_INSET)
  const nx = Number.isFinite(x) ? x : PIP_PAGE_INSET
  const ny = Number.isFinite(y) ? y : PIP_PAGE_INSET
  return {
    x: Math.min(Math.max(nx, PIP_PAGE_INSET), maxX),
    y: Math.min(Math.max(ny, PIP_PAGE_INSET), maxY),
  }
}

export function defaultPosition(page: PageSize, size: PageSize): Point {
  return clampToPage(page.w - size.w - PIP_DEFAULT_MARGIN, page.h - size.h - PIP_DEFAULT_MARGIN, size, page)
}

export interface PointerGrab {
  x: number
  y: number
  px: number
  py: number
}

/** Pointer delta applied 1:1, then clamped. No interpolation and no release velocity. */
export function dragPosition(grab: PointerGrab, pointer: Point, size: PageSize, page: PageSize): Point {
  return clampToPage(grab.x + (pointer.x - grab.px), grab.y + (pointer.y - grab.py), size, page)
}

export function positionStorageKey(sessionKey: string): string {
  return `${PIP_POSITION_PREFIX}${sessionKey}`
}

export interface PositionStore {
  getItem(key: string): string | null
  setItem(key: string, value: string): void
}

export function readPosition(sessionKey: string, store: PositionStore | null): Point | null {
  if (store === null) return null
  try {
    const raw = store.getItem(positionStorageKey(sessionKey))
    if (raw === null || raw === undefined) return null
    const parsed: unknown = JSON.parse(raw)
    if (parsed === null || typeof parsed !== 'object') return null
    const point = parsed as { x?: unknown; y?: unknown }
    if (typeof point.x !== 'number' || typeof point.y !== 'number') return null
    if (!Number.isFinite(point.x) || !Number.isFinite(point.y)) return null
    return { x: point.x, y: point.y }
  } catch {
    return null
  }
}

export function writePosition(sessionKey: string, point: Point, store: PositionStore | null): void {
  if (store === null) return
  try {
    store.setItem(positionStorageKey(sessionKey), JSON.stringify({ x: point.x, y: point.y }))
  } catch {
    // A full or disabled store keeps the position for this page view only.
  }
}

export function browserPositionStore(): PositionStore | null {
  try {
    if (typeof localStorage === 'undefined') return null
    return localStorage
  } catch {
    return null
  }
}

export type PipActivityPhase =
  | 'awaiting_approval'
  | 'running'
  | 'completed'
  | 'failed'
  | 'takeover'
  | 'paused'

/** The live call, when the broker snapshot carries one. Older snapshots omit it. */
export interface PipActivity {
  identity: {
    sessionId: string
    turn: number
    callId: string
    rootCallId: string
  }
  tool?: string
  phase: PipActivityPhase
  appBundleId?: string | null
  windowId?: string | null
  /** The broker snapshot this action belongs to, when it reports one. */
  snapshotId?: string | null
  pointer?: { x: number; y: number } | null
}

const ACTIVITY_PHASES: ReadonlySet<string> = new Set([
  'awaiting_approval',
  'running',
  'completed',
  'failed',
  'takeover',
  'paused',
])

export function pipLivePhase(phase: PipActivityPhase): boolean {
  return phase === 'awaiting_approval' || phase === 'running' || phase === 'paused'
}

export function pipDismissToken(sessionKey: string, activity: PipActivity): string {
  return `${sessionKey}\u0000${activity.identity.turn}\u0000${activity.identity.callId}`
}

function explicitActivity(snapshot: HudSnapshot): PipActivity | null | undefined {
  if (!Object.prototype.hasOwnProperty.call(snapshot, 'activity')) return undefined
  const activity = (snapshot as HudSnapshot & { activity?: PipActivity | null }).activity
  if (activity == null || activity.identity == null) return null
  const sessionId = activity.identity.sessionId
  if (typeof sessionId !== 'string' || sessionId.trim() === '') return null
  if (!isPipPhase(activity.phase)) return null
  return activity
}

/** The broker view has no `activity` field. A live phase plus a pending approval,
 *  the control owner, or a fresh thumbnail is enough to know which session. */
function isPipPhase(phase: string): phase is PipActivityPhase {
  return ACTIVITY_PHASES.has(phase)
}

function activityFromBroker(snapshot: HudSnapshot): PipActivity | null {
  const phase = snapshot.phase
  if (phase === null || !isPipPhase(phase) || !pipLivePhase(phase)) return null
  const approval = snapshot.pendingApprovals[0]
  const owner = snapshot.snapshot?.controlOwner
  const thumbnail = [...(snapshot.thumbnails ?? [])].sort(
    (left, right) => right.capturedAtUnixMs - left.capturedAtUnixMs,
  )[0]
  const sessionId = approval?.sessionId || owner?.sessionId || thumbnail?.sessionId
  if (sessionId === undefined || sessionId.trim() === '') return null
  const callId = approval?.approvalId || thumbnail?.snapshotId || 'live'
  return {
    identity: {
      sessionId,
      turn: 0,
      callId,
      rootCallId: callId,
    },
    tool: approval?.tool,
    phase,
    windowId: approval?.windowId ?? thumbnail?.windowId ?? null,
  }
}

function activityOf(snapshot: HudSnapshot): PipActivity | null {
  const explicit = explicitActivity(snapshot)
  if (explicit !== undefined) return explicit
  return activityFromBroker(snapshot)
}

export function pipActivityForSession(snapshot: HudSnapshot | null, sessionKey: string): PipActivity | null {
  if (snapshot === null) return null
  const activity = activityOf(snapshot)
  if (activity === null) return null
  if (sessionKey !== `dsh:${activity.identity.sessionId}`) return null
  return activity
}

/**
 * Tool off, no live call, or the call belongs to another page: nothing to mount.
 *
 * Completed, failed, and takeover calls are not live. A session missing from
 * the visible recent list belongs to a different page.
 */
export function pipShouldMount(
  enabled: boolean,
  snapshot: HudSnapshot | null,
  sessionKeys: readonly string[],
): boolean {
  return enabled && pipVisibleSession(snapshot, sessionKeys) !== null
}

export function pipVisibleSession(
  snapshot: HudSnapshot | null,
  sessionKeys: readonly string[],
): string | null {
  if (snapshot === null) return null
  for (const key of sessionKeys) {
    const activity = pipActivityForSession(snapshot, key)
    if (activity !== null && pipLivePhase(activity.phase)) return key
  }
  return null
}

export function nextPipPresence(current: PipPresence, live: boolean, instant: boolean): PipPresence {
  if (!live && instant) return 'absent'
  if (!live && current === 'shown') return 'leaving'
  if (!live && current === 'leaving') return 'leaving'
  if (live) return 'shown'
  return 'absent'
}

function actionOf(phase: PipActivityPhase | null | undefined): PipAction {
  if (phase === 'running') return 'running'
  if (phase === 'completed') return 'ok'
  if (phase === 'failed') return 'failed'
  return 'idle'
}

function pointerOf(activity: PipActivity): { x: number; y: number } | null {
  const pointer = activity.pointer
  if (pointer === null || pointer === undefined) return null
  if (typeof pointer.x !== 'number' || typeof pointer.y !== 'number') return null
  if (!Number.isFinite(pointer.x) || !Number.isFinite(pointer.y)) return null
  if (pointer.x < 0 || pointer.x > 1 || pointer.y < 0 || pointer.y > 1) return null
  return { x: pointer.x, y: pointer.y }
}

function emptyToNull(value: string | null | undefined): string | null {
  if (typeof value !== 'string') return null
  const trimmed = value.trim()
  return trimmed === '' ? null : trimmed
}

function frameOf(thumbnail: HudThumbnail, now: number): PipFrame | null {
  if (thumbnail.stale === true) return null
  if (now - thumbnail.capturedAtUnixMs > FRAME_STALE_MS) return null
  if (!(thumbnail.width > 0) || !(thumbnail.height > 0)) return null
  if (!Number.isFinite(thumbnail.width) || !Number.isFinite(thumbnail.height)) return null
  const payload = thumbnail.pngBase64
  if (typeof payload !== 'string' || !PNG_SIGNATURE_BASE64.test(payload)) return null
  const scale = Number.isFinite(thumbnail.scale) && thumbnail.scale > 0 ? thumbnail.scale : 1
  return {
    src: `data:image/png;base64,${payload}`,
    width: thumbnail.width,
    height: thumbnail.height,
    scale,
    capturedAtMs: thumbnail.capturedAtUnixMs,
    stale: false,
  }
}

function previewFrameOf(frame: PipPreviewFrame, now: number): PipFrame | null {
  if (now - frame.capturedAtUnixMs > FRAME_STALE_MS) return null
  if (!(frame.width > 0) || !(frame.height > 0)) return null
  if (!Number.isFinite(frame.width) || !Number.isFinite(frame.height)) return null
  if (!Number.isFinite(frame.scale) || !(frame.scale > 0)) return null
  const payload = frame.jpegBase64
  if (typeof payload !== 'string' || !JPEG_SIGNATURE_BASE64.test(payload)) return null
  return {
    src: `data:image/jpeg;base64,${payload}`,
    width: frame.width,
    height: frame.height,
    scale: frame.scale,
    capturedAtMs: frame.capturedAtUnixMs,
    stale: false,
  }
}

/** The newest still the broker kept for a window, or `null`. */
export function pipStillFor(
  snapshot: PipSnapshot | null,
  sessionId: string,
  windowId: string | null,
): HudThumbnail | null {
  if (snapshot === null) return null
  let newest: HudThumbnail | null = null
  for (const still of snapshot.stills ?? []) {
    if (still.sessionId !== sessionId) continue
    if (windowId !== null && still.windowId !== windowId) continue
    if (newest === null || still.capturedAtUnixMs >= newest.capturedAtUnixMs) newest = still
  }
  return newest
}

/** The app's display name for a window, or `null` when no still carried one. */
export function pipAppNameFor(
  snapshot: PipSnapshot | null,
  sessionId: string,
  windowId: string | null,
): string | null {
  return emptyToNull(pipStillFor(snapshot, sessionId, windowId)?.appName ?? null)
}

/** window id → display name, taken from the stills the broker kept. */
function appNamesFor(snapshot: PipSnapshot, sessionId: string): Map<string, string> {
  const names = new Map<string, string>()
  const sources = [...(snapshot.stills ?? []), ...(snapshot.thumbnails ?? [])].sort(
    (left, right) => right.capturedAtUnixMs - left.capturedAtUnixMs,
  )
  for (const source of sources) {
    if (source.sessionId !== sessionId) continue
    const name = emptyToNull(source.appName)
    if (name !== null && !names.has(source.windowId)) names.set(source.windowId, name)
  }
  return names
}

interface ScopedCard extends PipWindow {
  capturedAtMs: number
  windowId: string
  snapshotId: string | null
}

interface ClaimedScope {
  windowId: string | null
  snapshotId: string | null
}

/**
 * The one card an activity's pointer belongs on.
 *
 * The pointer is one normalized point per *activity*, not per window, so it is
 * attached to the card of the snapshot the activity names; failing that, to the
 * card of the window it names; failing that, to the front card. It is never
 * copied onto every window.
 */
function pointerTarget(cards: ScopedCard[], claimed: ClaimedScope): ScopedCard | undefined {
  if (claimed.snapshotId !== null) {
    const bySnapshot = cards.find((card) => card.snapshotId === claimed.snapshotId)
    if (bySnapshot !== undefined) return bySnapshot
  }
  if (claimed.windowId !== null) {
    return cards.find((card) => card.windowId === claimed.windowId)
  }
  return cards[0]
}

/**
 * Cards for one session, or `null` when this snapshot has no activity for it.
 *
 * A stale or undecodable frame becomes an empty card. It never keeps another
 * window's pixels. Pointer coordinates are taken only from a field the
 * activity itself carries, and only the card that activity names receives
 * them.
 */
export function toPipView(
  snapshot: PipSnapshot | null,
  sessionKey: string,
  now: number = Date.now(),
): PipView | null {
  if (snapshot === null) return null
  const activity = pipActivityForSession(snapshot, sessionKey)
  if (activity === null) return null
  const sessionId = activity.identity.sessionId
  const action = actionOf(activity.phase)
  const names = appNamesFor(snapshot, sessionId)
  const cards: ScopedCard[] = []
  if (Object.prototype.hasOwnProperty.call(snapshot, 'frames')) {
    const newest = new Map<string, PipPreviewFrame>()
    for (const preview of snapshot.frames ?? []) {
      if (preview.sessionId !== sessionId) continue
      const previous = newest.get(preview.windowId)
      if (previous === undefined || preview.capturedAtUnixMs > previous.capturedAtUnixMs) {
        newest.set(preview.windowId, preview)
      }
    }
    for (const preview of newest.values()) {
      const frame = previewFrameOf(preview, now)
      cards.push({
        key: `${preview.clientId}/${preview.sessionId}/${preview.windowId}`,
        appName: names.get(preview.windowId) ?? null,
        windowTitle: null,
        frame,
        pointer: null,
        action,
        actionAtMs: now,
        capturedAtMs: preview.capturedAtUnixMs,
        windowId: preview.windowId,
        // Preview frames carry no snapshot id; the window is their identity.
        snapshotId: null,
      })
    }
  } else {
    const newest = new Map<string, HudThumbnail>()
    for (const thumbnail of snapshot.thumbnails ?? []) {
      if (thumbnail.sessionId !== sessionId) continue
      const previous = newest.get(thumbnail.windowId)
      if (previous === undefined || thumbnail.capturedAtUnixMs > previous.capturedAtUnixMs) {
        newest.set(thumbnail.windowId, thumbnail)
      }
    }
    for (const thumbnail of newest.values()) {
      const frame = frameOf(thumbnail, now)
      cards.push({
        key: `${thumbnail.clientId}/${thumbnail.sessionId}/${thumbnail.windowId}`,
        appName: emptyToNull(thumbnail.appName),
        windowTitle: emptyToNull(thumbnail.windowTitle ?? null),
        frame,
        pointer: null,
        action,
        actionAtMs: now,
        capturedAtMs: thumbnail.capturedAtUnixMs,
        windowId: thumbnail.windowId,
        snapshotId: emptyToNull(thumbnail.snapshotId),
      })
    }
  }
  if (cards.length === 0) {
    cards.push({
      key: `${sessionKey}/pending`,
      appName: null,
      windowTitle: null,
      frame: null,
      pointer: null,
      action,
      actionAtMs: now,
      capturedAtMs: 0,
      windowId: '',
      snapshotId: null,
    })
  }
  cards.sort((left, right) => right.capturedAtMs - left.capturedAtMs)
  const wanted = emptyToNull(activity.windowId ?? null)
  const front =
    wanted === null
      ? cards[0]
      : cards.find((card) => card.windowId === wanted) ?? cards[0]
  const frontKey = front?.key ?? null
  cards.sort((left, right) => {
    if (left.key === frontKey) return -1
    if (right.key === frontKey) return 1
    return right.capturedAtMs - left.capturedAtMs
  })
  const pointer = pointerOf(activity)
  if (pointer !== null) {
    const claimed: ClaimedScope = {
      windowId: wanted,
      snapshotId: emptyToNull(activity.snapshotId ?? null),
    }
    const target = pointerTarget(cards, claimed)
    if (target !== undefined) target.pointer = pointer
  }
  const windows = cards.slice(0, PIP_MAX_CARDS).map((card) => {
    const { capturedAtMs: _captured, windowId: _window, snapshotId: _snapshot, ...window } = card
    return window
  })
  return {
    sessionKey,
    phase: snapshot.phase ?? 'unavailable',
    windows,
    overflow: Math.max(0, cards.length - PIP_MAX_CARDS),
    frontKey,
    updatedAtMs: now,
  }
}

/** `true` when any card already carries a settled ✓/× action. */
export function pipViewSettled(view: PipView | null): boolean {
  if (view === null) return false
  return view.windows.some((card) => card.action === 'ok' || card.action === 'failed')
}

/**
 * The view the fading layer keeps.
 *
 * The layer leaves the moment the call stops being live, so a naive hold would
 * freeze the last `running` view and the ok/failed badge would never paint.
 * The first snapshot naming a terminal phase replaces that view once; every
 * later snapshot loses to the frozen view.
 */
export function pipLeavingView(
  snapshot: PipSnapshot | null,
  sessionKey: string,
  frozen: PipView | null,
  now: number = Date.now(),
): PipView | null {
  const next = toPipView(snapshot, sessionKey, now)
  if (next === null) return frozen
  if (frozen === null) return next
  if (!pipViewSettled(frozen) && pipViewSettled(next)) return next
  return frozen
}

/** How long the fade lasts; a settled badge gets its full 1200 ms first. */
export function pipLeaveDuration(view: PipView | null): number {
  return pipViewSettled(view) ? PIP_BADGE_MS + PIP_LEAVE_MS : PIP_LEAVE_MS
}

/** A double-click resets only when the second release barely moved. */
export function doubleClickResets(movedPx: number, elapsedMs: number): boolean {
  return elapsedMs <= PIP_DOUBLE_CLICK_MS && movedPx <= PIP_DOUBLE_CLICK_SLOP
}
