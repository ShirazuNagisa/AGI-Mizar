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
import type {
  ComputerUseActivityIdentity,
  ComputerUseActivityView,
  ComputerUseApprovalSummary,
  ComputerUseControlView,
  ComputerUsePhase,
} from './computer-use-desktop'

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
  /**
   * The DSH round this frame belongs to. `callId` and `rootCallId` are source
   * metadata and may be absent on an otherwise valid same-round frame.
   */
  identity?: HudThumbnailIdentity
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

export interface HudThumbnailIdentity {
  sessionId: string
  turn: number
  callId?: string | null
  rootCallId?: string | null
}

/** The HUD's answer: the broker view, plus the frames for the sessions in it. */
export type HudSnapshot = ComputerUseControlView & {
  thumbnails?: HudThumbnail[]
  activity?: ComputerUseActivityView | null
}

/** One frame as the Agent-page activity surface can draw it. */
export interface HudThumbnailFrame {
  src: string
  width: number
  height: number
  appName: string | null
  windowTitle: string | null
}

/** The four controls the broker exposes to the main window. */
export type ComputerUseActivityAction = 'pause' | 'resume' | 'takeover' | 'stop'

/** Which controls a real broker state may accept right now. */
export interface ComputerUseActionAvailability {
  pause: boolean
  resume: boolean
  takeover: boolean
  stop: boolean
}

/** The freshness check a read applies before it may paint or schedule again. */
export interface ComputerUseActivityReadGate {
  visible: boolean
  disposed: boolean
  readId: number
  currentReadId: number
  actionPending: boolean
}

const UNKNOWN_APP = '未知应用'
const UNKNOWN_WINDOW = '未知窗口'
const ACTIVITY_PHASES: ReadonlySet<ComputerUseActivityView['phase']> = new Set([
  'awaiting_approval',
  'running',
  'completed',
  'failed',
  'takeover',
  'paused',
])
const ACTIVITY_FRAME_BLOCKED_PHASES: ReadonlySet<ComputerUsePhase> = new Set([
  'unavailable',
  'needs_permissions',
  'paused',
  'takeover',
  'recovering',
  'stopped',
  'failed',
])
const FRAME_PHASES: ReadonlySet<ComputerUsePhase> = new Set([
  'awaiting_approval',
  'running',
])
const PAUSE_PHASES: ReadonlySet<ComputerUsePhase> = new Set([
  'ready',
  'awaiting_approval',
  'running',
  'recovering',
])
const TAKEOVER_PHASES: ReadonlySet<ComputerUsePhase> = new Set([
  'ready',
  'awaiting_approval',
  'running',
  'paused',
])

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

function validActivityIdentity(
  identity: ComputerUseActivityIdentity | null | undefined,
): identity is ComputerUseActivityIdentity {
  if (identity === null || identity === undefined) return false
  if (nonEmpty(identity.sessionId ?? '') === null) return false
  if (!Number.isInteger(identity.turn) || identity.turn <= 0) return false
  if (nonEmpty(identity.callId ?? '') === null) return false
  if (nonEmpty(identity.rootCallId ?? '') === null) return false
  return true
}

function validThumbnailIdentity(
  identity: HudThumbnailIdentity | null | undefined,
): identity is HudThumbnailIdentity {
  if (identity === null || identity === undefined) return false
  if (nonEmpty(identity.sessionId ?? '') === null) return false
  return Number.isInteger(identity.turn) && identity.turn > 0
}

function sameActivityRound(
  identity: HudThumbnailIdentity,
  activity: ComputerUseActivityIdentity,
): boolean {
  return identity.sessionId === activity.sessionId && identity.turn === activity.turn
}

function matchingActivityApproval(
  view: HudSnapshot,
  activity: ComputerUseActivityView,
): boolean {
  const appBundleId = nonEmpty(activity.appBundleId ?? '')
  const windowId = nonEmpty(activity.windowId ?? '')
  return view.pendingApprovals.some(
    (approval) =>
      approval.sessionId === activity.identity.sessionId &&
      (appBundleId === null || approval.appBundleId === appBundleId) &&
      (windowId === null || approval.windowId === windowId),
  )
}

