#![cfg(target_os = "macos")]
//! Broker frames for the in-app Computer Use surfaces.
//!
//! There is deliberately no global window here. Codex's floating preview lives
//! in the agent's own conversation UI and is bound to that thread/turn; the only
//! screen-wide signal is macOS's own screen-sharing indicator, which appears
//! when the preview stream captures a display. A separate always-on-top status
//! window would be visible in every conversation and every Space, which is the
//! opposite of the reference behaviour.
//!
//! This module keeps the snapshot the Agent page's activity card reads and the
//! frame/thumbnail selection used by both in-page surfaces.

use std::collections::HashSet;

use agi_computer_use::{
    ClientSessionKey, DshCallActivity, DshCallIdentity, DshCallPhase, ThumbnailView,
};
use tauri::{AppHandle, WebviewWindow};

use crate::computer_use_control::{
    project_activity_control_view, select_snapshot_activity, ComputerUseActivityView,
};
use crate::computer_use_dsh::main_active_computer_use_owner;

/// The main window, whose URL is the only trustworthy source of the origin.
const MAIN_LABEL: &str = "main";

/// What the HUD draws: the broker view the main window may read, plus the
/// frames the broker itself admitted for the sessions in that view.
///
/// `view` is flattened into the JSON, so the page sees the existing control-view
/// fields plus `thumbnails` and, for the main Agent page, one optional scoped
/// `activity`. The floating indicator never receives an activity projection.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseHudSnapshot {
    #[serde(flatten)]
    view: crate::computer_use_control::ComputerUseControlView,
    thumbnails: Vec<ThumbnailView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<ComputerUseActivityView>,
}

/// The frames that belong to the sessions this view just listed.
///
/// Fail closed twice: no broker snapshot means no frames at all, and a frame is
/// returned only for a client/session the broker named in that same snapshot. A
/// session whose evidence was dropped (paused, disconnected, evicted) therefore
/// draws the placeholder, never a picture from a window nobody is looking at.
#[allow(dead_code)]
fn hud_thumbnails(
    view: &crate::computer_use_control::ComputerUseControlView,
) -> Vec<ThumbnailView> {
    let Some(snapshot) = view.snapshot.as_ref() else {
        return Vec::new();
    };
    let live: HashSet<(&str, &str)> = snapshot
        .sessions
        .iter()
        .map(|session| {
            (
                session.key.client_id.as_str(),
                session.key.session_id.as_str(),
            )
        })
        .collect();
    agi_computer_use::live_thumbnails()
        .into_iter()
        .filter(|thumbnail| {
            live.contains(&(thumbnail.client_id.as_str(), thumbnail.session_id.as_str()))
        })
        .collect()
}

fn thumbnail_matches_round(thumbnail: &ThumbnailView, activity: &DshCallIdentity) -> bool {
    thumbnail.identity.as_ref().is_some_and(|identity| {
        identity.session_id == activity.session_id && identity.turn == activity.turn
    })
}

const fn activity_can_carry_thumbnail(phase: DshCallPhase) -> bool {
    matches!(
        phase,
        DshCallPhase::AwaitingApproval | DshCallPhase::Running | DshCallPhase::Completed
    )
}

fn latest_activity_thumbnail<'a>(
    owner: &ClientSessionKey,
    activity: &DshCallIdentity,
    thumbnails: &'a [ThumbnailView],
) -> Option<&'a ThumbnailView> {
    thumbnails
        .iter()
        .filter(|thumbnail| {
            thumbnail.client_id == owner.client_id
                && thumbnail.session_id == owner.session_id
                && thumbnail_matches_round(thumbnail, activity)
                && !thumbnail.stale
                && thumbnail.png_base64.is_some()
        })
        .max_by_key(|thumbnail| thumbnail.captured_at_unix_ms)
}

/// Add a target only when the broker left real evidence for the same round.
///
/// Brokers that later include `appBundleId`/`windowId` on the activity itself
/// keep those values. Older ones may only have the DSH-scoped thumbnail, which
/// is still exact session/turn evidence rather than a guessed window.
fn enrich_activity_target(
    mut activity: ComputerUseActivityView,
    owner: &ClientSessionKey,
    source: &DshCallActivity,
    thumbnails: &[ThumbnailView],
) -> ComputerUseActivityView {
    if activity.app_bundle_id.is_some() && activity.window_id.is_some() {
        return activity;
    }
    let Some(thumbnail) = latest_activity_thumbnail(owner, &source.identity, thumbnails) else {
        return activity;
    };
    if activity.app_bundle_id.is_none() {
        let app = thumbnail.app_bundle_id.trim();
        if !app.is_empty() {
            activity.app_bundle_id = Some(app.to_string());
        }
    }
    if activity.window_id.is_none() {
        let window = thumbnail.window_id.trim();
        if !window.is_empty() {
            activity.window_id = Some(window.to_string());
        }
    }
    activity
}

