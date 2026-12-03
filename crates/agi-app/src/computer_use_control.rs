#![cfg(target_os = "macos")]

//! Read and control the DSH-owned Computer Use broker from the main window.
//!
//! This is a projection and command adapter, not another owner of Computer Use
//! state. Every command first asks the existing DSH enrollment module whether
//! this exact webview, profile, and broker are the active owned pair, then reads
//! or mutates the broker's own snapshot through `Core`.

use agi_computer_use::protocol::DshCallPointer;
use agi_computer_use::{
    live_preview_store, ApprovalView, AuditSnapshot, AuditTail, BrokerSnapshot, ClientSession,
    ClientSessionKey, ControlState, DshCallActivity, DshCallActivitySnapshot, DshCallIdentity,
    DshCallPhase, HostAck, PreviewFrameView,
};
use agi_core::computer_use::ComputerUseHostStatus;
use serde::Serialize;
use tauri::WebviewWindow;

use crate::computer_use_dsh::{self, ComputerUseDshStatus};

const DEFAULT_AUDIT_LIMIT: usize = 50;
const MAX_AUDIT_LIMIT: usize = 200;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseControlStatus {
    pub available: bool,
    pub enrolled: bool,
    pub running: bool,
    pub detail: String,
    pub execution_available: bool,
    pub unavailable_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseControlView {
    pub profile: Option<String>,
    pub status: ComputerUseControlStatus,
    pub phase: Option<ControlState>,
    pub snapshot: Option<BrokerSnapshot>,
    pub sessions: Vec<ClientSession>,
    pub pending_approvals: Vec<ApprovalView>,
    pub audit_tail: Option<AuditTail>,
    pub audit_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseControlAck {
    pub accepted: bool,
    pub phase: ControlState,
    pub state_epoch: u64,
    pub approval_id: Option<String>,
}

impl From<HostAck> for ComputerUseControlAck {
    fn from(ack: HostAck) -> Self {
        Self {
            accepted: ack.accepted,
            phase: ack.state,
            state_epoch: ack.state_epoch,
            approval_id: ack.approval_id,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseControlActionResponse {
    pub ack: ComputerUseControlAck,
    pub view: ComputerUseControlView,
}

/// The one scoped activity the Agent page may show.
///
/// The broker's phase already serializes in the snake_case form the page
/// contract uses. App/window fields are optional because the broker only includes
/// a target when it has real evidence for that invocation.
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ComputerUseActivityView {
    pub identity: DshCallIdentity,
    pub tool: String,
    pub phase: DshCallPhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_bundle_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    /// Where the running call acted, normalized to the approved window. Absent
    /// for tools without coordinates and for every settled call, so the page
    /// never draws a stale arrow.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pointer: Option<DshCallPointer>,
}

impl ComputerUseActivityView {
    pub(crate) fn from_broker(activity: &DshCallActivity) -> Self {
        Self {
            identity: activity.identity.clone(),
            tool: activity.tool.clone(),
            phase: activity.phase,
            message: activity
                .message
                .as_deref()
                .map(str::trim)
                .filter(|message| !message.is_empty())
                .map(str::to_string),
            percent: activity.percent.filter(|percent| percent.is_finite()),
            app_bundle_id: activity
                .app_bundle_id
                .as_deref()
                .map(str::trim)
                .filter(|app| !app.is_empty())
                .map(str::to_string),
            window_id: activity
                .window_id
                .as_deref()
                .map(str::trim)
                .filter(|window| !window.is_empty())
                .map(str::to_string),
            // The broker already clamps; this is the DTO-level guard so a
            // malformed activity can never reach the picture-in-picture.
            pointer: activity.pointer.filter(|pointer| pointer.is_normalized()),
        }
    }
}

fn valid_activity(activity: &DshCallActivity) -> bool {
    !activity.bridge_owner.client_id.trim().is_empty()
        && !activity.bridge_owner.session_id.trim().is_empty()
        && !activity.identity.session_id.trim().is_empty()
        && activity.identity.turn > 0
        && !activity.identity.call_id.trim().is_empty()
        && !activity.identity.root_call_id.trim().is_empty()
        && !activity.tool.trim().is_empty()
}

const fn activity_priority(phase: DshCallPhase) -> u8 {
    match phase {
        DshCallPhase::Running => 0,
        DshCallPhase::AwaitingApproval => 1,
        DshCallPhase::Completed => 2,
        DshCallPhase::Failed => 3,
        DshCallPhase::Paused => 4,
        DshCallPhase::Takeover => 5,
    }
}

/// Prefer the call that is actually running, then one waiting on approval.
/// Settled/loss phases still render when they are the only scoped activity left.
pub(crate) fn select_activity(activities: &[DshCallActivity]) -> Option<&DshCallActivity> {
    activities
        .iter()
        .filter(|activity| valid_activity(activity))
        .min_by(|left, right| {
            activity_priority(left.phase)
                .cmp(&activity_priority(right.phase))
                .then_with(|| right.identity.turn.cmp(&left.identity.turn))
                .then_with(|| right.identity.session_id.cmp(&left.identity.session_id))
                .then_with(|| right.identity.call_id.cmp(&left.identity.call_id))
                .then_with(|| right.identity.root_call_id.cmp(&left.identity.root_call_id))
        })
}

/// Prefer the activity that explains an active loss-of-control state, then the
/// broker's current actionable invocation when it names one.
///
/// The broker publishes the identity and owner under the same lock that changes
/// approval and takeover state, so this is stronger than sorting a stale list.
pub(crate) fn select_snapshot_activity(
    snapshot: &DshCallActivitySnapshot,
) -> Option<&DshCallActivity> {
    let settled_phase = match snapshot.state {
        ControlState::Takeover => Some(DshCallPhase::Takeover),
        ControlState::Paused => Some(DshCallPhase::Paused),
        _ => None,
    };
    if let Some(phase) = settled_phase {
        // Snapshots are oldest first, so keep the newest real activity instead
        // of letting the generic priority rank an older completed call first.
        if let Some(activity) = snapshot
            .activities
            .iter()
            .rev()
            .find(|activity| valid_activity(activity) && activity.phase == phase)
        {
            return Some(activity);
        }
    }
    if let Some(identity) = snapshot.actionable_identity.as_ref() {
        if let Some(activity) = exact_activity(&snapshot.activities, identity) {
            if matches!(
                activity.phase,
                DshCallPhase::AwaitingApproval | DshCallPhase::Running
            ) && snapshot
                .actionable_owner
                .as_ref()
                .is_none_or(|owner| owner == &activity.bridge_owner)
            {
                return Some(activity);
            }
        }
    }
    select_activity(&snapshot.activities)
}

fn exact_activity<'a>(
    activities: &'a [DshCallActivity],
    identity: &DshCallIdentity,
) -> Option<&'a DshCallActivity> {
    activities
        .iter()
        .find(|activity| valid_activity(activity) && &activity.identity == identity)
}

/// Project only the scoped activity metadata into the existing control DTO.
///
/// No broker-wide approvals, audit records, sessions, or ownership are copied:
/// the synthetic broker snapshot exists only to satisfy the existing page shape.
pub(crate) fn project_activity_control_view(
    profile: &str,
    enrollment_id: &str,
    host: Option<&ComputerUseHostStatus>,
    source: &DshCallActivitySnapshot,
    activity: Option<&DshCallActivity>,
) -> ComputerUseControlView {
    let projected_owner = activity.map(|activity| {
        let client_id = source
            .control_owner
            .as_ref()
            .filter(|owner| *owner == &activity.bridge_owner)
            .or_else(|| {
                source
                    .actionable_owner
                    .as_ref()
                    .filter(|owner| *owner == &activity.bridge_owner)
            })
            .unwrap_or(&activity.bridge_owner)
            .client_id
            .clone();
        ClientSessionKey::new(client_id, &activity.identity.session_id)
    });
    let session = activity.map(|activity| ClientSession {
        key: projected_owner
            .clone()
            .unwrap_or_else(|| ClientSessionKey::new(enrollment_id, &activity.identity.session_id)),
        // The scoped activity snapshot does not expose session-registration
        // epochs; zero means "not carried in this projection", not a guessed
        // broker epoch. The page does not use it for activity ownership.
        registered_epoch: 0,
    });
    let sessions = session.iter().cloned().collect::<Vec<_>>();
    let control_owner = activity
        .filter(|activity| activity.phase == DshCallPhase::Running)
        .and(projected_owner.clone());
    let pending_approvals = match activity {
        Some(activity)
            if activity.phase == DshCallPhase::AwaitingApproval
                && source.actionable_identity.as_ref() == Some(&activity.identity) =>
        {
            source
                .actionable_approval_id
                .as_ref()
                .map(|approval_id| ApprovalView {
                    approval_id: approval_id.clone(),
                    client_id: projected_owner
                        .as_ref()
                        .map(|owner| owner.client_id.clone())
                        .unwrap_or_else(|| enrollment_id.to_string()),
                    session_id: activity.identity.session_id.clone(),
                    tool: activity.tool.clone(),
                    app_bundle_id: activity.app_bundle_id.clone(),
                    window_id: activity.window_id.clone(),
                    // The scoped activity contract carries the real approval ID
                    // and target, but not the broker-wide audit digest/deadline.
                    // The activity surface never displays those fields.
                    action_digest: String::new(),
                    created_at_unix_ms: 0,
                    expires_at_unix_ms: u64::MAX,
                })
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    };
    let snapshot = BrokerSnapshot {
        state: source.state,
        state_epoch: source.state_epoch,
        snapshot_id: None,
        sessions: sessions.clone(),
        approval_count: pending_approvals.len(),
        approvals: pending_approvals.clone(),
        audit: AuditSnapshot::disabled(),
        control_owner,
        input_lease: None,
        active_frames: 0,
    };
    ComputerUseControlView {
        profile: Some(profile.to_string()),
        status: ComputerUseControlStatus {
            available: true,
            enrolled: true,
            running: true,
            detail: "DSH Computer Use activity".to_string(),
            execution_available: host.is_some_and(|host| host.execution_available),
            unavailable_reason: host.and_then(|host| host.unavailable_reason.map(str::to_string)),
        },
        phase: Some(source.state),
        snapshot: Some(snapshot),
        sessions,
        pending_approvals,
        audit_tail: None,
        audit_error: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ControlAction {
    Pause,
    Resume,
    Takeover,
    Stop,
}

impl ControlAction {
    const fn target(self) -> ControlState {
        match self {
            Self::Pause => ControlState::Paused,
            Self::Resume => ControlState::Ready,
            Self::Takeover => ControlState::Takeover,
            Self::Stop => ControlState::Stopped,
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Takeover => "takeover",
            Self::Stop => "stop",
        }
    }
}

fn clamp_audit_limit(limit: Option<usize>) -> usize {
    limit
        .unwrap_or(DEFAULT_AUDIT_LIMIT)
        .clamp(1, MAX_AUDIT_LIMIT)
}

fn control_status(
    status: &ComputerUseDshStatus,
    host: Option<&ComputerUseHostStatus>,
) -> ComputerUseControlStatus {
    ComputerUseControlStatus {
        available: status.available,
        enrolled: status.enrolled,
        running: status.running,
        detail: status.detail.clone(),
        execution_available: host.is_some_and(|host| host.execution_available),
        unavailable_reason: host.and_then(|host| host.unavailable_reason.map(str::to_string)),
    }
}

fn authorize_running(status: &ComputerUseDshStatus, requested_profile: &str) -> Result<(), String> {
    let requested_profile = requested_profile.trim();
    if requested_profile.is_empty() {
        return Err("请选择当前已连接的 DSH profile".to_string());
    }
    if !status.available {
        return Err(format!("Computer Use 未就绪：{}", status.detail));
    }
    if !status.enrolled {
        return Err("所选 DSH profile 没有 Computer Use 托管条目".to_string());
    }
    if !status.running {
        return Err("所选 DSH profile 未拥有正在运行的 Computer Use broker".to_string());
    }
    if status.profile.as_deref() != Some(requested_profile) {
        return Err("Computer Use broker 属于另一个 DSH profile".to_string());
    }
    Ok(())
}

fn authorize_transition(phase: ControlState, action: ControlAction) -> Result<(), String> {
    let target = action.target();
    if phase.can_transition_to(target) {
        Ok(())
    } else {
        Err(format!(
            "Computer Use 不能从 {phase} 执行 {} 到 {target}",
            action.label()
        ))
    }
}

fn project_view(
    status: ComputerUseDshStatus,
    host: Option<&ComputerUseHostStatus>,
    snapshot: Option<BrokerSnapshot>,
    audit_tail: Option<AuditTail>,
    audit_error: Option<String>,
) -> ComputerUseControlView {
    let phase = snapshot.as_ref().map(|snapshot| snapshot.state);
    let sessions = snapshot
        .as_ref()
        .map(|snapshot| snapshot.sessions.clone())
        .unwrap_or_default();
    let pending_approvals = snapshot
        .as_ref()
        .map(|snapshot| snapshot.approvals.clone())
        .unwrap_or_default();
    ComputerUseControlView {
        profile: status.profile.clone(),
        status: control_status(&status, host),
        phase,
        snapshot,
        sessions,
        pending_approvals,
        audit_tail,
        audit_error,
    }
}

fn core() -> Result<&'static std::sync::Arc<agi_core::Core>, String> {
    crate::KERNEL
        .get()
        .ok_or_else(|| "内核尚未启动，Computer Use 控制保持关闭".to_string())
}

async fn status_for(
    webview: &WebviewWindow,
    profile: &str,
) -> Result<ComputerUseDshStatus, String> {
    computer_use_dsh::computer_use_dsh_status(webview.clone(), Some(profile.to_string())).await
}

async fn authorize_control(
    webview: &WebviewWindow,
    profile: &str,
) -> Result<
    (
        ComputerUseDshStatus,
        &'static std::sync::Arc<agi_core::Core>,
    ),
    String,
> {
    let status = status_for(webview, profile).await?;
    authorize_running(&status, profile)?;
    Ok((status, core()?))
}

async fn load_view(
    status: ComputerUseDshStatus,
    core: Option<&std::sync::Arc<agi_core::Core>>,
    audit_limit: usize,
) -> Result<ComputerUseControlView, String> {
    let host = core.map(|core| core.computer_use().status());
    if !status.running {
        return Ok(project_view(status, host.as_ref(), None, None, None));
    }

    let core = core.ok_or_else(|| "内核尚未启动，Computer Use 控制保持关闭".to_string())?;
    let snapshot = core
        .computer_use()
        .snapshot()
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Computer Use broker 没有可读取的 snapshot".to_string())?;
    let (audit_tail, audit_error) = match core.computer_use().audit_tail(audit_limit).await {
        Ok(tail) => (Some(tail), None),
        Err(error) => (None, Some(error.to_string())),
    };
    Ok(project_view(
        status,
        host.as_ref(),
        Some(snapshot),
        audit_tail,
        audit_error,
    ))
}

#[tauri::command]
pub async fn computer_use_control_snapshot(
    webview: WebviewWindow,
    profile: String,
    audit_limit: Option<usize>,
) -> Result<ComputerUseControlView, String> {
    let status = status_for(&webview, &profile).await?;
    load_view(status, crate::KERNEL.get(), clamp_audit_limit(audit_limit)).await
}

/// What the in-page PiP draws: the same broker view as [`computer_use_control_snapshot`],
/// plus redacted JPEG preview frames for the sessions in that view.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUsePipSnapshot {
    #[serde(flatten)]
    view: ComputerUseControlView,
    frames: Vec<PreviewFrameView>,
}

fn pip_preview_frames(view: &ComputerUseControlView) -> Vec<PreviewFrameView> {
    let Some(snapshot) = view.snapshot.as_ref() else {
        return Vec::new();
    };
    let store = live_preview_store();
    let guard = store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    snapshot
        .sessions
        .iter()
        .flat_map(|session| guard.session_frames(&session.key))
        .collect()
}

#[tauri::command]
pub async fn computer_use_pip_snapshot(
    webview: WebviewWindow,
    profile: String,
    audit_limit: Option<usize>,
) -> Result<ComputerUsePipSnapshot, String> {
    let status = status_for(&webview, &profile).await?;
    let view = load_view(status, crate::KERNEL.get(), clamp_audit_limit(audit_limit)).await?;
    let frames = pip_preview_frames(&view);
    // 排查探针：会话卡片只认"活动 + 预览帧"，而这两样在代码模式下最容易悄悄为空。
    // 只写摘要，不写帧内容，代价可以忽略。
    write_pip_probe(&view, frames.len());
    Ok(ComputerUsePipSnapshot { view, frames })
}

/// 把一次快照的关键字段写到 `~/Library/Caches/agi-mizar/cu/pip-debug.json`。
///
/// 会话里的 CU 卡片要同时满足：broker 有本会话的活动、有新鲜的预览帧。
/// 二者缺一前端就静默不画，光看界面分不出是哪一条，这个探针就是为了分清。
fn write_pip_probe(view: &ComputerUseControlView, frame_count: usize) {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let dir = std::path::PathBuf::from(home).join("Library/Caches/agi-mizar/cu");
    let _ = std::fs::create_dir_all(&dir);
    // 会话卡片要同时满足：phase 是活的、有本会话的帧。缺哪一条前端都静默不画，
    // 光看界面分不出来，所以把判定要素落盘。
    let owner = view
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.control_owner.as_ref())
        .map(|key| serde_json::json!({ "clientId": key.client_id, "sessionId": key.session_id }));
    let body = serde_json::json!({
        "writtenAtUnixMs": std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0),
        "phase": format!("{:?}", view.phase),
        "hasSnapshot": view.snapshot.is_some(),
        "frameCount": frame_count,
        "controlOwner": owner,
        "pendingApprovals": view.pending_approvals.len(),
        "sessions": view.sessions.len(),
    });
    let _ = std::fs::write(dir.join("pip-debug.json"), body.to_string());
}

async fn run_control(
    webview: WebviewWindow,
    profile: String,
    action: ControlAction,
    reason: Option<String>,
) -> Result<ComputerUseControlActionResponse, String> {
    let (_, core) = authorize_control(&webview, &profile).await?;
    let before = core
        .computer_use()
        .snapshot()
        .await
        .map_err(|error| error.to_string())?
        .ok_or_else(|| "Computer Use broker 没有可读取的 snapshot".to_string())?;
    authorize_transition(before.state, action)?;

    let ack = match action {
        ControlAction::Pause => core.computer_use().pause(reason).await,
        ControlAction::Resume => core.computer_use().resume(reason).await,
        ControlAction::Takeover => core.computer_use().takeover(reason).await,
        ControlAction::Stop => core.computer_use().stop(reason).await,
    }
    .map_err(|error| error.to_string())?;

    let refreshed = status_for(&webview, &profile).await?;
    let view = load_view(refreshed, Some(core), DEFAULT_AUDIT_LIMIT).await?;
    Ok(ComputerUseControlActionResponse {
        ack: ack.into(),
        view,
    })
}

#[tauri::command]
pub async fn computer_use_control_pause(
    webview: WebviewWindow,
    profile: String,
    reason: Option<String>,
) -> Result<ComputerUseControlActionResponse, String> {
    run_control(webview, profile, ControlAction::Pause, reason).await
}

#[tauri::command]
pub async fn computer_use_control_resume(
    webview: WebviewWindow,
    profile: String,
    reason: Option<String>,
) -> Result<ComputerUseControlActionResponse, String> {
    run_control(webview, profile, ControlAction::Resume, reason).await
}

#[tauri::command]
pub async fn computer_use_control_takeover(
    webview: WebviewWindow,
    profile: String,
    reason: Option<String>,
) -> Result<ComputerUseControlActionResponse, String> {
    run_control(webview, profile, ControlAction::Takeover, reason).await
}

#[tauri::command]
pub async fn computer_use_control_stop(
    webview: WebviewWindow,
    profile: String,
    reason: Option<String>,
) -> Result<ComputerUseControlActionResponse, String> {
    run_control(webview, profile, ControlAction::Stop, reason).await
}

#[tauri::command]
pub async fn computer_use_control_audit_tail(
    webview: WebviewWindow,
    profile: String,
    limit: Option<usize>,
) -> Result<AuditTail, String> {
    let (_, core) = authorize_control(&webview, &profile).await?;
    core.computer_use()
        .audit_tail(clamp_audit_limit(limit))
        .await
        .map_err(|error| error.to_string())
}

/// Take over exactly the DSH invocation displayed by the main Agent page.
///
/// This command intentionally does not read a full broker snapshot first. The
/// broker's scoped takeover is the comparison point; a stale identity fails
/// without falling back to a global cancel. The owner lease keeps profile/runtime
/// changes out while the operation is in flight.
#[tauri::command]
pub async fn computer_use_activity_takeover(
    webview: WebviewWindow,
    identity: DshCallIdentity,
    reason: Option<String>,
) -> Result<ComputerUseControlActionResponse, String> {
    let owner = computer_use_dsh::main_active_computer_use_owner(&webview)
        .await?
        .ok_or_else(|| "当前没有由主窗口持有的 DSH Computer Use broker".to_string())?;
    let core = owner.core();
    let ack = core
        .computer_use()
        .takeover_for(identity.clone(), reason)
        .await
        .map_err(|error| error.to_string())?;
    let host = core.computer_use().status();
    let snapshot = core
        .computer_use()
        .activity_snapshot()
        .ok()
        .flatten()
        .unwrap_or_else(|| DshCallActivitySnapshot {
            state: ack.state,
            state_epoch: ack.state_epoch,
            control_owner: None,
            input_lease: None,
            actionable_owner: None,
            actionable_identity: None,
            actionable_approval_id: None,
            activities: Vec::new(),
        });
    let selected = exact_activity(&snapshot.activities, &identity)
        .or_else(|| select_snapshot_activity(&snapshot))
        .cloned();
    let view = project_activity_control_view(
        owner.profile(),
        owner.enrollment_id(),
        Some(&host),
        &snapshot,
        selected.as_ref(),
    );
    Ok(ComputerUseControlActionResponse {
        ack: ack.into(),
        view,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agi_computer_use::AuditSnapshot;

    fn dsh_status() -> ComputerUseDshStatus {
        ComputerUseDshStatus {
            available: true,
            profile: Some("desktop".to_string()),
            enrolled: true,
            running: true,
            detail: "ready".to_string(),
        }
    }

    fn approval() -> ApprovalView {
        ApprovalView {
            approval_id: "approval-1".to_string(),
            client_id: "client-1".to_string(),
            session_id: "session-1".to_string(),
            tool: "click".to_string(),
            app_bundle_id: Some("com.apple.TextEdit".to_string()),
            window_id: Some("window-1".to_string()),
            action_digest: "digest".to_string(),
            created_at_unix_ms: 10,
            expires_at_unix_ms: 20,
        }
    }

    fn activity(phase: DshCallPhase) -> DshCallActivity {
        activity_for_turn(phase, 4, "call-a")
    }

    fn activity_for_turn(phase: DshCallPhase, turn: u64, call_id: &str) -> DshCallActivity {
        serde_json::from_value(serde_json::json!({
            "identity": {
                "sessionId": "dsh-session-a",
                "turn": turn,
                "callId": call_id,
                "rootCallId": format!("root-{call_id}"),
            },
            "bridgeOwner": {
                "clientId": "enrollment-a",
                "sessionId": "connection-session-a",
            },
            "tool": "computer-use.click",
            "phase": phase,
            "message": "working",
            "percent": 25.0,
            "appBundleId": "com.example.editor",
            "windowId": "window-42",
        }))
        .expect("valid activity fixture")
    }

    fn activity_snapshot(
        activities: Vec<DshCallActivity>,
        state: ControlState,
        actionable: Option<(&DshCallActivity, Option<&str>)>,
    ) -> DshCallActivitySnapshot {
        let actionable_identity = actionable.map(|(activity, _)| &activity.identity);
        let actionable_owner = actionable.map(|(activity, _)| &activity.bridge_owner);
        let approval_id = actionable.and_then(|(_, approval_id)| approval_id);
        serde_json::from_value(serde_json::json!({
            "state": state,
            "stateEpoch": 9,
            "controlOwner": actionable_owner,
            "inputLease": null,
            "actionableOwner": actionable_owner,
            "actionableIdentity": actionable_identity,
            "actionableApprovalId": approval_id,
            "activities": activities,
        }))
        .expect("valid activity snapshot")
    }

    #[test]
    fn control_gate_requires_exact_ready_owned_profile() {
        let status = dsh_status();
        assert!(authorize_running(&status, "desktop").is_ok());

        assert!(authorize_running(&status, "other").is_err());
        assert!(authorize_running(&status, " ").is_err());

        for disabled in [
            ComputerUseDshStatus {
                available: false,
                ..status.clone()
            },
            ComputerUseDshStatus {
                enrolled: false,
                ..status.clone()
            },
            ComputerUseDshStatus {
                running: false,
                ..status.clone()
            },
            ComputerUseDshStatus {
                profile: None,
                ..status.clone()
            },
        ] {
            assert!(authorize_running(&disabled, "desktop").is_err());
        }
    }

    #[test]
    fn command_gate_uses_the_broker_state_machine() {
        assert!(authorize_transition(ControlState::Ready, ControlAction::Pause).is_ok());
        assert!(authorize_transition(ControlState::Running, ControlAction::Pause).is_ok());
        assert!(authorize_transition(ControlState::Paused, ControlAction::Resume).is_ok());
        assert!(authorize_transition(ControlState::Takeover, ControlAction::Resume).is_ok());
        assert!(authorize_transition(ControlState::Running, ControlAction::Takeover).is_ok());
        assert!(authorize_transition(ControlState::Stopped, ControlAction::Resume).is_ok());
        assert!(authorize_transition(ControlState::Stopped, ControlAction::Stop).is_ok());

        assert!(authorize_transition(ControlState::Stopped, ControlAction::Pause).is_err());
        assert!(authorize_transition(ControlState::Unavailable, ControlAction::Takeover).is_err());
        assert!(
            authorize_transition(ControlState::NeedsPermissions, ControlAction::Pause).is_err()
        );
    }

    #[test]
    fn audit_limit_is_bounded() {
        assert_eq!(clamp_audit_limit(None), DEFAULT_AUDIT_LIMIT);
        assert_eq!(clamp_audit_limit(Some(0)), 1);
        assert_eq!(clamp_audit_limit(Some(17)), 17);
        assert_eq!(clamp_audit_limit(Some(usize::MAX)), MAX_AUDIT_LIMIT);
    }

    #[test]
    fn view_exposes_sessions_pending_approvals_phase_and_audit_tail() {
        let approval = approval();
        let snapshot = BrokerSnapshot {
            state: ControlState::AwaitingApproval,
            state_epoch: 7,
            snapshot_id: Some("snapshot-1".to_string()),
            sessions: vec![ClientSession {
                key: agi_computer_use::ClientSessionKey::new("client-1", "session-1"),
                registered_epoch: 6,
            }],
            approval_count: 1,
            approvals: vec![approval.clone()],
            audit: AuditSnapshot::disabled(),
            control_owner: None,
            input_lease: None,
            active_frames: 0,
        };
        let audit = AuditTail {
            persistent: true,
            records: Vec::new(),
            error: None,
        };
        let view = project_view(dsh_status(), None, Some(snapshot), Some(audit), None);

        assert_eq!(view.phase, Some(ControlState::AwaitingApproval));
        assert_eq!(view.sessions.len(), 1);
        assert_eq!(view.pending_approvals, vec![approval]);
        assert!(view.audit_tail.is_some());

        let json = serde_json::to_value(view).unwrap();
        assert_eq!(json["phase"], "awaiting_approval");
        assert_eq!(json["sessions"][0]["key"]["clientId"], "client-1");
        assert_eq!(json["pendingApprovals"][0]["approvalId"], "approval-1");
        assert_eq!(json["auditTail"]["persistent"], true);
        assert_eq!(json["status"]["executionAvailable"], false);
    }

    #[test]
    fn activity_projection_keeps_bare_session_and_running_owner_only() {
        let running = activity(DshCallPhase::Running);
        let snapshot = activity_snapshot(
            vec![running.clone()],
            ControlState::Running,
            Some((&running, None)),
        );
        let view = project_activity_control_view(
            "desktop",
            "enrollment-a",
            None,
            &snapshot,
            Some(&running),
        );
        let snapshot = view.snapshot.as_ref().expect("projected snapshot");
        assert_eq!(view.profile.as_deref(), Some("desktop"));
        assert_eq!(view.phase, Some(ControlState::Running));
        assert_eq!(view.sessions.len(), 1);
        assert_eq!(view.sessions[0].key.client_id, "enrollment-a");
        assert_eq!(view.sessions[0].key.session_id, "dsh-session-a");
        assert_eq!(
            snapshot.control_owner,
            Some(ClientSessionKey::new("enrollment-a", "dsh-session-a"))
        );
        assert!(view.pending_approvals.is_empty());
        assert!(snapshot.approvals.is_empty());

        let completed = activity(DshCallPhase::Completed);
        let completed_snapshot =
            activity_snapshot(vec![completed.clone()], ControlState::Ready, None);
        let completed = project_activity_control_view(
            "desktop",
            "enrollment-a",
            None,
            &completed_snapshot,
            Some(&completed),
        );
        assert!(completed
            .snapshot
            .expect("snapshot")
            .control_owner
            .is_none());
    }

    #[test]
    fn activity_phase_serializes_snake_case() {
        let view = ComputerUseActivityView::from_broker(&activity(DshCallPhase::AwaitingApproval));
        let json = serde_json::to_value(view).unwrap();
        assert_eq!(json["identity"]["sessionId"], "dsh-session-a");
        assert_eq!(json["phase"], "awaiting_approval");
    }

    #[test]
    fn activity_projection_passes_only_a_normalized_pointer() {
        let mut running = activity(DshCallPhase::Running);
        running.pointer = DshCallPointer::normalized(0.25, 0.75);
        let json = serde_json::to_value(ComputerUseActivityView::from_broker(&running)).unwrap();
        assert_eq!(json["pointer"]["x"], 0.25);
        assert_eq!(json["pointer"]["y"], 0.75);

        let mut out_of_window = activity(DshCallPhase::Running);
        out_of_window.pointer = Some(DshCallPointer { x: 2.0, y: -1.0 });
        assert!(
            serde_json::to_value(ComputerUseActivityView::from_broker(&out_of_window))
                .unwrap()
                .get("pointer")
                .is_none()
        );

        let settled = activity(DshCallPhase::Completed);
        assert!(
            serde_json::to_value(ComputerUseActivityView::from_broker(&settled))
                .unwrap()
                .get("pointer")
                .is_none()
        );
    }

    #[test]
    fn awaiting_activity_uses_only_the_real_actionable_approval_id() {
        let awaiting = activity(DshCallPhase::AwaitingApproval);
        let source = activity_snapshot(
            vec![awaiting.clone()],
            ControlState::AwaitingApproval,
            Some((&awaiting, Some("approval-real"))),
        );
        let view = project_activity_control_view(
            "desktop",
            "enrollment-a",
            None,
            &source,
            Some(&awaiting),
        );

        assert_eq!(view.pending_approvals.len(), 1);
        let approval = &view.pending_approvals[0];
        assert_eq!(approval.approval_id, "approval-real");
        assert_eq!(approval.client_id, "enrollment-a");
        assert_eq!(approval.session_id, "dsh-session-a");
        assert_eq!(
            approval.app_bundle_id.as_deref(),
            Some("com.example.editor")
        );
        assert_eq!(approval.window_id.as_deref(), Some("window-42"));
    }

    #[test]
    fn takeover_state_prefers_the_latest_takeover_over_an_older_completed_call() {
        let completed = activity_for_turn(DshCallPhase::Completed, 4, "get-app-state");
        let takeover = activity_for_turn(DshCallPhase::Takeover, 4, "takeover");
        let source = activity_snapshot(
            vec![completed, takeover.clone()],
            ControlState::Takeover,
            None,
        );

        assert_eq!(
            select_snapshot_activity(&source).map(|activity| &activity.identity),
            Some(&takeover.identity)
        );
    }

    #[test]
    fn paused_state_prefers_the_latest_paused_call_over_an_older_completed_call() {
        let completed = activity_for_turn(DshCallPhase::Completed, 4, "get-app-state");
        let paused = activity_for_turn(DshCallPhase::Paused, 4, "paused");
        let source = activity_snapshot(vec![completed, paused.clone()], ControlState::Paused, None);

        assert_eq!(
            select_snapshot_activity(&source).map(|activity| &activity.identity),
            Some(&paused.identity)
        );
    }
}
