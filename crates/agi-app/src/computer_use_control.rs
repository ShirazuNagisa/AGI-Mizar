#![cfg(target_os = "macos")]

//! Read and control the DSH-owned Computer Use broker from the main window.
//!
//! This is a projection and command adapter, not another owner of Computer Use
//! state. Every command first asks the existing DSH enrollment module whether
//! this exact webview, profile, and broker are the active owned pair, then reads
//! or mutates the broker's own snapshot through `Core`.

use agi_computer_use::{
    live_preview_store, ApprovalView, AuditTail, BrokerSnapshot, ClientSession, ControlState,
    HostAck, PreviewFrameView,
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
    Ok(ComputerUsePipSnapshot { view, frames })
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
}
