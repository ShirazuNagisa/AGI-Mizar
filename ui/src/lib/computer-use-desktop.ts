/**
 * Desktop-shell access for DSH Computer Use enrollment.
 *
 * This is deliberately separate from the kernel API: enrollment writes are a
 * host-side decision and must never be exposed through the agent HTTP surface.
 */
import { shellAvailable } from '../shell'
import { desktopPlatform } from '../platform'
import type { ComputerUseAppApprovalLevel } from './computer-use-app-approvals'

export interface ComputerUseDshStatus {
  available: boolean
  profile: string | null
  enrolled: boolean
  running: boolean
  detail: string
}

export type ComputerUsePhase =
  | 'unavailable'
  | 'needs_permissions'
  | 'ready'
  | 'awaiting_approval'
  | 'running'
  | 'paused'
  | 'takeover'
  | 'recovering'
  | 'stopped'
  | 'failed'

export interface ComputerUseControlStatus {
  available: boolean
  enrolled: boolean
  running: boolean
  detail: string
  executionAvailable: boolean
  unavailableReason: string | null
}

export interface ComputerUseClientSessionKey {
  clientId: string
  sessionId: string
}

export interface ComputerUseClientSession {
  key: ComputerUseClientSessionKey
  registeredEpoch: number
}

export interface ComputerUseApprovalSummary {
  approvalId: string
  clientId: string
  sessionId: string
  tool: string
  appBundleId: string | null
  windowId: string | null
  actionDigest: string
  createdAtUnixMs: number
  expiresAtUnixMs: number
}

export interface ComputerUseAuditRecord {
  timestampUnixMs: number
  kind: string
  clientId: string | null
  sessionId: string | null
  appBundleId: string | null
  windowId: string | null
  tool: string | null
  result: string
  errorCode: string | null
  actionDigest: string | null
  protocolFingerprint: string | null
}

export interface ComputerUseAuditTail {
  persistent: boolean
  records: ComputerUseAuditRecord[]
  error: string | null
}

export interface ComputerUseBrokerSnapshot {
  state: ComputerUsePhase
  stateEpoch: number
  snapshotId: string | null
  sessions: ComputerUseClientSession[]
  approvalCount: number
  approvals: ComputerUseApprovalSummary[]
  controlOwner: ComputerUseClientSessionKey | null
  inputLease: ComputerUseClientSessionKey | null
  activeFrames: number
}

export interface ComputerUseControlView {
  profile: string | null
  status: ComputerUseControlStatus
  phase: ComputerUsePhase | null
  snapshot: ComputerUseBrokerSnapshot | null
  sessions: ComputerUseClientSession[]
  pendingApprovals: ComputerUseApprovalSummary[]
  auditTail: ComputerUseAuditTail | null
  auditError: string | null
}

export interface ComputerUseControlAck {
  accepted: boolean
  phase: ComputerUsePhase
  stateEpoch: number
  approvalId: string | null
}

export interface ComputerUseControlActionResponse {
  ack: ComputerUseControlAck
  view: ComputerUseControlView
}

export interface ComputerUseActivityIdentity {
  sessionId: string
  turn: number
  callId: string
  rootCallId: string
}

export type ComputerUseActivityPhase =
  | 'awaiting_approval'
  | 'running'
  | 'completed'
  | 'failed'
  | 'takeover'
  | 'paused'