function activityHoldsImage(view: HudSnapshot, activity: ComputerUseActivityView): boolean {
  if (!view.status.available || !view.status.enrolled || !view.status.running) return false
  if (view.phase === null || view.snapshot === null) return false
  if (ACTIVITY_FRAME_BLOCKED_PHASES.has(view.phase)) return false
  const listed = view.snapshot.sessions.some(
    (session) => session.key.sessionId === activity.identity.sessionId,
  )
  if (!listed) return false
  switch (activity.phase) {
    case 'awaiting_approval':
      return matchingActivityApproval(view, activity)
    case 'running':
      return view.snapshot.controlOwner?.sessionId === activity.identity.sessionId
    case 'completed':
      return true
    case 'failed':
    case 'takeover':
    case 'paused':
      return false
  }
}

/**
 * The activity that belongs to one exact DSH session row.
 *
 * The DSH session key includes the engine prefix while the activity identity
 * carries the bare DSH id. An unknown, missing, or differently-shaped identity
 * renders nothing. The caller must not fall back to a page-level card.
 */
export function hudActivityForSession(
  view: HudSnapshot | null,
  sessionKey: string,
): ComputerUseActivityView | null {
  const activity = view?.activity
  if (activity === null || activity === undefined) return null
  if (!validActivityIdentity(activity.identity)) return null
  if (nonEmpty(activity.tool ?? '') === null) return null
  if (!ACTIVITY_PHASES.has(activity.phase)) return null
  if (sessionKey !== `dsh:${activity.identity.sessionId}`) return null
  return activity
}

/**
 * The one screenshot bound to this exact DSH round.
 *
 * A screenshot belongs to the round, not to the later click/type invocation
 * currently named by the card. The frame may therefore carry a different (or
 * missing) source call id as long as session and turn match. When the activity
 * names a target app/window, the frame must name the same target.
 */
export function hudActivityThumbnail(
  view: HudSnapshot | null,
  activity: ComputerUseActivityView,
): HudThumbnailFrame | null {
  if (!validActivityIdentity(activity.identity)) return null
  if (view === null || !activityHoldsImage(view, activity)) return null
  const appBundleId = nonEmpty(activity.appBundleId ?? '')
  const windowId = nonEmpty(activity.windowId ?? '')
  const frame = (view?.thumbnails ?? [])
    .filter((candidate) => {
      if (!validThumbnailIdentity(candidate.identity)) return false
      if (!sameActivityRound(candidate.identity, activity.identity)) return false
      if (appBundleId !== null && candidate.appBundleId !== appBundleId) return false
      if (windowId !== null && candidate.windowId !== windowId) return false
      return true
    })
    .sort((left, right) => right.capturedAtUnixMs - left.capturedAtUnixMs)[0]
  if (frame === undefined) return null
  const src = hudThumbnailImage(frame)
  if (src === null) return null
  if (
    !Number.isFinite(frame.width) ||
    frame.width <= 0 ||
    !Number.isFinite(frame.height) ||
    frame.height <= 0
  ) {
    return null
  }
  return {
    src,
    width: frame.width,
    height: frame.height,
    appName: nonEmpty(frame.appName ?? '') ?? nonEmpty(frame.appBundleId ?? ''),
    windowTitle:
      nonEmpty(frame.windowTitle ?? '') ??
      nonEmpty(frame.windowId ?? '') ??
      null,
  }
}

/** A stable key for expansion state within one DSH round and target. */
export function hudActivityImageKey(activity: ComputerUseActivityView | null): string | null {
  if (activity === null || !validActivityIdentity(activity.identity)) return null
  return JSON.stringify([
    activity.identity.sessionId,
    activity.identity.turn,
    nonEmpty(activity.appBundleId ?? ''),
    nonEmpty(activity.windowId ?? ''),
  ])
}

/**
 * Whether the Agent page has a real local-operation row to show.
 *
 * The row is broker activity, not a DSH session. A broker that is merely
 * "available" with no connected client or pending approval renders nothing.
 */
export function hudActivityVisible(view: HudSnapshot | null): boolean {
  if (view === null) return false
  if (!view.status.available || !view.status.enrolled || !view.status.running) return false
  if (view.phase === null || view.snapshot === null) return false
  switch (view.phase) {
    case 'awaiting_approval':
      return view.pendingApprovals.length > 0
    case 'running':
      return view.snapshot.controlOwner !== null
    case 'paused':
    case 'takeover':
    case 'recovering':
      return true
    default:
      return false
  }
}

