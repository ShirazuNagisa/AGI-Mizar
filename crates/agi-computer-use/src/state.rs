use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::audit::AuditSnapshot;

/// User-visible Computer Use state. Wire spelling is stable snake_case.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlState {
    Unavailable,
    NeedsPermissions,
    Ready,
    AwaitingApproval,
    Running,
    Paused,
    Takeover,
    Recovering,
    Stopped,
    Failed,
}

impl ControlState {
    pub const ALL: [Self; 10] = [
        Self::Unavailable,
        Self::NeedsPermissions,
        Self::Ready,
        Self::AwaitingApproval,
        Self::Running,
        Self::Paused,
        Self::Takeover,
        Self::Recovering,
        Self::Stopped,
        Self::Failed,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unavailable => "unavailable",
            Self::NeedsPermissions => "needs_permissions",
            Self::Ready => "ready",
            Self::AwaitingApproval => "awaiting_approval",
            Self::Running => "running",
            Self::Paused => "paused",
            Self::Takeover => "takeover",
            Self::Recovering => "recovering",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }

    pub const fn is_loss_of_control(self) -> bool {
        matches!(
            self,
            Self::Paused | Self::Takeover | Self::Recovering | Self::Stopped | Self::Failed
        )
    }

    pub fn can_transition_to(self, to: Self) -> bool {
        if self == to {
            return true;
        }
        if matches!(to, Self::Stopped | Self::Failed) {
            return true;
        }
        matches!(
            (self, to),
            (Self::Unavailable, Self::NeedsPermissions)
                | (Self::NeedsPermissions, Self::Unavailable)
                | (Self::NeedsPermissions, Self::Ready)
                | (Self::Ready, Self::NeedsPermissions)
                | (
                    Self::Ready,
                    Self::AwaitingApproval | Self::Paused | Self::Takeover | Self::Recovering
                )
                | (
                    Self::AwaitingApproval,
                    Self::Ready | Self::Running | Self::Paused | Self::Takeover | Self::Recovering
                )
                | (
                    Self::Running,
                    Self::Ready
                        | Self::AwaitingApproval
                        | Self::Paused
                        | Self::Takeover
                        | Self::Recovering
                )
                | (
                    Self::Paused,
                    Self::Ready
                        | Self::AwaitingApproval
                        | Self::Running
                        | Self::Takeover
                        | Self::Recovering
                )
                | (
                    Self::Takeover,
                    Self::Ready | Self::AwaitingApproval | Self::Recovering
                )
                | (Self::Stopped, Self::Ready)
                | (Self::Recovering, Self::NeedsPermissions | Self::Ready)
        )
    }

    pub const fn cleanup_on_entry(self) -> CleanupPlan {
        match self {
            Self::Ready | Self::NeedsPermissions => CleanupPlan {
                revoke_approvals: true,
                release_input_lease: true,
                restore_clipboard: false,
                invalidate_epochs: true,
                clear_sessions: false,
                clear_frames: false,
                stop_sidecar: false,
            },
            Self::Paused | Self::Takeover => CleanupPlan {
                revoke_approvals: true,
                release_input_lease: true,
                restore_clipboard: true,
                invalidate_epochs: true,
                clear_sessions: false,
                clear_frames: true,
                stop_sidecar: false,
            },
            Self::Recovering => CleanupPlan {
                revoke_approvals: true,
                release_input_lease: true,
                restore_clipboard: true,
                invalidate_epochs: true,
                clear_sessions: true,
                clear_frames: true,
                stop_sidecar: true,
            },
            Self::Stopped | Self::Failed => CleanupPlan {
                revoke_approvals: true,
                release_input_lease: true,
                restore_clipboard: true,
                invalidate_epochs: true,
                clear_sessions: true,
                clear_frames: true,
                stop_sidecar: true,
            },
            Self::Unavailable | Self::AwaitingApproval | Self::Running => CleanupPlan::none(),
        }
    }
}

impl fmt::Display for ControlState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Concrete cleanup work produced by a transition. The actor applies the
/// sidecar-facing booleans; the state itself performs the pure resets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CleanupPlan {
    pub revoke_approvals: bool,
    pub release_input_lease: bool,
    pub restore_clipboard: bool,
    pub invalidate_epochs: bool,
    pub clear_sessions: bool,
    pub clear_frames: bool,
    pub stop_sidecar: bool,
}

