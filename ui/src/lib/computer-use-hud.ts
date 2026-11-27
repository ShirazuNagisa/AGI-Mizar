/**
 * What the Computer Use floating indicator shows, and how it asks for it.
 *
 * The HUD is a second window on the same kernel page (`?hud=1`). It has no
 * kernel event stream of its own and no state of its own: every 1.5 seconds it
 * asks the shell for the same broker view the settings page reads, and draws
 * the answer as a stack of windows. The mapping from that view to those cards
 * is a pure function, because the interesting part is the rules — which window
 * a card stands for, what it says when the broker never named one, and how the
 * stack folds — and those are worth a test rather than a screenshot.
 *
 * ### Why the cards are built from approvals first
 *
 * `BrokerSnapshot.sessions` says which clients are connected, not what is on
 * screen: a session has a client id and a session id and nothing else. The
 * window being touched is in an approval, where `appBundleId` and `windowId`
 * are the broker's own answer. So a session with a pending approval becomes the
 * approval's card, and a session without one is listed under its client and
 * session id, because pretending to know an application name it never sent
 * would be inventing the very thing this indicator exists to report.
 *
 * ### Where the thumbnail comes from
 *
 * The broker keeps the last PNG it admitted from `get_app_state` — the frame it
 * verified against the approved window — in a bounded in-memory store, and the
 * HUD command returns those frames as `thumbnails` next to the same view the
 * settings page reads (`crates/agi-computer-use/src/thumbnails.rs`,
 * `crates/agi-app/src/computer_use_hud.rs`). A card only draws a frame whose
 * client, session and (when the card names one) window match, and only when the
 * broker still holds the pixels. Anything else — no evidence, an evicted
 * session, a frame the broker marked `stale` because it was too large — is the
 * placeholder, never a stand-in picture from somewhere else.
 */
import type { ComputerUseControlView, ComputerUsePhase } from './computer-use-desktop'

/**
 * The broker phase in words.
 *
 * Kept here rather than imported so this module has no runtime imports: the
 * `node --test` entry point loads `.ts` files directly, and a relative import
 * without an extension is not something Node resolves. The strings are the same
 * ones `computer-use-control-view.ts` uses, and the control page remains the
 * place a new phase is named.
 */
const HUD_PHASE_LABELS: Record<ComputerUsePhase, string> = {
  unavailable: '不可用',
  needs_permissions: '需要权限',
  ready: '就绪',
  awaiting_approval: '等待审批',
  running: '运行中',
  paused: '已暂停',
  takeover: '用户接管',
  recovering: '恢复中',
  stopped: '已停止',
  failed: '失败',
}

/** The phase as a person reads it; "未读取" before the first answer. */
export function hudPhaseLabel(phase: ComputerUsePhase | null): string {
  return phase === null ? '未读取' : HUD_PHASE_LABELS[phase]
}

/** How often the HUD refreshes. Slow enough for a status line, fast enough to
 *  notice an approval appearing. */
export const HUD_POLL_MS = 1500

/** Cards drawn before the stack folds into a "+N" line. The window is sized
 *  for this many. */
export const HUD_MAX_CARDS = 4

/** Where the last profile the HUD was told about is remembered. The page's own
 *  origin, so the main window and the HUD share it. */
export const HUD_PROFILE_STORAGE_KEY = 'agi-mizar.computer-use.hud.profile'

/** One window the broker is looking at, as the HUD draws it. */
export interface HudCard {
  /** Stable across polls, so React reuses the card instead of remounting it. */
  id: string
  /** The application, as the broker named it, or a stand-in. */
  appName: string
  /** The window title if there were one; the window id otherwise. */
  windowTitle: string
  /** The broker phase in words ("等待审批", "运行中"). */
  phase: string
  /** Epoch milliseconds of the last activity, when the broker sent one. */
  updatedAtMs: number | null
  /** A real image, or `null` for the placeholder. Never a stand-in picture. */
  thumbnail: string | null
}

/** A state the HUD has to state in words instead of drawing cards. */
export interface HudNotice {
  title: string
  detail: string
}

/** What is left after folding the stack. */
export interface FoldedHudCards {
  visible: HudCard[]
  /** How many were folded away; `0` when the stack fits. */
  overflow: number
}

/** One frame the broker admitted, as the HUD command serializes it. */
export interface HudThumbnail {
  clientId: string
  sessionId: string
  /** The broker snapshot the frame belongs to. */
  snapshotId: string
  appBundleId: string
  /** The app's display name from the sidecar, when it reported one. */
  appName?: string
  windowId: string
  /** The window's title from the sidecar, when it reported one. */
  windowTitle?: string | null
  /** Pixel size of the capture, and the display scale it was taken at. */
  width: number
  height: number
  scale: number
  /** Base64 PNG, or `null` when the broker dropped the pixels as too large. */
  pngBase64: string | null
  capturedAtUnixMs: number
  /** True when a frame existed but was too large to keep: draw the placeholder. */
  stale: boolean
}

/** The HUD's answer: the broker view, plus the frames for the sessions in it. */
export type HudSnapshot = ComputerUseControlView & { thumbnails?: HudThumbnail[] }