/// Frames the main Agent activity may draw.
///
/// Bound to the active enrollment, the same bare DSH session and turn, the
/// selected activity's known app/window, a real PNG, and a non-stale broker
/// record. A raw `ClientSessionKey` alone is never enough.
fn activity_thumbnails(
    owner: &ClientSessionKey,
    activity: &ComputerUseActivityView,
    thumbnails: &[ThumbnailView],
) -> Vec<ThumbnailView> {
    if !activity_can_carry_thumbnail(activity.phase) {
        return Vec::new();
    }
    thumbnails
        .iter()
        .filter(|thumbnail| {
            thumbnail.client_id == owner.client_id
                && thumbnail.session_id == owner.session_id
                && thumbnail_matches_round(thumbnail, &activity.identity)
                && !thumbnail.stale
                && thumbnail.png_base64.is_some()
                && activity
                    .app_bundle_id
                    .as_deref()
                    .is_none_or(|app| thumbnail.app_bundle_id == app)
                && activity
                    .window_id
                    .as_deref()
                    .is_none_or(|window| thumbnail.window_id == window)
        })
        .cloned()
        .collect()
}

async fn main_agent_snapshot(
    webview: WebviewWindow,
) -> Result<Option<ComputerUseHudSnapshot>, String> {
    let Some(owner) = main_active_computer_use_owner(&webview).await? else {
        return Ok(None);
    };
    let core = owner.core();
    let Some(snapshot) = core
        .computer_use()
        .activity_snapshot()
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let Some(selected) = select_snapshot_activity(&snapshot).cloned() else {
        return Ok(None);
    };
    if selected.bridge_owner.client_id != owner.enrollment_id() {
        return Ok(None);
    }

    let live = agi_computer_use::live_thumbnails();
    let activity = enrich_activity_target(
        ComputerUseActivityView::from_broker(&selected),
        &selected.bridge_owner,
        &selected,
        &live,
    );
    let thumbnails = activity_thumbnails(&selected.bridge_owner, &activity, &live);
    let host = core.computer_use().status();
    let view = project_activity_control_view(
        owner.profile(),
        owner.enrollment_id(),
        Some(&host),
        &snapshot,
        Some(&selected),
    );
    Ok(Some(ComputerUseHudSnapshot {
        view,
        thumbnails,
        activity: Some(activity),
    }))
}