export interface ComputerUseActivityView {
  identity: ComputerUseActivityIdentity
  tool: string
  phase: ComputerUseActivityPhase
  message?: string | null
  percent?: number | null
  appBundleId?: string | null
  windowId?: string | null
  /** Where a running coordinate call acted, normalized to 0..1 in the window. */
  pointer?: { x: number; y: number } | null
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

export function computerUseDshDesktopAvailable(): boolean {
  return desktopPlatform() === 'macos' && shellAvailable()
}

/** Read-only status for one profile, or the host's default profile. */
export function computerUseDshStatus(profile: string | null): Promise<ComputerUseDshStatus> {
  return call<ComputerUseDshStatus>('computer_use_dsh_status', { profile })
}

/** Write the managed DSH entry. The host must still confirm and enforce gating. */
export function computerUseDshConfigure(
  profile: string,
  enabled: boolean,
): Promise<ComputerUseDshStatus> {
  return call<ComputerUseDshStatus>('computer_use_dsh_configure', { profile, enabled })
}

/** Whether the host will stop asking for sessions it already approved. */
export interface ComputerUseSessionApproval {
  enabled: boolean
}

/**
 * Read the "stop asking within this session" switch.
 *
 * The host is the only writer, and the answered state is the stored
 * preference: the memory-only set of approved sessions is never exposed.
 */
export function computerUseSessionApprovalGet(): Promise<ComputerUseSessionApproval> {
  return call<ComputerUseSessionApproval>('computer_use_session_approval_get')
}

/**
 * Turn the switch on or off. The host rejects turning it on while computer use
 * itself is off, and turning it off clears the in-memory approvals at once.
 */
export function computerUseSessionApprovalSet(
  enabled: boolean,
): Promise<ComputerUseSessionApproval> {
  return call<ComputerUseSessionApproval>('computer_use_session_approval_set', { enabled })
}

/** Whether every call still shows the native confirmation. */
export interface ComputerUseAskEachCall {
  enabled: boolean
}

/** Read the "ask before every Computer Use call" switch. */
export function computerUseAskEachCallGet(): Promise<ComputerUseAskEachCall> {
  return call<ComputerUseAskEachCall>('computer_use_ask_each_call_get')
}

/**
 * Turn the switch on or off. The host reads it per request, so the next call
 * follows the new value without a restart.
 */
export function computerUseAskEachCallSet(enabled: boolean): Promise<ComputerUseAskEachCall> {
  return call<ComputerUseAskEachCall>('computer_use_ask_each_call_set', { enabled })
}

/**
 * The stored per-app approvals, `tools.computerUseAppApprovals` as a bundle id
 * → level map. The host answers with the map so the page never reconstructs it
 * from a write it did not see.
 */
export interface ComputerUseAppApprovalsView {
  approvals: Record<string, ComputerUseAppApprovalLevel>
}

/** Read every stored per-app approval. */
export function computerUseAppApprovalsGet(): Promise<ComputerUseAppApprovalsView> {
  return call<ComputerUseAppApprovalsView>('computer_use_app_approvals_get')
}

/**
 * Drop one bundle id from the stored map and answer with the new map.
 *
 * Revoking is a delete, not a write of "never": the next operation of that app
 * asks once again, exactly like an app that was never approved. The host owns
 * the delete so an unknown bundle id cannot create an entry.
 */
export function computerUseAppApprovalsRevoke(
  bundleId: string,
): Promise<ComputerUseAppApprovalsView> {
  return call<ComputerUseAppApprovalsView>('computer_use_app_approval_clear', { bundleId })
}

/**
 * The app's display name for one bundle id, or null when there is none.
 *
 * The approval list only needs this for apps the operator already acted on, so
 * a failure reads as "show the bundle id" instead of an error.
 */
export async function computerUseAppName(bundleId: string): Promise<string | null> {
  try {
    const name = await call<string | null>('computer_use_app_name', { bundleId })
    return typeof name === 'string' && name.trim() !== '' ? name : null
  } catch {
    return null
  }
}

/** One bundle id's icon as a data URI, through the same command the transcript uses. */
export async function computerUseAppIcon(bundleId: string): Promise<string | null> {
  try {
    const bytes = await call<number[] | null>('computer_use_app_icon', { bundleId })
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

/** Read the broker-owned snapshot and its metadata-only audit tail. */
export function computerUseControlSnapshot(
  profile: string,
  auditLimit?: number,
): Promise<ComputerUseControlView> {
  return call<ComputerUseControlView>('computer_use_control_snapshot', {
    profile,
    auditLimit,
  })
}

function controlAction(
  command:
    | 'computer_use_control_pause'
    | 'computer_use_control_resume'
    | 'computer_use_control_takeover'
    | 'computer_use_control_stop',
  profile: string,
  reason?: string,
): Promise<ComputerUseControlActionResponse> {
  return call<ComputerUseControlActionResponse>(command, {
    profile,
    reason,
  })
}

export function computerUseControlPause(
  profile: string,
  reason?: string,
): Promise<ComputerUseControlActionResponse> {
  return controlAction('computer_use_control_pause', profile, reason)
}

export function computerUseControlResume(
  profile: string,
  reason?: string,
): Promise<ComputerUseControlActionResponse> {
  return controlAction('computer_use_control_resume', profile, reason)
}

export function computerUseControlTakeover(
  profile: string,
  reason?: string,
): Promise<ComputerUseControlActionResponse> {
  return controlAction('computer_use_control_takeover', profile, reason)
}

/**
 * Take over only the displayed activity.
 *
 * The host must compare this identity with its live activity before changing
 * the broker. The frontend never substitutes a profile-wide control here.
 */
export function computerUseActivityTakeover(
  identity: ComputerUseActivityIdentity,
  reason?: string,
): Promise<ComputerUseControlActionResponse> {
  return call<ComputerUseControlActionResponse>('computer_use_activity_takeover', {
    identity,
    reason,
  })
}

export function computerUseControlStop(
  profile: string,
  reason?: string,
): Promise<ComputerUseControlActionResponse> {
  return controlAction('computer_use_control_stop', profile, reason)
}

export function computerUseControlAuditTail(
  profile: string,
  limit?: number,
): Promise<ComputerUseAuditTail> {
  return call<ComputerUseAuditTail>('computer_use_control_audit_tail', {
    profile,
    limit,
  })
}