/**
 * Whether pixels may be shown at all.
 *
 * Paused, takeover, recovery, stopped/failed, a disconnected profile, or a
 * missing broker snapshot all fail closed. `executionAvailable` is reporting
 * only; the backend remains the authority on whether a control is accepted.
 */
export function hudActivityFramesVisible(view: HudSnapshot | null): boolean {
  if (!hudActivityVisible(view)) return false
  const snapshot = view?.snapshot
  if (snapshot === null || snapshot === undefined) return false
  if (view?.phase === null || view?.phase === undefined) return false
  if (snapshot.state !== view.phase) return false
  if (nonEmpty(view.profile ?? '') === null) return false
  return FRAME_PHASES.has(view.phase)
}

/**
 * Controls that the current state may accept.
 *
 * The returned profile is always `view.profile`; there is no session or turn
 * guess here. A missing profile disables every action even if activity exists.
 */
export function hudActionAvailability(
  view: HudSnapshot | null,
  profile: string = view?.profile ?? '',
): ComputerUseActionAvailability {
  const none = { pause: false, resume: false, takeover: false, stop: false }
  if (view === null) return none
  if (!view.status.available || !view.status.enrolled || !view.status.running) return none
  if (view.phase === null || view.snapshot === null) return none
  const selected = profile.trim()
  if (selected === '' || (view.profile ?? '').trim() !== selected) return none

  return {
    pause: PAUSE_PHASES.has(view.phase),
    resume: view.phase === 'paused' || view.phase === 'takeover',
    takeover: TAKEOVER_PHASES.has(view.phase),
    stop: view.phase !== 'stopped' && view.phase !== 'failed',
  }
}

/** Whether a settled read still owns the right to paint and reschedule. */
export function hudActivityReadApplies(gate: ComputerUseActivityReadGate): boolean {
  return (
    gate.visible &&
    !gate.disposed &&
    !gate.actionPending &&
    gate.readId === gate.currentReadId
  )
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
  return hudThumbnailImage(hudThumbnailForOwner(view, owner))
}

function hudThumbnailForOwner(
  view: HudSnapshot | null,
  owner: {
    clientId: string
    sessionId: string
    appBundleId?: string | null
    windowId?: string | null
  },
  snapshotId?: string | null,
): HudThumbnail | null {
  if (view === null) return null
  const forSession = (view.thumbnails ?? []).filter(
    (frame) => frame.clientId === owner.clientId && frame.sessionId === owner.sessionId,
  )
  if (forSession.length === 0) return null
  const windowId = nonEmpty(owner.windowId ?? '')
  const candidates =
    windowId === null ? forSession : forSession.filter((frame) => frame.windowId === windowId)
  if (candidates.length === 0) return null
  const sameSnapshot =
    snapshotId === undefined || snapshotId === null
      ? candidates
      : candidates.filter((frame) => frame.snapshotId === snapshotId)
  if (sameSnapshot.length === 0) return null
  const appBundleId = nonEmpty(owner.appBundleId ?? '')
  const sameApp =
    appBundleId === null
      ? sameSnapshot
      : sameSnapshot.filter((frame) => frame.appBundleId === appBundleId)
  if (sameApp.length === 0) return null
  return [...sameApp].sort(
    (left, right) => right.capturedAtUnixMs - left.capturedAtUnixMs,
  )[0] ?? null
}

/**
 * The frame for one pending approval, with the metadata needed to preserve its
 * aspect ratio. This is stricter than a HUD card: the approval must still be in
 * this answer, its client/session must still be in the broker snapshot, and a
 * non-null snapshot id must match the frame's snapshot id.
 */