/// Read the broker view for the Agent page's activity card.
///
/// The floating indicator is gone: this command only answers the main window,
/// and a profile argument is refused rather than routed to a window that no
/// longer exists.
#[tauri::command]
pub async fn computer_use_hud_snapshot(
    webview: WebviewWindow,
    _app: AppHandle,
    profile: Option<String>,
    _audit_limit: Option<usize>,
) -> Result<Option<ComputerUseHudSnapshot>, String> {
    if profile.is_some() {
        return Err("主窗口读取 Computer Use 快照时不能指定 profile".to_string());
    }
    if webview.label() != MAIN_LABEL {
        return Err("只允许主窗口读取 Computer Use 快照".to_string());
    }
    main_agent_snapshot(webview).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use_control::select_activity;
    use agi_computer_use::{
        AuditSnapshot, BrokerSnapshot, ClientSession, ClientSessionKey, ControlState,
        DshCallActivity, DshCallIdentity, DshCallPhase,
    };
    fn dsh_activity(phase: DshCallPhase, turn: u64, session: &str, call: &str) -> DshCallActivity {
        serde_json::from_value(serde_json::json!({
            "identity": {
                "sessionId": session,
                "turn": turn,
                "callId": call,
                "rootCallId": format!("root-{call}"),
            },
            "bridgeOwner": {
                "clientId": "enrollment-a",
                "sessionId": format!("connection-{session}"),
            },
            "tool": "computer-use.click",
            "phase": phase,
            "message": "progress",
            "percent": 40.0,
            "appBundleId": "com.example.editor",
            "windowId": "window-42",
        }))
        .expect("valid activity fixture")
    }

    #[test]
    fn scoped_activity_selection_prefers_running_then_keeps_settled_phases() {
        let activities = vec![
            dsh_activity(DshCallPhase::Completed, 9, "session-a", "completed"),
            dsh_activity(DshCallPhase::AwaitingApproval, 8, "session-a", "pending"),
            dsh_activity(DshCallPhase::Running, 1, "session-a", "running"),
        ];
        assert_eq!(
            select_activity(&activities).map(|activity| activity.phase),
            Some(DshCallPhase::Running)
        );

        let awaiting = vec![
            dsh_activity(DshCallPhase::Completed, 9, "session-a", "completed"),
            dsh_activity(DshCallPhase::AwaitingApproval, 4, "session-a", "pending"),
        ];
        assert_eq!(
            select_activity(&awaiting).map(|activity| activity.phase),
            Some(DshCallPhase::AwaitingApproval)
        );

        for phase in [
            DshCallPhase::Completed,
            DshCallPhase::Failed,
            DshCallPhase::Paused,
            DshCallPhase::Takeover,
        ] {
            let only = vec![dsh_activity(phase, 2, "session-a", "only")];
            assert_eq!(
                select_activity(&only).map(|activity| activity.phase),
                Some(phase)
            );
        }
    }

    #[test]
    fn activity_wire_shape_uses_snake_case_phase_and_bare_identity() {
        let activity = ComputerUseActivityView::from_broker(&dsh_activity(
            DshCallPhase::AwaitingApproval,
            3,
            "bare-session",
            "call-a",
        ));
        let json = serde_json::to_value(activity).unwrap();
        assert_eq!(json["phase"], "awaiting_approval");
        assert_eq!(json["identity"]["sessionId"], "bare-session");
        assert_eq!(json["identity"]["rootCallId"], "root-call-a");
    }

    fn png_base64() -> String {
        // The PNG signature alone, base64-encoded, padded to a full group.
        "iVBORw0KGgo=".to_string()
    }

    fn view_with_sessions(
        sessions: Vec<(&str, &str)>,
        with_snapshot: bool,
    ) -> crate::computer_use_control::ComputerUseControlView {
        let sessions: Vec<ClientSession> = sessions
            .into_iter()
            .map(|(client_id, session_id)| ClientSession {
                key: ClientSessionKey::new(client_id, session_id),
                registered_epoch: 1,
            })
            .collect();
        let snapshot = with_snapshot.then(|| BrokerSnapshot {
            state: ControlState::Running,
            state_epoch: 3,
            snapshot_id: Some("snapshot-3".to_string()),
            sessions: sessions.clone(),
            approval_count: 0,
            approvals: Vec::new(),
            audit: AuditSnapshot::disabled(),
            control_owner: None,
            input_lease: None,
            active_frames: 0,
        });
        crate::computer_use_control::ComputerUseControlView {
            profile: Some("desktop".to_string()),
            status: crate::computer_use_control::ComputerUseControlStatus {
                available: true,
                enrolled: true,
                running: true,
                detail: "ready".to_string(),
                execution_available: true,
                unavailable_reason: None,
            },
            phase: Some(ControlState::Running),
            snapshot,
            sessions,
            pending_approvals: Vec::new(),
            audit_tail: None,
            audit_error: None,
        }
    }

    fn record_frame(client_id: &str, session_id: &str) -> agi_computer_use::ClientSessionKey {
        use agi_computer_use::ThumbnailCapture;
        let key = agi_computer_use::ClientSessionKey::new(client_id, session_id);
        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.record(
            key.clone(),
            ThumbnailCapture {
                snapshot_id: "snapshot-swift-1".to_string(),
                app_bundle_id: "com.example.editor".to_string(),
                app_name: "TextEdit".into(),
                window_title: None,
                window_id: "1".to_string(),
                width: 1600,
                height: 1200,
                scale: 2.0,
                png_base64: png_base64(),
                captured_at_unix_ms: 1_700_000_000_000,
            },
        );
        key
    }

    fn record_activity_frame(
        client_id: &str,
        session_id: &str,
        identity: DshCallIdentity,
        app_bundle_id: &str,
        window_id: &str,
    ) -> agi_computer_use::ClientSessionKey {
        use agi_computer_use::ThumbnailCapture;
        let key = agi_computer_use::ClientSessionKey::new(client_id, session_id);
        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(guard.record_scoped(
            key.clone(),
            ThumbnailCapture {
                snapshot_id: "snapshot-swift-activity".to_string(),
                app_bundle_id: app_bundle_id.to_string(),
                app_name: "Editor".to_string(),
                window_title: Some("Draft".to_string()),
                window_id: window_id.to_string(),
                width: 1200,
                height: 800,
                scale: 2.0,
                png_base64: png_base64(),
                captured_at_unix_ms: 1_700_000_000_500,
            },
            Some(identity),
        ));
        key
    }

    #[test]
    fn hud_frames_follow_the_sessions_the_broker_lists() {
        let listed = record_frame("hud-test-client", "hud-test-session");
        let other = record_frame("hud-test-other", "hud-test-other");

        let view = view_with_sessions(vec![("hud-test-client", "hud-test-session")], true);
        let frames = hud_thumbnails(&view);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].client_id, listed.client_id);
        assert_eq!(frames[0].session_id, listed.session_id);
        assert_eq!(frames[0].png_base64.as_deref(), Some(png_base64().as_str()));

        // The page reads one flattened object: the control view's own fields,
        // plus the frames, exactly as `computer_use_hud_snapshot` answers.
        let answer = ComputerUseHudSnapshot {
            view,
            thumbnails: frames,
            activity: None,
        };
        let json = serde_json::to_value(&answer).expect("wire form");
        assert_eq!(json["profile"], "desktop");
        assert_eq!(json["phase"], "running");
        assert_eq!(json["sessions"][0]["key"]["clientId"], "hud-test-client");
        assert_eq!(json["thumbnails"][0]["clientId"], "hud-test-client");
        assert_eq!(json["thumbnails"][0]["pngBase64"], png_base64());
        assert_eq!(json["thumbnails"][0]["stale"], false);
        assert!(json.get("view").is_none());

        // Fail closed: no broker snapshot, no frames.
        let without = view_with_sessions(vec![("hud-test-client", "hud-test-session")], false);
        assert!(hud_thumbnails(&without).is_empty());

        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove_session(&listed);
        guard.remove_session(&other);
        // Other tests may be holding their own sessions in the same store;
        // only these two are this test's business.
        let remaining = guard.snapshot();
        assert!(remaining.iter().all(
            |frame| frame.client_id != "hud-test-client" && frame.client_id != "hud-test-other"
        ));
    }

    #[test]
    fn a_frame_for_a_session_the_broker_did_not_list_is_not_shown() {
        let recorded = record_frame("hud-test-stale", "hud-test-stale");
        let view = view_with_sessions(vec![], true);
        assert!(hud_thumbnails(&view).is_empty());

        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove_session(&recorded);
        let remaining = guard.snapshot();
        assert!(remaining
            .iter()
            .all(|frame| frame.client_id != "hud-test-stale"));
    }

    #[test]
    fn main_activity_frames_require_bound_session_turn_and_target() {
        let identity = DshCallIdentity {
            session_id: "dsh-activity-session".to_string(),
            turn: 7,
            call_id: "call-a".to_string(),
            root_call_id: "root-a".to_string(),
        };
        let recorded = record_activity_frame(
            "enrollment-a",
            "connection-session",
            identity.clone(),
            "com.example.editor",
            "window-42",
        );
        let activity = ComputerUseActivityView {
            identity,
            tool: "computer-use.click".to_string(),
            phase: DshCallPhase::Running,
            message: None,
            percent: None,
            app_bundle_id: Some("com.example.editor".to_string()),
            window_id: Some("window-42".to_string()),
            pointer: None,
        };
        let live = agi_computer_use::live_thumbnails();
        let owner = ClientSessionKey::new("enrollment-a", "connection-session");
        assert_eq!(activity_thumbnails(&owner, &activity, &live).len(), 1);
        assert!(activity_thumbnails(
            &ClientSessionKey::new("enrollment-b", "connection-session"),
            &activity,
            &live
        )
        .is_empty());
        assert!(activity_thumbnails(
            &ClientSessionKey::new("enrollment-a", "other-connection"),
            &activity,
            &live
        )
        .is_empty());

        let wrong_turn = ComputerUseActivityView {
            identity: DshCallIdentity {
                turn: 8,
                ..activity.identity.clone()
            },
            ..activity.clone()
        };
        assert!(activity_thumbnails(&owner, &wrong_turn, &live).is_empty());

        let wrong_window = ComputerUseActivityView {
            window_id: Some("window-99".to_string()),
            ..activity.clone()
        };
        assert!(activity_thumbnails(&owner, &wrong_window, &live).is_empty());

        let paused = ComputerUseActivityView {
            phase: DshCallPhase::Paused,
            ..activity
        };
        assert!(activity_thumbnails(&owner, &paused, &live).is_empty());

        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove_session(&recorded);
    }
}