const UNKNOWN_APP = '未知应用'
const UNKNOWN_WINDOW = '未知窗口'

/**
 * The base64 of the PNG signature — the first eight bytes of every real frame.
 *
 * Requiring it is what keeps a truncated field from being drawn as an image:
 * anything the broker did not store as a captured PNG fails this test.
 */
const PNG_SIGNATURE_BASE64 = /^iVBORw0KGgo/

/**
 * The profile the HUD should poll: the one in its URL, else the one it was last
 * told about, else nothing.
 *
 * Nothing is a normal answer, not an error: a HUD opened before an enrollment
 * exists says "未连接" and stays quiet, instead of printing a failure line every
 * 1.5 seconds.
 */
export function hudProfile(search: string, stored: string | null): string | null {
  const fromUrl = nonEmpty(new URLSearchParams(search).get('profile') ?? '')
  if (fromUrl !== null) return fromUrl
  return nonEmpty(stored ?? '')
}

/** Whether a failure string is worth showing verbatim. */
function nonEmpty(text: string): string | null {
  const trimmed = text.trim()
  return trimmed === '' ? null : trimmed
}

/**
 * One broker frame as a data URL, or `null` when it cannot be drawn.
 *
 * Only the broker's own base64 PNG is accepted — a path, a URL or a re-encoded
 * stand-in would be a picture from somewhere other than the verified snapshot,
 * and this indicator is not allowed to show one.
 */
export function hudThumbnailImage(thumbnail: HudThumbnail | null | undefined): string | null {
  if (thumbnail === null || thumbnail === undefined) return null
  if (thumbnail.stale === true) return null
  const payload = thumbnail.pngBase64
  if (typeof payload !== 'string' || !PNG_SIGNATURE_BASE64.test(payload)) return null
  return `data:image/png;base64,${payload}`
}

/**
 * The frame for one card, or `null` for the placeholder.
 *
 * A frame is drawn only for the same client and session as the card, and — when
 * the card knows which window it is about — only for that window. A card that
 * names a window without a frame for it stays a placeholder rather than showing
 * a neighbouring window's pixels.
 */
export function hudCardThumbnail(
  view: HudSnapshot | null,
  owner: { clientId: string; sessionId: string; windowId?: string | null },
): string | null {
  if (view === null) return null
  const forSession = (view.thumbnails ?? []).filter(
    (frame) => frame.clientId === owner.clientId && frame.sessionId === owner.sessionId,
  )
  if (forSession.length === 0) return null
  const windowId = nonEmpty(owner.windowId ?? '')
  const candidates =
    windowId === null ? forSession : forSession.filter((frame) => frame.windowId === windowId)
  if (candidates.length === 0) return null
  const newest = [...candidates].sort((left, right) => right.capturedAtUnixMs - left.capturedAtUnixMs)
  return hudThumbnailImage(newest[0])
}

/**
 * The windows the broker is looking at, newest activity first.
 *
 * Approvals are the window-level cards; sessions that have no approval are the
 * client-level ones. A session whose approval is already a card is not drawn
 * twice — that would report one window as two.
 */

/** The labels a card shows: the sidecar's own words first, ids only as fallback. */
function cardLabels(
  view: HudSnapshot | null,
  owner: { clientId: string; sessionId: string; windowId?: string | null },
  appFallback: string,
  windowFallback: string,
): { appName: string; windowTitle: string } {
  const frame = (view?.thumbnails ?? []).find(
    (entry) =>
      entry.clientId === owner.clientId &&
      entry.sessionId === owner.sessionId &&
      (owner.windowId == null || entry.windowId === owner.windowId),
  )
  return {
    appName: nonEmpty(frame?.appName ?? '') ?? appFallback,
    windowTitle: nonEmpty(frame?.windowTitle ?? '') ?? windowFallback,
  }
}

export function hudCards(view: HudSnapshot | null): HudCard[] {
  if (view === null) return []
  const phase = hudPhaseLabel(view.phase)
  const approvals = view.pendingApprovals.map((approval): HudCard => ({
    id: `approval:${approval.approvalId}`,
    ...cardLabels(
      view,
      { clientId: approval.clientId, sessionId: approval.sessionId, windowId: approval.windowId ?? null },
      nonEmpty(approval.appBundleId ?? '') ?? UNKNOWN_APP,
      nonEmpty(approval.windowId ?? '') ?? UNKNOWN_WINDOW,
    ),
    phase: hudPhaseLabel('awaiting_approval'),
    updatedAtMs: Number.isFinite(approval.createdAtUnixMs) ? approval.createdAtUnixMs : null,
    thumbnail: hudCardThumbnail(view, approval),
  }))
  const approved = new Set(
    view.pendingApprovals.map((approval) => `${approval.clientId}\u0000${approval.sessionId}`),
  )
  const sessions = view.sessions
    .filter((session) => !approved.has(`${session.key.clientId}\u0000${session.key.sessionId}`))
    .map((session): HudCard => ({
      id: `session:${session.key.clientId}:${session.key.sessionId}`,
      ...cardLabels(
        view,
        { clientId: session.key.clientId, sessionId: session.key.sessionId },
        nonEmpty(session.key.clientId) ?? UNKNOWN_APP,
        nonEmpty(session.key.sessionId) ?? UNKNOWN_WINDOW,
      ),
      phase,
      // A session carries when it registered, not when it last did anything;
      // showing that as "recent activity" would be a different claim.
      updatedAtMs: null,
      thumbnail: hudCardThumbnail(view, {
        clientId: session.key.clientId,
        sessionId: session.key.sessionId,
      }),
    }))
  return sortHudCards([...approvals, ...sessions])
}