impl CleanupPlan {
    pub const fn none() -> Self {
        Self {
            revoke_approvals: false,
            release_input_lease: false,
            restore_clipboard: false,
            invalidate_epochs: false,
            clear_sessions: false,
            clear_frames: false,
            stop_sidecar: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TransitionOutcome {
    pub from: ControlState,
    pub to: ControlState,
    pub cleanup: CleanupPlan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("illegal state transition: {from} -> {to}")]
pub struct StateTransitionError {
    pub from: ControlState,
    pub to: ControlState,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientSessionKey {
    pub client_id: String,
    pub session_id: String,
}

impl ClientSessionKey {
    pub fn new(client_id: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            session_id: session_id.into(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClientSession {
    pub key: ClientSessionKey,
    pub registered_epoch: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalRecord {
    pub approval_id: String,
    pub owner: ClientSessionKey,
    pub tool: String,
    #[serde(default)]
    pub arguments: Value,
    pub app_bundle_id: Option<String>,
    pub window_id: Option<String>,
    pub snapshot_id: Option<String>,
    pub state_epoch: u64,
    pub action_digest: String,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

/// Host/UI-facing approval metadata. It deliberately excludes the Agent
/// request payload and any text copied from the target application.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalView {
    pub approval_id: String,
    pub client_id: String,
    pub session_id: String,
    pub tool: String,
    pub app_bundle_id: Option<String>,
    pub window_id: Option<String>,
    pub action_digest: String,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

impl From<&ApprovalRecord> for ApprovalView {
    fn from(approval: &ApprovalRecord) -> Self {
        Self {
            approval_id: approval.approval_id.clone(),
            client_id: approval.owner.client_id.clone(),
            session_id: approval.owner.session_id.clone(),
            tool: approval.tool.clone(),
            app_bundle_id: approval.app_bundle_id.clone(),
            window_id: approval.window_id.clone(),
            action_digest: approval.action_digest.clone(),
            created_at_unix_ms: approval.created_at_unix_ms,
            expires_at_unix_ms: approval.expires_at_unix_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BrokerSnapshot {
    pub state: ControlState,
    pub state_epoch: u64,
    pub snapshot_id: Option<String>,
    pub sessions: Vec<ClientSession>,
    pub approval_count: usize,
    pub approvals: Vec<ApprovalView>,
    pub audit: AuditSnapshot,
    pub control_owner: Option<ClientSessionKey>,
    pub input_lease: Option<ClientSessionKey>,
    pub active_frames: usize,
}

/// All mutable control state owned by [`crate::BrokerActor`].
#[derive(Debug)]
pub struct BrokerState {
    state: ControlState,
    state_epoch: u64,
    snapshot_id: Option<String>,
    sessions: HashMap<ClientSessionKey, ClientSession>,
    session_epochs: HashMap<ClientSessionKey, u64>,
    session_snapshots: HashMap<ClientSessionKey, String>,
    /// The epoch the sidecar minted for the snapshot this session last read.
    ///
    /// The broker keeps its own Agent-visible epoch, but actions are executed by
    /// the sidecar, which validates the epoch it issued itself. Forwarding the
    /// broker epoch there makes every action look stale, so the two namespaces
    /// are tracked separately.
    session_sidecar_epochs: HashMap<ClientSessionKey, u64>,
    approvals: HashMap<String, ApprovalRecord>,
    control_owner: Option<ClientSessionKey>,
    input_lease: Option<ClientSessionKey>,
    clipboard_restore_token: Option<String>,
    active_frames: usize,
}

impl BrokerState {
    pub fn new(state: ControlState) -> Self {
        Self {
            state,
            state_epoch: 1,
            snapshot_id: None,
            sessions: HashMap::new(),
            session_epochs: HashMap::new(),
            session_snapshots: HashMap::new(),
            session_sidecar_epochs: HashMap::new(),
            approvals: HashMap::new(),
            control_owner: None,
            input_lease: None,
            clipboard_restore_token: None,
            active_frames: 0,
        }
    }

    pub fn state(&self) -> ControlState {
        self.state
    }

    pub fn state_epoch(&self) -> u64 {
        self.state_epoch
    }

    pub fn snapshot_id(&self) -> Option<&str> {
        self.snapshot_id.as_deref()
    }

    pub fn control_owner(&self) -> Option<&ClientSessionKey> {
        self.control_owner.as_ref()
    }

    pub fn input_lease(&self) -> Option<&ClientSessionKey> {
        self.input_lease.as_ref()
    }

    pub fn approvals(&self) -> &HashMap<String, ApprovalRecord> {
        &self.approvals
    }

    pub fn sessions(&self) -> &HashMap<ClientSessionKey, ClientSession> {
        &self.sessions
    }

    pub fn register_session(&mut self, key: ClientSessionKey) {
        self.sessions.entry(key.clone()).or_insert(ClientSession {
            key: key.clone(),
            registered_epoch: self.state_epoch,
        });
        self.session_epochs.entry(key.clone()).or_insert(1);
    }

    pub fn has_session(&self, key: &ClientSessionKey) -> bool {
        self.sessions.contains_key(key)
    }

    pub fn insert_approval(&mut self, approval: ApprovalRecord) {
        self.approvals
            .insert(approval.approval_id.clone(), approval);
    }

    pub fn approval(&self, approval_id: &str) -> Option<&ApprovalRecord> {
        self.approvals.get(approval_id)
    }

    pub fn remove_approval(&mut self, approval_id: &str) -> Option<ApprovalRecord> {
        self.approvals.remove(approval_id)
    }

    pub fn remove_approvals_for(&mut self, owner: &ClientSessionKey) -> Vec<ApprovalRecord> {
        let ids: Vec<String> = self
            .approvals
            .values()
            .filter(|approval| &approval.owner == owner)
            .map(|approval| approval.approval_id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|id| self.approvals.remove(&id))
            .collect()
    }

    pub fn remove_session(&mut self, key: &ClientSessionKey) {
        self.sessions.remove(key);
        self.session_epochs.remove(key);
        self.session_snapshots.remove(key);
        self.session_sidecar_epochs.remove(key);
        if self.control_owner.as_ref() == Some(key) {
            self.control_owner = None;
        }
        if self.input_lease.as_ref() == Some(key) {
            self.input_lease = None;
        }
        if self.control_owner.is_none() {
            self.clipboard_restore_token = None;
            self.snapshot_id = None;
        }
    }

    pub fn take_control(&mut self, key: ClientSessionKey) {
        self.control_owner = Some(key);
    }

    pub fn acquire_input_lease(&mut self, key: ClientSessionKey) {
        self.input_lease = Some(key);
    }

    pub fn set_clipboard_restore_token(&mut self, token: impl Into<String>) {
        self.clipboard_restore_token = Some(token.into());
    }

    pub fn clipboard_restore_token(&self) -> Option<&str> {
        self.clipboard_restore_token.as_deref()
    }

    pub fn increment_frames(&mut self) {
        self.active_frames += 1;
    }

    pub fn transition_to(
        &mut self,
        to: ControlState,
    ) -> Result<TransitionOutcome, StateTransitionError> {
        let from = self.state;
        if !from.can_transition_to(to) {
            return Err(StateTransitionError { from, to });
        }
        let cleanup = to.cleanup_on_entry();
        self.state = to;
        self.apply_cleanup(cleanup);
        Ok(TransitionOutcome { from, to, cleanup })
    }

    pub fn refresh_state_epoch(&mut self) -> String {
        let snapshot_id = format!("snapshot-{}", self.state_epoch + 1);
        self.publish_snapshot(snapshot_id)
    }

    pub fn publish_snapshot(&mut self, snapshot_id: String) -> String {
        self.state_epoch += 1;
        self.snapshot_id = Some(snapshot_id.clone());
        snapshot_id
    }

    pub fn session_epoch(&self, key: &ClientSessionKey) -> Option<u64> {
        self.session_epochs.get(key).copied()
    }

    pub fn session_snapshot_id(&self, key: &ClientSessionKey) -> Option<&str> {
        self.session_snapshots.get(key).map(String::as_str)
    }

    /// Remember the epoch the sidecar minted for this session's fresh snapshot.
    pub fn record_session_sidecar_epoch(&mut self, key: &ClientSessionKey, epoch: u64) {
        self.session_sidecar_epochs.insert(key.clone(), epoch);
    }

    /// The epoch to send back to the sidecar for this session, if it has one.
    pub fn session_sidecar_epoch(&self, key: &ClientSessionKey) -> Option<u64> {
        self.session_sidecar_epochs.get(key).copied()
    }

    pub fn publish_session_snapshot(&mut self, key: &ClientSessionKey, snapshot_id: String) -> u64 {
        let epoch = self.session_epochs.entry(key.clone()).or_insert(1);
        *epoch = epoch.saturating_add(1);
        let epoch = *epoch;
        self.session_snapshots
            .insert(key.clone(), snapshot_id.clone());
        self.state_epoch = self.state_epoch.saturating_add(1);
        self.snapshot_id = Some(snapshot_id);
        epoch
    }

    pub fn consume_session_snapshot(&mut self, key: &ClientSessionKey) {
        self.session_snapshots.remove(key);
        let epoch = self.session_epochs.entry(key.clone()).or_insert(1);
        *epoch = epoch.saturating_add(1);
    }

    pub fn snapshot(&self) -> BrokerSnapshot {
        self.snapshot_with_audit(AuditSnapshot::disabled())
    }

    pub fn snapshot_with_audit(&self, audit: AuditSnapshot) -> BrokerSnapshot {
        let mut sessions: Vec<ClientSession> = self.sessions.values().cloned().collect();
        sessions.sort_by(|left, right| {
            left.key
                .client_id
                .cmp(&right.key.client_id)
                .then_with(|| left.key.session_id.cmp(&right.key.session_id))
        });
        let mut approvals: Vec<ApprovalView> =
            self.approvals.values().map(ApprovalView::from).collect();
        approvals.sort_by(|left, right| {
            left.created_at_unix_ms
                .cmp(&right.created_at_unix_ms)
                .then_with(|| left.approval_id.cmp(&right.approval_id))
        });
        BrokerSnapshot {
            state: self.state,
            state_epoch: self.state_epoch,
            snapshot_id: self.snapshot_id.clone(),
            sessions,
            approval_count: self.approvals.len(),
            approvals,
            audit,
            control_owner: self.control_owner.clone(),
            input_lease: self.input_lease.clone(),
            active_frames: self.active_frames,
        }
    }

    fn apply_cleanup(&mut self, cleanup: CleanupPlan) {
        if cleanup.revoke_approvals {
            self.approvals.clear();
        }
        if cleanup.release_input_lease {
            self.control_owner = None;
            self.input_lease = None;
        }
        if cleanup.restore_clipboard {
            self.clipboard_restore_token = None;
        }
        if cleanup.clear_sessions {
            self.sessions.clear();
            self.session_epochs.clear();
            self.session_snapshots.clear();
            self.session_sidecar_epochs.clear();
        }
        if cleanup.clear_frames {
            self.active_frames = 0;
        }
        if cleanup.invalidate_epochs {
            self.state_epoch += 1;
            self.snapshot_id = None;
            for epoch in self.session_epochs.values_mut() {
                *epoch = epoch.saturating_add(1);
            }
            self.session_snapshots.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn loaded_state(state: ControlState) -> BrokerState {
        let key = ClientSessionKey::new("client", "session");
        let mut broker = BrokerState::new(state);
        broker.register_session(key.clone());
        broker.insert_approval(ApprovalRecord {
            approval_id: "approval".to_string(),
            owner: key.clone(),
            tool: "click".to_string(),
            arguments: json!({ "x": 1 }),
            app_bundle_id: Some("com.example.app".to_string()),
            window_id: Some("1".to_string()),
            snapshot_id: Some("snapshot-1".to_string()),
            state_epoch: 1,
            action_digest: "digest".to_string(),
            created_at_unix_ms: 1,
            expires_at_unix_ms: 2,
        });
        broker.take_control(key.clone());
        broker.acquire_input_lease(key);
        broker.set_clipboard_restore_token("clipboard-token");
        broker.increment_frames();
        broker
    }

    #[test]
    fn legal_transitions_cover_design_edges() {
        assert!(ControlState::Unavailable.can_transition_to(ControlState::NeedsPermissions));
        assert!(ControlState::NeedsPermissions.can_transition_to(ControlState::Ready));
        assert!(ControlState::Ready.can_transition_to(ControlState::AwaitingApproval));
        assert!(ControlState::AwaitingApproval.can_transition_to(ControlState::Running));
        assert!(ControlState::Running.can_transition_to(ControlState::Paused));
        assert!(ControlState::Paused.can_transition_to(ControlState::AwaitingApproval));
        assert!(ControlState::Takeover.can_transition_to(ControlState::Ready));
        assert!(ControlState::Running.can_transition_to(ControlState::Recovering));
        assert!(ControlState::Recovering.can_transition_to(ControlState::NeedsPermissions));
        assert!(ControlState::Stopped.can_transition_to(ControlState::Ready));
        assert!(ControlState::Failed.can_transition_to(ControlState::Stopped));
    }

    #[test]
    fn illegal_transitions_are_rejected() {
        let mut broker = BrokerState::new(ControlState::Unavailable);
        let error = broker
            .transition_to(ControlState::Running)
            .expect_err("cannot run before permissions and readiness");
        assert_eq!(
            error,
            StateTransitionError {
                from: ControlState::Unavailable,
                to: ControlState::Running
            }
        );
        assert!(!ControlState::Failed.can_transition_to(ControlState::Ready));
        assert!(!ControlState::Stopped.can_transition_to(ControlState::Running));
    }

    #[test]
    fn every_loss_of_control_state_revokes_control_and_credentials() {
        for state in [
            ControlState::Paused,
            ControlState::Takeover,
            ControlState::Recovering,
            ControlState::Stopped,
            ControlState::Failed,
        ] {
            let mut broker = loaded_state(ControlState::Running);
            let outcome = broker.transition_to(state).unwrap();
            assert!(state.is_loss_of_control());
            assert!(outcome.cleanup.revoke_approvals);
            assert!(outcome.cleanup.release_input_lease);
            assert!(outcome.cleanup.restore_clipboard);
            assert!(outcome.cleanup.invalidate_epochs);
            assert!(broker.approvals().is_empty());
            assert!(broker.control_owner().is_none());
            assert!(broker.input_lease().is_none());
            assert!(broker.clipboard_restore_token().is_none());
            assert!(broker.snapshot_id().is_none());
        }
    }

    #[test]
    fn recovering_and_stopped_clear_sessions_and_frames() {
        for state in [
            ControlState::Recovering,
            ControlState::Stopped,
            ControlState::Failed,
        ] {
            let mut broker = loaded_state(ControlState::Running);
            let outcome = broker.transition_to(state).unwrap();
            assert!(outcome.cleanup.clear_sessions);
            assert!(outcome.cleanup.clear_frames);
            assert!(broker.sessions().is_empty());
            assert_eq!(broker.snapshot().active_frames, 0);
        }
    }

    #[test]
    fn consuming_one_owner_snapshot_does_not_touch_another_owner() {
        let owner_a = ClientSessionKey::new("client-a", "session-a");
        let owner_b = ClientSessionKey::new("client-b", "session-b");
        let mut broker = BrokerState::new(ControlState::Ready);
        broker.register_session(owner_a.clone());
        broker.register_session(owner_b.clone());
        let epoch_a = broker.publish_session_snapshot(&owner_a, "snapshot-a".to_string());
        let epoch_b = broker.publish_session_snapshot(&owner_b, "snapshot-b".to_string());

        broker.consume_session_snapshot(&owner_a);

        assert_eq!(broker.session_snapshot_id(&owner_a), None);
        assert_eq!(broker.session_snapshot_id(&owner_b), Some("snapshot-b"));
        assert_eq!(broker.session_epoch(&owner_a), Some(epoch_a + 1));
        assert_eq!(broker.session_epoch(&owner_b), Some(epoch_b));
        assert_eq!(broker.sessions().len(), 2);
    }
}