export function hudApprovalThumbnail(
  view: HudSnapshot | null,
  approval: ComputerUseApprovalSummary,
): HudThumbnailFrame | null {
  if (!hudActivityFramesVisible(view)) return null
  const snapshot = view?.snapshot
  if (snapshot === null || snapshot === undefined) return null
  const pending = view?.pendingApprovals.find((entry) => entry.approvalId === approval.approvalId)
  if (
    pending === undefined ||
    pending.clientId !== approval.clientId ||
    pending.sessionId !== approval.sessionId ||
    pending.appBundleId !== approval.appBundleId ||
    pending.windowId !== approval.windowId
  ) {
    return null
  }
  const windowId = nonEmpty(approval.windowId ?? '')
  if (windowId === null) return null
  const appBundleId = nonEmpty(approval.appBundleId ?? '')
  if (appBundleId === null) return null
  const live = snapshot.sessions.some(
    (session) =>
      session.key.clientId === approval.clientId && session.key.sessionId === approval.sessionId,
  )
  if (!live) return null

  const frame = hudThumbnailForOwner(
    view,
    {
      clientId: approval.clientId,
      sessionId: approval.sessionId,
      appBundleId,
      windowId,
    },
    snapshot.snapshotId,
  )
  if (frame === null) return null
  const src = hudThumbnailImage(frame)
  if (src === null) return null
  if (
    !Number.isFinite(frame.width) ||
    frame.width <= 0 ||
    !Number.isFinite(frame.height) ||
    frame.height <= 0
  ) {
    return null
  }
  return {
    src,
    width: frame.width,
    height: frame.height,
    appName: nonEmpty(frame.appName ?? '') ?? nonEmpty(approval.appBundleId ?? ''),
    windowTitle: nonEmpty(frame.windowTitle ?? '') ?? windowId,
  }
}

/**
 * The current control owner's frame, with metadata from that exact frame.
 *
 * A running phase is not enough: the owner must still be present in the broker
 * snapshot, and the frame must belong to the same client, session, and snapshot.
 */
export function hudControlOwnerThumbnail(view: HudSnapshot | null): HudThumbnailFrame | null {
  if (!hudActivityFramesVisible(view) || view?.phase !== 'running') return null
  const snapshot = view?.snapshot
  const owner = snapshot?.controlOwner
  if (snapshot === null || snapshot === undefined || owner === null || owner === undefined) {
    return null
  }
  const live = snapshot.sessions.some(
    (session) =>
      session.key.clientId === owner.clientId && session.key.sessionId === owner.sessionId,
  )
  if (!live) return null

  const frame = hudThumbnailForOwner(
    view,
    {
      clientId: owner.clientId,
      sessionId: owner.sessionId,
    },
    snapshot.snapshotId,
  )
  if (frame === null) return null
  const src = hudThumbnailImage(frame)
  if (src === null) return null
  if (
    !Number.isFinite(frame.width) ||
    frame.width <= 0 ||
    !Number.isFinite(frame.height) ||
    frame.height <= 0
  ) {
    return null
  }
  return {
    src,
    width: frame.width,
    height: frame.height,
    appName: nonEmpty(frame.appName ?? '') ?? nonEmpty(frame.appBundleId ?? ''),
    windowTitle: nonEmpty(frame.windowTitle ?? '') ?? nonEmpty(frame.windowId ?? ''),
  }
}

/**
 * A stable key for the logical surface the expanded image belongs to.
 *
 * Frame refreshes with the same owner do not reset expansion; changing owner or
 * losing the owned frame returns a new value so the caller can collapse it.
 */
export function hudActivityTargetKey(view: HudSnapshot | null): string | null {
  if (view === null || !hudActivityVisible(view)) return null
  if (view.phase === 'awaiting_approval') {
    const approvals = [...view.pendingApprovals].sort(
      (left, right) => right.createdAtUnixMs - left.createdAtUnixMs,
    )
    for (const approval of approvals) {
      if (hudApprovalThumbnail(view, approval) === null) continue
      return JSON.stringify([
        'approval',
        approval.clientId,
        approval.sessionId,
        approval.appBundleId,
        approval.windowId,
      ])
    }
    return null
  }
  if (view.phase === 'running') {
    const owner = view.snapshot?.controlOwner
    const frame = hudControlOwnerThumbnail(view)
    if (owner === null || owner === undefined || frame === null) return null
    return JSON.stringify([
      'running',
      owner.clientId,
      owner.sessionId,
      frame.appName,
      frame.windowTitle,
    ])
  }
  return null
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
export function hudSnapshot(profile: string, auditLimit?: number): Promise<HudSnapshot>
export function hudSnapshot(options?: { auditLimit?: number }): Promise<HudSnapshot | null>
export function hudSnapshot(
  profileOrOptions?: string | { auditLimit?: number },
  auditLimit?: number,
): Promise<HudSnapshot | HudSnapshot | null> {
  const args =
    typeof profileOrOptions === 'string'
      ? { profile: profileOrOptions, auditLimit }
      : profileOrOptions?.auditLimit === undefined
        ? {}
        : { auditLimit: profileOrOptions.auditLimit }
  return call<HudSnapshot | null>('computer_use_hud_snapshot', args)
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