/**
 * Why there is nothing to stack, in the host's words.
 *
 * A connected profile whose broker is not running is not "no windows yet": the
 * indicator is required to say what is wrong. `status.detail` is the host's own
 * sentence, which is why it is passed through rather than rewritten.
 */
export function hudNotice(view: ComputerUseControlView | null): HudNotice | null {
  if (view === null) return null
  if (!view.status.available) return { title: '不可用', detail: view.status.detail }
  if (!view.status.running) return { title: '未运行', detail: view.status.detail }
  if (!view.status.executionAvailable && view.status.unavailableReason !== null) {
    return { title: '执行不可用', detail: view.status.unavailableReason }
  }
  return null
}

/** Newest first; a card with no timestamp goes last, and ties keep a stable
 *  order so a poll that changes nothing does not shuffle the stack. */
export function sortHudCards(cards: HudCard[]): HudCard[] {
  return [...cards].sort((left, right) => {
    const leftAt = left.updatedAtMs ?? Number.NEGATIVE_INFINITY
    const rightAt = right.updatedAtMs ?? Number.NEGATIVE_INFINITY
    if (leftAt !== rightAt) return rightAt < leftAt ? -1 : 1
    if (left.id === right.id) return 0
    return left.id < right.id ? -1 : 1
  })
}

/** The first `max` cards, and how many were left out. */
export function foldHudCards(cards: HudCard[], max: number = HUD_MAX_CARDS): FoldedHudCards {
  const limit = Math.max(0, Math.floor(max))
  return { visible: cards.slice(0, limit), overflow: Math.max(0, cards.length - limit) }
}

/** "12 秒前", "3 分钟前", "2 小时前", or the date when it is older than a day. */
export function hudRelativeTime(nowMs: number, atMs: number | null): string {
  if (atMs === null || !Number.isFinite(atMs) || !Number.isFinite(nowMs)) return '—'
  const delta = nowMs - atMs
  if (delta < 1000) return '刚刚'
  const seconds = Math.floor(delta / 1000)
  if (seconds < 60) return `${seconds} 秒前`
  const minutes = Math.floor(seconds / 60)
  if (minutes < 60) return `${minutes} 分钟前`
  const hours = Math.floor(minutes / 60)
  if (hours < 24) return `${hours} 小时前`
  const at = new Date(atMs)
  const pad = (value: number): string => String(value).padStart(2, '0')
  return `${pad(at.getMonth() + 1)}-${pad(at.getDate())} ${pad(at.getHours())}:${pad(at.getMinutes())}`
}

/**
 * The failure a person reads, verbatim.
 *
 * The host's own sentences are the useful ones ("Computer Use broker 未运行",
 * "只允许主窗口…"), and the promise of this window is that it says what is
 * wrong instead of showing a plausible-looking "正在查看".
 */
export function hudErrorLine(failure: unknown): string {
  if (typeof failure === 'string') return nonEmpty(failure) ?? '读取 Computer Use 状态失败'
  if (failure instanceof Error) return nonEmpty(failure.message) ?? '读取 Computer Use 状态失败'
  return '读取 Computer Use 状态失败'
}

type Invoke = (command: string, args?: Record<string, unknown>) => Promise<unknown>

function bridge(): Invoke | null {
  const internals = (window as unknown as { __TAURI_INTERNALS__?: { invoke?: unknown } })
    .__TAURI_INTERNALS__
  const invoke = internals?.invoke
  return typeof invoke === 'function' ? (invoke as Invoke) : null
}

async function call<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const invoke = bridge()
  if (invoke === null) throw new Error('仅桌面窗口可用')
  return (await invoke(command, args)) as T
}

/**
 * The broker view, through the command that answers the HUD window.
 *
 * The same answer the settings page reads, plus `thumbnails`: the frames the
 * broker admitted, which this window may draw and which no other window gets.
 */
export function hudSnapshot(profile: string, auditLimit?: number): Promise<HudSnapshot> {
  return call<HudSnapshot>('computer_use_hud_snapshot', { profile, auditLimit })
}

/** Hide the HUD. The window stays alive; showing it is instant afterwards. */
export function hudHide(): Promise<void> {
  return call<void>('computer_use_hud_hide')
}

/** Show the HUD again. */
export function hudShow(): Promise<void> {
  return call<void>('computer_use_hud_show')
}

/** Show it if hidden, hide it if shown. */
export function hudToggle(): Promise<void> {
  return call<void>('computer_use_hud_toggle')
}
