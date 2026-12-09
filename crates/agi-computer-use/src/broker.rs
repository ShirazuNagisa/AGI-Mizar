use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};
use tokio::sync::{broadcast, mpsc, oneshot};

use crate::audit::{
    AuditClearAck, AuditKind, AuditRecord, AuditResult, AuditSink, AuditSnapshot, AuditTail,
    AuditToolMetadata, NoopAuditSink, AUDIT_RETENTION_DAYS,
};
pub use crate::dsh_activity::SidecarCancelToken;
use crate::dsh_activity::{DshCallActivityRegistry, SidecarCallLease, TakeoverReservation};
use crate::dsh_call::validate_scoped_proof;
pub use crate::dsh_call::DshCallProofVerifier;
use crate::error::{CuaError, CuaErrorCode};
#[cfg(unix)]
use crate::preview_frames::{frame_is_admissible, unix_ms_now};
use crate::preview_frames::{live_preview_store, lock_preview, PreviewFrameStore, PreviewGrant};
use crate::protocol::{
    ApprovalRequestedEvent, BridgeCommand, BridgeEvent, BridgeEventKind, BridgeRequest,
    BridgeResponse, BridgeResult, DshCallActivitySnapshot, DshCallIdentity, DshCallPhase,
    DshCallPointer, DshCallProof, StatusChangedEvent,
};
#[cfg(unix)]
use crate::sidecar_events::{SidecarEvent, SidecarEventKind};
use crate::state::{
    ApprovalRecord, BrokerSnapshot, BrokerState, ClientSessionKey, ControlState, TransitionOutcome,
};
use crate::thumbnails::{is_png_base64, ThumbnailCapture, ThumbnailStore};
use crate::tools::{
    agent_tools, coordinate_input_requires_screenshot, get_app_state_requests_screenshot,
    is_agent_tool, tool_requires_approval,
};

// A native dialog stays open until the user answers it. 90 s was long enough to
// read the text but short enough that a slow decision arrived after the record
// had expired, so the host's approve call bounced and the user saw "denied"
// right after clicking Allow. Five minutes covers reading the dialog and
// switching windows; the record still expires, it just waits like a human does.
const DEFAULT_APPROVAL_TTL: Duration = Duration::from_secs(300);
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionTarget {
    pub app_bundle_id: String,
    pub window_id: String,
    pub snapshot_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct ScreenshotEvidence {
    width: u64,
    height: u64,
    scale: f64,
}

/// The approved window's size in points, from the same structured state that
/// carried the screenshot. Coordinate input is in screenshot pixels, so this is
/// the only geometry the normalized pointer is divided by.
#[derive(Debug, Clone, Copy, PartialEq)]
struct WindowSizePoints {
    width: f64,
    height: f64,
}

impl WindowSizePoints {
    /// Fallback when the sidecar reports a screenshot but no usable frame: the
    /// window in points is its pixel size divided by the capture scale.
    fn from_screenshot(screenshot: &ScreenshotEvidence) -> Option<Self> {
        if screenshot.width == 0
            || screenshot.height == 0
            || !screenshot.scale.is_finite()
            || screenshot.scale <= 0.0
        {
            return None;
        }
        let width = screenshot.width as f64 / screenshot.scale;
        let height = screenshot.height as f64 / screenshot.scale;
        if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
            return None;
        }
        Some(Self { width, height })
    }
}

#[derive(Debug, Clone, PartialEq)]
struct SnapshotEvidence {
    snapshot_id: String,
    app_bundle_id: String,
    window_id: String,
    window_scale: Option<f64>,
    screenshot: Option<ScreenshotEvidence>,
    /// `None` means the window size is unknown, and no pointer is drawn.
    window_points: Option<WindowSizePoints>,
}

#[derive(Debug, Clone, PartialEq)]
struct ValidatedState {
    snapshot_id: String,
    /// The epoch the sidecar minted for this snapshot. Agent-visible epochs come
    /// from the broker, but the sidecar only accepts the epoch it issued.
    sidecar_state_epoch: u64,
    evidence: SnapshotEvidence,
}

/// The sidecar boundary. The real adapter launches and speaks MCP; tests use a
/// fake adapter and never touch AX, ScreenCaptureKit, or CGEvents.
pub trait SidecarClient: Send {
    fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError>;

    /// Negotiated during the sidecar handshake. The default is fail-closed:
    /// an adapter must explicitly prove that captured pixels are bound to the
    /// approved window before the broker admits screenshot requests.
    fn supports_screenshot_evidence(&mut self) -> bool {
        false
    }

    /// Cancellation-aware adapters override this method and return `true` from
    /// `cancellation_safe`. The broker refuses to start sidecar calls otherwise.
    fn call_tool_cancellable(
        &mut self,
        tool: &str,
        arguments: &Value,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, CuaError> {
        if !self.cancellation_safe() {
            return Err(CuaError::sidecar_unavailable(
                "sidecar adapter does not support bounded cancellation",
            ));
        }
        if cancel.is_cancelled() {
            return Err(CuaError::state_required("computer use call was cancelled"));
        }
        self.call_tool(tool, arguments)
    }

    fn cancellation_safe(&self) -> bool {
        false
    }

    /// Broker-owned target validation hook. The default is fail-closed until
    /// the Swift adapter can prove the bundle/window/snapshot still exists.
    fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
        Err(CuaError::protocol_mismatch(
            "real bundle/window verification is unavailable",
        ))
    }

    fn release_control(&mut self) -> Result<(), CuaError> {
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CuaError> {
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct FakeToolCall {
    pub tool: String,
    pub arguments: Value,
}

#[derive(Debug, Default)]
pub struct FakeSidecarClient {
    pub calls: Vec<FakeToolCall>,
    pub releases: usize,
    pub stops: usize,
}

impl SidecarClient for FakeSidecarClient {
    fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
        self.calls.push(FakeToolCall {
            tool: tool.to_string(),
            arguments: arguments.clone(),
        });
        if tool == crate::tools::TOOL_GET_APP_STATE {
            let app = arguments
                .get("app")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let window_id = arguments
                .get("window_id")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            let include_screenshot = arguments
                .get("include_screenshot")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let screenshot = if include_screenshot {
                json!({
                    "present": true,
                    "width": 1600,
                    "height": 1200,
                    "scale": 2.0
                })
            } else {
                json!({
                    "present": false,
                    "width": null,
                    "height": null,
                    "scale": null
                })
            };
            return Ok(json!({
                "content": [{ "type": "text", "text": "fake state" }],
                "structuredContent": {
                    "app": { "bundleId": app },
                    "window": { "id": window_id, "scale": 2.0 },
                    "stateEpoch": 1,
                    "snapshotId": format!("snapshot-swift-{window_id}"),
                    "screenshot": screenshot
                },
                "isError": false
            }));
        }
        Ok(json!({
            "ok": true,
            "tool": tool
        }))
    }

    fn cancellation_safe(&self) -> bool {
        true
    }

    fn supports_screenshot_evidence(&mut self) -> bool {
        true
    }

    fn validate_target(&mut self, target: &ActionTarget) -> Result<(), CuaError> {
        if target.app_bundle_id.trim().is_empty() || target.window_id.trim().is_empty() {
            return Err(CuaError::app_denied(
                "app bundle and window are required before execution",
            ));
        }
        Ok(())
    }

    fn release_control(&mut self) -> Result<(), CuaError> {
        self.releases += 1;
        Ok(())
    }

    fn stop(&mut self) -> Result<(), CuaError> {
        self.stops += 1;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostAck {
    pub accepted: bool,
    pub state: ControlState,
    pub state_epoch: u64,
    pub approval_id: Option<String>,
}

#[cfg(unix)]
#[derive(Debug, Clone, PartialEq)]
pub struct SidecarEventMessage {
    /// Opaque per-invocation event correlation selected by the broker. This is
    /// intentionally not the bridge's restartable UDS request ID.
    pub request_id: String,
    pub event: SidecarEvent,
}

#[cfg(unix)]
#[derive(Debug, Clone)]
pub struct SidecarEventMailbox {
    sender: mpsc::Sender<SidecarEventMessage>,
}

#[cfg(unix)]
impl SidecarEventMailbox {
    pub async fn send(&self, message: SidecarEventMessage) -> Result<(), CuaError> {
        self.sender
            .send(message)
            .await
            .map_err(|_| CuaError::sidecar_unavailable("sidecar event mailbox is closed"))
    }
}

#[derive(Debug)]
struct PendingBridgeCall {
    owner: ClientSessionKey,
    request_id: String,
    cancellation_generation: u64,
    app_bundle_id: Option<String>,
    window_id: Option<String>,
    tool: String,
    action_digest: String,
    protocol_fingerprint: Option<String>,
    dsh_call: Option<DshCallIdentity>,
    responder: oneshot::Sender<BridgeResponse>,
}

#[derive(Debug)]
pub(crate) struct BrokerShared {
    events: broadcast::Sender<BridgeEvent>,
    next_event_id: AtomicU64,
    /// The approved window whose preview frames may be kept. Cleared when
    /// control is released. Frames are not published on the broker broadcast:
    /// that subscription treats a lagged receiver as a dead broker, and 4 fps
    /// would trip it. The picture-in-picture reads [`PreviewFrameStore`].
    preview_grant: Mutex<Option<PreviewGrant>>,
    preview_frames: Arc<Mutex<PreviewFrameStore>>,
    /// Active invocation, per-`(clientId, sessionId)` generations, sidecar
    /// event dedup, and proof scope all live behind one lock here.
    dsh: DshCallActivityRegistry,
}

impl BrokerShared {
    fn new(
        state: ControlState,
        state_epoch: u64,
        control_owner: Option<ClientSessionKey>,
        input_lease: Option<ClientSessionKey>,
    ) -> Self {
        let (events, _) = broadcast::channel(128);
        let shared = Self {
            events,
            next_event_id: AtomicU64::new(1),
            preview_grant: Mutex::new(None),
            preview_frames: live_preview_store(),
            dsh: DshCallActivityRegistry::default(),
        };
        shared.update_lifecycle(state, state_epoch, control_owner, input_lease);
        shared
    }

    fn publish(&self, event: BridgeEventKind) {
        let event_id = self.next_event_id.fetch_add(1, Ordering::SeqCst);
        let _ = self
            .events
            .send(BridgeEvent::new(format!("event-{event_id}"), event));
    }

    fn update_lifecycle(
        &self,
        state: ControlState,
        state_epoch: u64,
        control_owner: Option<ClientSessionKey>,
        input_lease: Option<ClientSessionKey>,
    ) {
        self.dsh
            .update_lifecycle(state, state_epoch, control_owner, input_lease);
    }

    fn activity_snapshot(&self) -> DshCallActivitySnapshot {
        self.dsh.snapshot()
    }

    fn generation_for(&self, owner: &ClientSessionKey) -> u64 {
        self.dsh.generation_for(owner)
    }

    #[allow(clippy::too_many_arguments)]
    fn begin_active_call(
        &self,
        owner: &ClientSessionKey,
        request_id: &str,
        tool: &str,
        generation: u64,
        dsh_call: Option<DshCallIdentity>,
        approval_id: Option<&str>,
        app_bundle_id: Option<String>,
        window_id: Option<String>,
    ) -> Result<SidecarCallLease, CuaError> {
        let lease = self.dsh.begin_active_call(
            owner,
            request_id,
            tool,
            generation,
            dsh_call,
            approval_id,
            app_bundle_id,
            window_id.clone(),
        )?;
        // Every call that targets a window gets a preview grant, not only the
        // ones that went through an explicit approval dialog. With the switch as
        // consent there is no dialog, and gating frames on one dropped every
        // frame with `no_grant`.
        if let Some(window_id) = window_id.as_deref().filter(|id| !id.is_empty()) {
            self.open_preview_grant(
                owner,
                request_id,
                lease.cancel.event_correlation_id(),
                window_id,
                lease.generation,
            );
        }
        Ok(lease)
    }

    fn abort_active_start(&self, lease: &SidecarCallLease, restore_approval: bool) {
        self.dsh.abort_active_start(lease, restore_approval);
    }

    fn finish_active_call(
        &self,
        lease: &SidecarCallLease,
        phase: DshCallPhase,
        message: Option<String>,
    ) -> bool {
        self.dsh.finish_active_call(lease, phase, message)
    }

    fn set_active_pointer(&self, lease: &SidecarCallLease, pointer: DshCallPointer) {
        self.dsh.set_active_pointer(lease, pointer);
    }

    fn complete_active_success(&self, lease: &SidecarCallLease, expected_state_epoch: u64) -> bool {
        self.dsh
            .complete_active_success(lease, expected_state_epoch)
    }

    pub fn cancel_active_for_owner(&self, owner: &ClientSessionKey) {
        self.dsh.cancel_active_for_owner(owner);
    }

    pub fn cancel_active_for_request(&self, owner: &ClientSessionKey, request_id: &str) {
        self.dsh.cancel_active_for_request(owner, request_id);
    }

    fn clear_pointers(&self) {
        self.dsh.clear_pointers();
    }

    fn cancel_all_active(&self) {
        self.dsh.cancel_all_active();
    }

    fn lease_is_current(&self, lease: &SidecarCallLease) -> bool {
        self.dsh.lease_is_current(lease)
    }

    fn has_active_call(&self) -> bool {
        self.dsh.has_active_call()
    }

    #[allow(clippy::too_many_arguments)]
    fn register_pending_approval(
        &self,
        identity: DshCallIdentity,
        owner: ClientSessionKey,
        request_id: String,
        tool: String,
        approval_id: String,
        generation: u64,
        app_bundle_id: Option<String>,
        window_id: Option<String>,
    ) -> Result<(), CuaError> {
        self.dsh.register_pending_approval(
            identity,
            owner,
            request_id,
            tool,
            approval_id,
            generation,
            app_bundle_id,
            window_id,
        )
    }

    fn settle_scoped(
        &self,
        identity: &DshCallIdentity,
        phase: DshCallPhase,
        message: Option<String>,
    ) {
        self.dsh.settle_activity(identity, phase, message);
    }

    fn fail_scoped_for_owner(&self, owner: &ClientSessionKey, message: &str) {
        self.dsh.fail_scoped_for_owner(owner, message);
    }

    fn settle_all_scoped(&self, phase: DshCallPhase, message: &str) {
        self.dsh.settle_all(phase, message);
    }

    fn admit_scoped_proof(
        &self,
        owner: &ClientSessionKey,
        proof: &DshCallProof,
        now_unix_ms: u64,
    ) -> Result<(), CuaError> {
        self.dsh.admit_scoped_proof(owner, proof, now_unix_ms)
    }

    fn release_connection(&self, owner: &ClientSessionKey) {
        self.dsh.release_connection(owner);
    }

    fn takeover_scoped(&self, identity: &DshCallIdentity) -> Result<TakeoverReservation, CuaError> {
        self.dsh.takeover_scoped(identity)
    }

    fn finish_takeover(&self, reservation: &TakeoverReservation) -> bool {
        self.dsh.finish_takeover(reservation)
    }

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    fn active_event_correlation_for_test(&self) -> Option<String> {
        self.dsh.active_event_correlation_for_test()
    }

    fn open_preview_grant(
        &self,
        owner: &ClientSessionKey,
        request_id: &str,
        event_correlation_id: &str,
        window_id: &str,
        generation: u64,
    ) {
        let next = PreviewGrant {
            owner: owner.clone(),
            request_id: request_id.to_string(),
            event_correlation_id: event_correlation_id.to_string(),
            window_id: window_id.to_string(),
            generation,
        };
        let mut grant = self
            .preview_grant
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let previous = grant.replace(next);
        drop(grant);
        if let Some(previous) = previous {
            if previous.owner != *owner || previous.window_id != window_id {
                lock_preview(&self.preview_frames).clear_session(&previous.owner);
            }
        }
    }

    fn connection_identity(&self, owner: &ClientSessionKey) -> Option<DshCallIdentity> {
        self.dsh.connection_identity(owner)
    }

    fn clear_preview_owner(&self, owner: &ClientSessionKey) {
        let mut grant = self
            .preview_grant
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if grant.as_ref().is_some_and(|grant| &grant.owner == owner) {
            *grant = None;
        }
        drop(grant);
        lock_preview(&self.preview_frames).clear_session(owner);
    }

    fn clear_preview_grant(&self) {
        let owner = self
            .preview_grant
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .take()
            .map(|grant| grant.owner);
        if let Some(owner) = owner {
            lock_preview(&self.preview_frames).clear_session(&owner);
        }
    }

    #[cfg(unix)]
    fn admit_frame(&self, message: SidecarEventMessage) {
        let SidecarEventKind::Frame { frame } = message.event.event else {
            return;
        };
        let grant = self
            .preview_grant
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clone();
        let Some(grant) = grant else {
            lock_preview(&self.preview_frames).note_dropped_because("no_grant");
            return;
        };
        let reason = if message.request_id != grant.event_correlation_id
            && message.request_id != grant.request_id
        {
            Some("request_mismatch")
        } else if self.generation_for(&grant.owner) != grant.generation {
            Some("generation_mismatch")
        } else if frame.window_id != grant.window_id {
            Some("window_mismatch")
        } else if !frame_is_admissible(&frame) {
            Some("inadmissible")
        } else {
            None
        };
        if let Some(reason) = reason {
            let detail = if reason == "request_mismatch" {
                format!(
                    "{reason} expected={} got={}",
                    grant.event_correlation_id, message.request_id
                )
            } else {
                reason.to_string()
            };
            lock_preview(&self.preview_frames).note_dropped_with(detail);
            return;
        }
        // Cancelling the active invocation bumps the owner's generation, so the
        // generation check above already drops frames from a cancelled call.
        lock_preview(&self.preview_frames).insert(grant.owner, &frame, unix_ms_now());
    }

    #[cfg(unix)]
    fn ingest_sidecar_event(&self, message: SidecarEventMessage) {
        if matches!(message.event.event, SidecarEventKind::Frame { .. }) {
            self.admit_frame(message);
            return;
        }
        match message.event.event {
            SidecarEventKind::ToolProgress { progress } => {
                if let Some(progress) = self.dsh.apply_sidecar_progress(
                    &message.request_id,
                    &message.event.event_id,
                    progress,
                ) {
                    self.publish(BridgeEventKind::ToolProgress { progress });
                }
            }
            SidecarEventKind::Frame { .. } => {}
        }
    }
}

/// Single owner of all Computer Use runtime state.
///
/// `BrokerHandle` is the only public command surface. UDS connections can
/// submit bridge-only requests, but cannot approve, pause, takeover, stop, or
/// fetch host snapshots.
pub struct BrokerActor {
    runtime: BrokerState,
    sidecar: Box<dyn SidecarClient>,
    next_approval_id: u64,
    approval_ttl: Duration,
    idle_timeout: Duration,
    last_activity_unix_ms: u64,
    clock: Arc<dyn Fn() -> u64 + Send + Sync>,
    pending: HashMap<String, PendingBridgeCall>,
    protocol_fingerprints: HashMap<ClientSessionKey, Option<String>>,
    /// Core-owned verifier for the signed identity/tool MAC. The broker still
    /// binds each proof to the authenticated stdio owner it arrived on.
    dsh_call_verifier: Option<Arc<DshCallProofVerifier>>,
    snapshot_evidence: HashMap<ClientSessionKey, SnapshotEvidence>,
    /// The last frame each session was actually shown, bounded by
    /// [`crate::thumbnails`]. Only real PNG evidence ever enters it.
    thumbnails: Arc<Mutex<ThumbnailStore>>,
    /// Which sessions this actor put frames in, so cleanup removes its own
    /// evidence instead of whatever else the shared store may hold.
    thumbnail_sessions: HashSet<ClientSessionKey>,
    audit_sink: Arc<dyn AuditSink>,
    audit_last_error: Option<String>,
    shared: Arc<BrokerShared>,
}

impl BrokerActor {
    pub fn new(initial: ControlState, sidecar: impl SidecarClient + 'static) -> Self {
        Self::with_boxed_sidecar(initial, Box::new(sidecar))
    }

    pub fn with_boxed_sidecar(initial: ControlState, sidecar: Box<dyn SidecarClient>) -> Self {
        let clock: Arc<dyn Fn() -> u64 + Send + Sync> = Arc::new(now_unix_ms);
        let runtime = BrokerState::new(initial);
        let shared = Arc::new(BrokerShared::new(
            runtime.state(),
            runtime.state_epoch(),
            runtime.control_owner().cloned(),
            runtime.input_lease().cloned(),
        ));
        Self {
            runtime,
            sidecar,
            next_approval_id: 1,
            approval_ttl: DEFAULT_APPROVAL_TTL,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
            last_activity_unix_ms: clock(),
            clock,
            pending: HashMap::new(),
            protocol_fingerprints: HashMap::new(),
            dsh_call_verifier: None,
            snapshot_evidence: HashMap::new(),
            thumbnails: crate::thumbnails::live_thumbnail_store(),
            thumbnail_sessions: HashSet::new(),
            audit_sink: Arc::new(NoopAuditSink),
            audit_last_error: None,
            shared,
        }
    }

    /// Put this actor's frame evidence in `store` instead of the process-wide
    /// one. An embedder that owns its broker can then read what it admitted;
    /// the indicator always reads the process-wide store.
    pub fn with_thumbnail_store(mut self, store: Arc<Mutex<ThumbnailStore>>) -> Self {
        self.thumbnails = store;
        self
    }

    pub fn with_approval_ttl(mut self, approval_ttl: Duration) -> Self {
        self.approval_ttl = approval_ttl;
        self
    }

    pub fn with_clock(mut self, clock: impl Fn() -> u64 + Send + Sync + 'static) -> Self {
        self.clock = Arc::new(clock);
        self.last_activity_unix_ms = (self.clock)();
        self
    }

    pub fn with_idle_timeout(mut self, idle_timeout: Duration) -> Self {
        self.idle_timeout = idle_timeout;
        self
    }

    pub fn with_audit_sink(mut self, sink: impl AuditSink + 'static) -> Self {
        self.audit_sink = Arc::new(sink);
        self
    }

    pub fn with_boxed_audit_sink(mut self, sink: Arc<dyn AuditSink>) -> Self {
        self.audit_sink = sink;
        self
    }

    /// Install the core-owned proof verifier. It receives the exact upstream
    /// MCP tool name that the signed MAC covers.
    pub fn with_dsh_call_verifier(
        mut self,
        verifier: impl Fn(&DshCallProof, &str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.dsh_call_verifier = Some(Arc::new(verifier));
        self
    }

    pub(crate) fn maintenance_interval(&self) -> Duration {
        (self.idle_timeout / 4).clamp(Duration::from_millis(1), Duration::from_millis(250))
    }

    pub(crate) fn shared(&self) -> Arc<BrokerShared> {
        self.shared.clone()
    }

    pub fn state(&self) -> ControlState {
        self.runtime.state()
    }

    pub fn snapshot(&mut self) -> BrokerSnapshot {
        self.expire_approvals();
        let records = match self.audit_sink.count() {
            Ok(count) => Some(count),
            Err(error) => {
                self.audit_last_error = Some(error.to_string());
                None
            }
        };
        let audit = AuditSnapshot {
            persistent: self.audit_sink.persistent(),
            records,
            last_error: self.audit_last_error.clone(),
            retention_days: AUDIT_RETENTION_DAYS,
            capacity_bytes: self.audit_sink.capacity_bytes(),
        };
        self.runtime.snapshot_with_audit(audit)
    }

    pub fn transition(&mut self, to: ControlState) -> Result<TransitionOutcome, CuaError> {
        self.change_runtime_state(to)
    }

    /// Scoped activities plus the current global state, in one consistent
    /// answer. The activities are in-memory UI state only; no pixels or logs.
    pub fn activity_snapshot(&self) -> DshCallActivitySnapshot {
        self.sync_lifecycle();
        self.shared.activity_snapshot()
    }

    fn mark_activity(&mut self) {
        self.last_activity_unix_ms = (self.clock)();
    }

    fn check_maintenance(&mut self) {
        self.expire_approvals();
        self.check_idle_stop();
    }

    fn check_idle_stop(&mut self) {
        if matches!(
            self.runtime.state(),
            ControlState::Unavailable
                | ControlState::NeedsPermissions
                | ControlState::AwaitingApproval
                | ControlState::Paused
                | ControlState::Takeover
                | ControlState::Recovering
                | ControlState::Stopped
                | ControlState::Failed
        ) || !self.pending.is_empty()
            || self.shared.has_active_call()
        {
            return;
        }
        let now = (self.clock)();
        if now.saturating_sub(self.last_activity_unix_ms) < duration_millis(self.idle_timeout) {
            return;
        }
        if self.change_runtime_state(ControlState::Stopped).is_ok() {
            self.record_audit(AuditRecord {
                timestamp_unix_ms: now,
                kind: AuditKind::IdleStop,
                client_id: None,
                session_id: None,
                app_bundle_id: None,
                window_id: None,
                tool: None,
                result: AuditResult::Stopped,
                error_code: None,
                action_digest: None,
                protocol_fingerprint: None,
            });
        }
    }

    fn record_audit(&mut self, record: AuditRecord) {
        if let Err(error) = self.audit_sink.append(&record) {
            self.audit_last_error = Some(error.to_string());
        }
    }

    fn protocol_fingerprint(&self, owner: &ClientSessionKey) -> Option<String> {
        self.protocol_fingerprints.get(owner).cloned().flatten()
    }

    fn sync_lifecycle(&self) {
        self.shared.update_lifecycle(
            self.runtime.state(),
            self.runtime.state_epoch(),
            self.runtime.control_owner().cloned(),
            self.runtime.input_lease().cloned(),
        );
    }

    /// Structural, freshness, MAC, and nonce checks for an optional proof.
    ///
    /// `None` is a legacy unscoped call and stays fully diagnosable, but it can
    /// never produce a scoped activity, an identity-bound thumbnail, or a
    /// scoped takeover. `Some` must verify or the whole call fails closed.
    fn verify_dsh_call(
        &self,
        owner: &ClientSessionKey,
        tool: &str,
        proof: Option<DshCallProof>,
    ) -> Result<Option<DshCallIdentity>, CuaError> {
        let Some(proof) = proof else {
            return Ok(None);
        };
        let verifier = self.dsh_call_verifier.as_ref().ok_or_else(|| {
            CuaError::protocol_mismatch("dsh call proof verifier is not configured")
        })?;
        let now = (self.clock)();
        validate_scoped_proof(&proof, now)?;
        if !verifier(&proof, tool) {
            return Err(CuaError::protocol_mismatch(
                "dsh call proof verification failed",
            ));
        }
        self.shared.admit_scoped_proof(owner, &proof, now)?;
        Ok(Some(proof.identity))
    }

    fn audit_tool_response(
        &mut self,
        owner: &ClientSessionKey,
        app_bundle_id: Option<String>,
        window_id: Option<String>,
        tool: &str,
        action_digest: Option<String>,
        response: &BridgeResponse,
    ) {
        let (result, error_code) = match &response.error {
            None => (AuditResult::Ok, None),
            Some(error) => {
                let result = match error.code {
                    CuaErrorCode::ApprovalDenied | CuaErrorCode::AppDenied => AuditResult::Denied,
                    _ => AuditResult::Error,
                };
                (result, Some(error.code))
            }
        };
        let protocol_fingerprint = self.protocol_fingerprint(owner);
        self.record_audit(AuditRecord::tool(AuditToolMetadata {
            timestamp_unix_ms: (self.clock)(),
            client_id: owner.client_id.clone(),
            session_id: owner.session_id.clone(),
            app_bundle_id,
            window_id,
            tool: tool.to_string(),
            result,
            error_code,
            action_digest,
            protocol_fingerprint,
        }));
    }

    fn clear_audit(&mut self) -> AuditClearAck {
        match self.audit_sink.clear() {
            Ok(()) => {
                self.audit_last_error = None;
                AuditClearAck {
                    cleared: true,
                    error: None,
                }
            }
            Err(error) => {
                let error = error.to_string();
                self.audit_last_error = Some(error.clone());
                AuditClearAck {
                    cleared: false,
                    error: Some(error),
                }
            }
        }
    }

    fn audit_tail(&mut self, limit: usize) -> AuditTail {
        match self.audit_sink.tail(limit) {
            Ok(records) => AuditTail {
                persistent: self.audit_sink.persistent(),
                records,
                error: None,
            },
            Err(error) => {
                let error = error.to_string();
                self.audit_last_error = Some(error.clone());
                AuditTail {
                    persistent: self.audit_sink.persistent(),
                    records: Vec::new(),
                    error: Some(error),
                }
            }
        }
    }

    fn handle_bridge_request(
        &mut self,
        connection: &ClientSessionKey,
        request: BridgeRequest,
        responder: oneshot::Sender<BridgeResponse>,
    ) {
        self.mark_activity();
        let request_id = request.request_id;
        if !request.command.is_bridge_visible() {
            let _ = responder.send(BridgeResponse::err(
                request_id,
                CuaError::protocol_mismatch("host control commands are not accepted over UDS"),
            ));
            return;
        }

        match request.command {
            BridgeCommand::InitializeClient {
                client_id,
                session_id,
                protocol_fingerprint,
                ..
            } => {
                let claimed = ClientSessionKey::new(client_id, session_id);
                if &claimed != connection {
                    let _ = responder.send(BridgeResponse::err(
                        request_id,
                        CuaError::protocol_mismatch(
                            "connection identity does not match initializeClient",
                        ),
                    ));
                    return;
                }
                if claimed.client_id.trim().is_empty() || claimed.session_id.trim().is_empty() {
                    let _ = responder.send(BridgeResponse::err(
                        request_id,
                        CuaError::state_required("clientId and sessionId are required"),
                    ));
                    return;
                }
                if self.runtime.state() == ControlState::Stopped {
                    if let Err(error) = self.change_runtime_state(ControlState::Ready) {
                        let _ = responder.send(BridgeResponse::err(request_id, error));
                        return;
                    }
                }
                self.runtime.register_session(claimed.clone());
                self.protocol_fingerprints
                    .insert(claimed.clone(), protocol_fingerprint);
                self.sync_lifecycle();
                let _ = responder.send(BridgeResponse::ok(
                    request_id,
                    BridgeResult::Initialized {
                        client_id: claimed.client_id,
                        session_id: claimed.session_id,
                        state: self.runtime.state(),
                    },
                ));
            }
            BridgeCommand::ListTools => {
                if !self.runtime.has_session(connection) {
                    let _ = responder.send(BridgeResponse::err(
                        request_id,
                        CuaError::state_required("connection is not initialized"),
                    ));
                    return;
                }
                let _ = responder.send(BridgeResponse::ok(
                    request_id,
                    BridgeResult::Tools {
                        tools: agent_tools(),
                    },
                ));
            }
            BridgeCommand::AdmitTurnScope {
                client_id,
                session_id,
                proof,
            } => {
                let owner = ClientSessionKey::new(client_id, session_id);
                if &owner != connection {
                    let _ = responder.send(BridgeResponse::err(
                        request_id,
                        CuaError::protocol_mismatch(
                            "admitTurnScope identity does not match this connection",
                        ),
                    ));
                    return;
                }
                if !self.runtime.has_session(&owner) {
                    let _ = responder.send(BridgeResponse::err(
                        request_id,
                        CuaError::state_required("client/session is not registered"),
                    ));
                    return;
                }
                match self.verify_dsh_call(&owner, crate::tools::TOOL_JS, Some(proof)) {
                    Ok(Some(_)) => {
                        let _ = responder.send(BridgeResponse::ok(
                            request_id,
                            BridgeResult::StateChanged {
                                state: self.runtime.state(),
                            },
                        ));
                    }
                    Ok(None) => {
                        let _ = responder.send(BridgeResponse::err(
                            request_id,
                            CuaError::protocol_mismatch("admitTurnScope requires a proof"),
                        ));
                    }
                    Err(error) => {
                        let _ = responder.send(BridgeResponse::err(request_id, error));
                    }
                }
            }
            BridgeCommand::CallTool {
                client_id,
                session_id,
                tool,
                arguments,
                dsh_call,
                via_js,
            } => {
                let owner = ClientSessionKey::new(client_id, session_id);
                if &owner != connection {
                    let _ = responder.send(BridgeResponse::err(
                        request_id,
                        CuaError::protocol_mismatch(
                            "callTool identity does not match this connection",
                        ),
                    ));
                    return;
                }
                self.call_tool(
                    request_id, owner, tool, arguments, dsh_call, via_js, responder,
                );
            }
            BridgeCommand::CancelCall { request_id: target } => {
                self.cancel_bridge_request(connection, &target);
                let _ = responder.send(BridgeResponse::ok(
                    request_id,
                    BridgeResult::StateChanged {
                        state: self.runtime.state(),
                    },
                ));
            }
            BridgeCommand::GetSnapshot
            | BridgeCommand::ResolveApproval { .. }
            | BridgeCommand::Pause { .. }
            | BridgeCommand::Resume { .. }
            | BridgeCommand::Takeover { .. }
            | BridgeCommand::Stop { .. } => {
                let _ = responder.send(BridgeResponse::err(
                    request_id,
                    CuaError::protocol_mismatch("host control commands are not accepted over UDS"),
                ));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn call_tool(
        &mut self,
        request_id: String,
        owner: ClientSessionKey,
        tool: String,
        arguments: Value,
        dsh_call: Option<DshCallProof>,
        via_js: bool,
        responder: oneshot::Sender<BridgeResponse>,
    ) {
        if owner.client_id.trim().is_empty() || owner.session_id.trim().is_empty() {
            let _ = responder.send(BridgeResponse::err(
                request_id,
                CuaError::state_required("clientId and sessionId are required"),
            ));
            return;
        }
        if !self.runtime.has_session(&owner) {
            let _ = responder.send(BridgeResponse::err(
                request_id,
                CuaError::state_required("client/session is not registered"),
            ));
            return;
        }
        if !is_agent_tool(&tool) {
            let _ = responder.send(BridgeResponse::err(
                request_id,
                CuaError::protocol_mismatch("tool is not Agent-visible"),
            ));
            return;
        }
        let dsh_identity = match self.verify_dsh_call(&owner, &tool, dsh_call) {
            Ok(identity) => identity,
            Err(error) => {
                let _ = responder.send(BridgeResponse::err(request_id, error));
                return;
            }
        }
        .or_else(|| {
            // Only code running inside `js` may inherit the turn scope. A
            // direct tool call without a proof must not silently become a
            // second activity for a turn that already has one.
            if via_js {
                self.shared.connection_identity(&owner)
            } else {
                None
            }
        });
        if self.runtime.state() == ControlState::Takeover {
            let _ = responder.send(BridgeResponse::err(
                request_id,
                CuaError::busy("user has takeover"),
            ));
            return;
        }
        if matches!(
            self.runtime.state(),
            ControlState::Ready | ControlState::Running | ControlState::NeedsPermissions
        ) {
            if let Err(error) = self.preflight_screenshot_policy(&owner, &tool, &arguments) {
                let _ = responder.send(BridgeResponse::err(request_id, error));
                return;
            }
        }

        match self.runtime.state() {
            ControlState::Ready | ControlState::Running if tool_requires_approval(&tool) => {
                if self
                    .runtime
                    .control_owner()
                    .is_some_and(|current| current != &owner)
                {
                    // Per-call lock: the actor handles one message at a time,
                    // so nothing is in flight here and control can move to the
                    // Session that is asking now.
                    self.runtime.take_control(owner.clone());
                }
                let session_epoch = self
                    .runtime
                    .session_epoch(&owner)
                    .unwrap_or_else(|| self.runtime.state_epoch());
                let session_snapshot = self.runtime.session_snapshot_id(&owner).map(str::to_owned);
                let target = match approval_target(
                    &tool,
                    &arguments,
                    session_epoch,
                    session_snapshot.as_deref(),
                ) {
                    Ok(target) => target,
                    Err(error) => {
                        let _ = responder.send(BridgeResponse::err(request_id, error));
                        return;
                    }
                };
                let approval_id = format!("approval-{}", self.next_approval_id);
                self.next_approval_id += 1;
                let now = (self.clock)();
                let expires_at_unix_ms = now.saturating_add(duration_millis(self.approval_ttl));
                let app_bundle_id = Some(target.app_bundle_id);
                let window_id = Some(target.window_id);
                let approval = ApprovalRecord {
                    approval_id: approval_id.clone(),
                    owner: owner.clone(),
                    tool: tool.clone(),
                    arguments,
                    app_bundle_id,
                    window_id,
                    snapshot_id: target.snapshot_id,
                    state_epoch: session_epoch,
                    action_digest: String::new(),
                    created_at_unix_ms: now,
                    expires_at_unix_ms,
                };
                let approval = ApprovalRecord {
                    action_digest: action_digest(&approval.tool, &approval.arguments),
                    ..approval
                };
                if let Err(error) = self.change_runtime_state(ControlState::AwaitingApproval) {
                    let _ = responder.send(BridgeResponse::err(request_id, error));
                    return;
                }
                let cancellation_generation = self.shared.generation_for(&owner);
                self.pending.insert(
                    approval_id.clone(),
                    PendingBridgeCall {
                        owner: owner.clone(),
                        request_id: request_id.clone(),
                        cancellation_generation,
                        app_bundle_id: approval.app_bundle_id.clone(),
                        window_id: approval.window_id.clone(),
                        tool: approval.tool.clone(),
                        action_digest: approval.action_digest.clone(),
                        protocol_fingerprint: self.protocol_fingerprint(&approval.owner),
                        dsh_call: dsh_identity.clone(),
                        responder,
                    },
                );
                self.runtime.insert_approval(approval.clone());
                self.sync_lifecycle();
                if let Some(identity) = dsh_identity {
                    if let Err(error) = self.shared.register_pending_approval(
                        identity,
                        owner,
                        request_id.clone(),
                        tool.clone(),
                        approval_id.clone(),
                        cancellation_generation,
                        approval.app_bundle_id.clone(),
                        approval.window_id.clone(),
                    ) {
                        self.runtime.remove_approval(&approval_id);
                        let _ = self.change_runtime_state(ControlState::Ready);
                        if let Some(pending) = self.pending.remove(&approval_id) {
                            let _ = pending
                                .responder
                                .send(BridgeResponse::err(pending.request_id, error));
                        }
                        return;
                    }
                }
                self.publish_approval(&approval);
            }
            ControlState::Ready | ControlState::Running => {
                if self.runtime.state() == ControlState::Running
                    && self.runtime.control_owner() != Some(&owner)
                {
                    // Control used to stay with the owner for its whole bridge
                    // lifetime, so a second Session (a delegated agent, another
                    // conversation) was locked out for minutes after one call.
                    // It is a per-call lock: the actor handles one message at a
                    // time, so nothing is in flight and control moves now.
                    self.runtime.take_control(owner.clone());
                }
                let response = self.execute_tool(
                    request_id.clone(),
                    owner.clone(),
                    &tool,
                    &arguments,
                    None,
                    dsh_identity,
                    None,
                );
                let (app_bundle_id, window_id) = activity_target_fields(&arguments);
                self.audit_tool_response(&owner, app_bundle_id, window_id, &tool, None, &response);
                let _ = responder.send(response);
            }
            ControlState::NeedsPermissions => {
                // Retry in place: do not short-circuit forever on a stale
                // permission verdict. The sidecar is the authority; a call that
                // succeeds proves the grant arrived and moves the state back to
                // Ready. A call that fails with PERMISSION_MISSING keeps the
                // state where it is.
                if self.runtime.control_owner() != Some(&owner) {
                    self.runtime.take_control(owner.clone());
                }
                let response = self.execute_tool(
                    request_id.clone(),
                    owner.clone(),
                    &tool,
                    &arguments,
                    None,
                    dsh_identity,
                    None,
                );
                if response.error.is_none() {
                    let _ = self.change_runtime_state(ControlState::Ready);
                }
                let (app_bundle_id, window_id) = activity_target_fields(&arguments);
                self.audit_tool_response(&owner, app_bundle_id, window_id, &tool, None, &response);
                let _ = responder.send(response);
            }
            ControlState::AwaitingApproval => {
                let _ = responder.send(BridgeResponse::err(
                    request_id,
                    CuaError::busy("approval is pending"),
                ));
            }
            ControlState::Paused => {
                let _ = responder.send(BridgeResponse::err(
                    request_id,
                    CuaError::state_required("Computer Use is paused"),
                ));
            }
            ControlState::Recovering => {
                let _ = responder.send(BridgeResponse::err(
                    request_id,
                    CuaError::state_required("Computer Use is recovering"),
                ));
            }
            ControlState::Stopped => {
                let _ = responder.send(BridgeResponse::err(
                    request_id,
                    CuaError::state_required("Computer Use is stopped"),
                ));
            }
            ControlState::Failed => {
                let _ = responder.send(BridgeResponse::err(
                    request_id,
                    CuaError::state_required("Computer Use has failed"),
                ));
            }
            ControlState::Unavailable => {
                let _ = responder.send(BridgeResponse::err(
                    request_id,
                    CuaError::sidecar_unavailable("Computer Use sidecar is unavailable"),
                ));
            }
            ControlState::Takeover => unreachable!("takeover was handled above"),
        }
    }

    fn execute_approved(
        &mut self,
        approval: ApprovalRecord,
        pending: PendingBridgeCall,
        lease: SidecarCallLease,
    ) {
        let response = self.execute_tool(
            pending.request_id,
            pending.owner.clone(),
            &approval.tool,
            &approval.arguments,
            Some(approval.state_epoch),
            pending.dsh_call.clone(),
            Some(lease),
        );
        self.mark_activity();
        self.audit_tool_response(
            &pending.owner,
            pending.app_bundle_id.clone(),
            pending.window_id.clone(),
            &pending.tool,
            Some(pending.action_digest.clone()),
            &response,
        );
        if let Some(error) = response.error.as_ref() {
            // A missing TCC grant is a state, not a one-off failure: remember it
            // so the next call answers "permissions are pending, retry in place"
            // instead of looking like an app-level refusal.
            if error.code == CuaErrorCode::PermissionMissing {
                let _ = self.change_runtime_state(ControlState::NeedsPermissions);
            } else if self.runtime.state() == ControlState::Running {
                let _ = self.change_runtime_state(ControlState::Ready);
            }
        } else if self.runtime.state() == ControlState::NeedsPermissions {
            let _ = self.change_runtime_state(ControlState::Ready);
        }
        let _ = pending.responder.send(response);
    }

    #[allow(clippy::too_many_arguments)]
    fn execute_tool(
        &mut self,
        request_id: String,
        owner: ClientSessionKey,
        tool: &str,
        agent_arguments: &Value,
        approval_epoch: Option<u64>,
        dsh_call: Option<DshCallIdentity>,
        reserved_lease: Option<SidecarCallLease>,
    ) -> BridgeResponse {
        let lease = match reserved_lease {
            Some(lease) => lease,
            None => {
                let generation = self.shared.generation_for(&owner);
                let (app_bundle_id, window_id) = activity_target_fields(agent_arguments);
                match self.shared.begin_active_call(
                    &owner,
                    &request_id,
                    tool,
                    generation,
                    dsh_call.clone(),
                    None,
                    app_bundle_id,
                    window_id,
                ) {
                    Ok(lease) => lease,
                    Err(error) => return BridgeResponse::err(request_id, error),
                }
            }
        };
        let response = self.execute_tool_leased(
            request_id,
            owner,
            tool,
            agent_arguments,
            approval_epoch,
            &lease,
        );
        self.mark_activity();
        let (phase, message) = match response.error.as_ref() {
            None => (DshCallPhase::Completed, None),
            Some(error) => (DshCallPhase::Failed, Some(error.message.clone())),
        };
        self.shared.finish_active_call(&lease, phase, message);
        response
    }

    fn execute_tool_leased(
        &mut self,
        request_id: String,
        owner: ClientSessionKey,
        tool: &str,
        agent_arguments: &Value,
        approval_epoch: Option<u64>,
        lease: &SidecarCallLease,
    ) -> BridgeResponse {
        let session_epoch = self
            .runtime
            .session_epoch(&owner)
            .unwrap_or_else(|| self.runtime.state_epoch());
        if approval_epoch.is_some_and(|epoch| epoch != session_epoch) {
            return BridgeResponse::err(
                request_id,
                CuaError::stale_element("approval state epoch is stale"),
            );
        }

        let session_snapshot = self.runtime.session_snapshot_id(&owner).map(str::to_owned);
        let target = match approval_target(
            tool,
            agent_arguments,
            session_epoch,
            session_snapshot.as_deref(),
        ) {
            Ok(target) => target,
            Err(error) => return BridgeResponse::err(request_id, error),
        };
        if let Err(error) = self.preflight_screenshot_policy(&owner, tool, agent_arguments) {
            return BridgeResponse::err(request_id, error);
        }
        // The pointer rides only on a running activity. Geometry comes from the
        // evidence just validated for this exact screenshot, read before the
        // call consumes that evidence below.
        let pointer = coordinate_pointer(tool, agent_arguments, self.snapshot_evidence.get(&owner));
        if !is_target_free_tool(tool) {
            if let Err(error) = self.sidecar.validate_target(&target) {
                return BridgeResponse::err(request_id, error);
            }
        }
        let mut swift_arguments =
            match crate::tools::normalize_tool_arguments(tool, agent_arguments) {
                Ok(arguments) => arguments,
                Err(error) => return BridgeResponse::err(request_id, error),
            };
        if tool != crate::tools::TOOL_GET_APP_STATE {
            // The Agent's stateEpoch is the broker's own counter. The sidecar
            // validates the epoch it minted for its snapshot, so forward that
            // one instead of the broker-visible value.
            if let Some(sidecar_epoch) = self.runtime.session_sidecar_epoch(&owner) {
                swift_arguments["state_epoch"] = serde_json::json!(sidecar_epoch);
            }
        }

        let epoch_before_call = self.runtime.state_epoch();
        if !is_target_free_tool(tool) && tool != crate::tools::TOOL_GET_APP_STATE {
            self.runtime.acquire_input_lease(owner.clone());
            self.sync_lifecycle();
        }

        if !self.shared.lease_is_current(lease) {
            return BridgeResponse::err(
                request_id,
                CuaError::state_required("computer use call was cancelled before sidecar work"),
            );
        }
        if let Some(pointer) = pointer {
            // Set immediately before dispatch so the picture-in-picture can see
            // where this call acts while the sidecar is still working.
            self.shared.set_active_pointer(lease, pointer);
        }
        if tool != crate::tools::TOOL_LIST_APPS && tool != crate::tools::TOOL_GET_APP_STATE {
            self.runtime.consume_session_snapshot(&owner);
            self.snapshot_evidence.remove(&owner);
            self.sync_lifecycle();
        } else if tool == crate::tools::TOOL_GET_APP_STATE {
            self.snapshot_evidence.remove(&owner);
        }
        let result = self
            .sidecar
            .call_tool_cancellable(tool, &swift_arguments, &lease.cancel);

        if !self.shared.lease_is_current(lease) || self.runtime.state_epoch() != epoch_before_call {
            return BridgeResponse::err(
                request_id,
                CuaError::state_required("computer use call was cancelled"),
            );
        }

        match result {
            Ok(mut content) => {
                let mut validated_state = None;
                if tool == crate::tools::TOOL_GET_APP_STATE {
                    let screenshot_requested =
                        match crate::tools::get_app_state_requests_screenshot(agent_arguments) {
                            Ok(value) => value,
                            Err(error) => return BridgeResponse::err(request_id, error),
                        };
                    match validate_structured_state(&content, &target) {
                        Ok(validated) => {
                            if screenshot_requested && validated.evidence.screenshot.is_none() {
                                return BridgeResponse::err(
                                    request_id,
                                    screenshot_unavailable(
                                        "get_app_state requested a screenshot but returned no verified pixels",
                                    ),
                                );
                            }
                            validated_state = Some(validated);
                        }
                        Err(error) => {
                            return BridgeResponse::err(request_id, error);
                        }
                    }
                }
                if !self
                    .shared
                    .complete_active_success(lease, epoch_before_call)
                {
                    return BridgeResponse::err(
                        request_id,
                        CuaError::state_required("computer use call was cancelled"),
                    );
                }
                if let Some(validated) = validated_state {
                    let snapshot_id = validated.snapshot_id.clone();
                    let epoch = self
                        .runtime
                        .publish_session_snapshot(&owner, snapshot_id.clone());
                    self.runtime
                        .record_session_sidecar_epoch(&owner, validated.sidecar_state_epoch);
                    self.sync_lifecycle();
                    self.record_thumbnail(&owner, &validated, &content, lease.dsh_call.as_ref());
                    self.snapshot_evidence.insert(owner, validated.evidence);
                    rewrite_get_app_state_identity(&mut content, epoch, &snapshot_id);
                }
                BridgeResponse::ok(request_id, BridgeResult::ToolResult { content })
            }
            Err(error) => BridgeResponse::err(request_id, error),
        }
    }

    fn approve_record(
        &mut self,
        approval_id: &str,
        expected_owner: Option<&ClientSessionKey>,
    ) -> Result<(HostAck, ApprovalRecord, PendingBridgeCall, SidecarCallLease), CuaError> {
        self.mark_activity();
        self.expire_approvals();
        let approval = self
            .runtime
            .approval(approval_id)
            .cloned()
            .ok_or_else(|| CuaError::state_required("approval does not exist or expired"))?;
        if expected_owner.is_some_and(|owner| owner != &approval.owner) {
            return Err(CuaError::busy("approval belongs to another client/session"));
        }
        let pending = self
            .pending
            .remove(approval_id)
            .ok_or_else(|| CuaError::state_required("approval has no waiting bridge request"))?;
        let lease = match self.shared.begin_active_call(
            &approval.owner,
            &pending.request_id,
            &approval.tool,
            pending.cancellation_generation,
            pending.dsh_call.clone(),
            Some(approval_id),
            pending.app_bundle_id.clone(),
            pending.window_id.clone(),
        ) {
            Ok(lease) => lease,
            Err(error) => {
                self.runtime.remove_approval(approval_id);
                let _ = self.change_runtime_state(ControlState::Ready);
                self.sync_lifecycle();
                let _ = pending
                    .responder
                    .send(BridgeResponse::err(pending.request_id, error.clone()));
                return Err(error);
            }
        };
        self.runtime.remove_approval(approval_id);
        if let Err(error) = self.change_runtime_state(ControlState::Running) {
            self.shared.abort_active_start(&lease, true);
            self.runtime.insert_approval(approval);
            self.pending.insert(approval_id.to_string(), pending);
            return Err(error);
        }
        self.runtime.take_control(approval.owner.clone());
        self.sync_lifecycle();
        let ack = HostAck {
            accepted: true,
            state: self.runtime.state(),
            state_epoch: self.runtime.state_epoch(),
            approval_id: Some(approval_id.to_string()),
        };
        Ok((ack, approval, pending, lease))
    }

    fn deny_record(
        &mut self,
        approval_id: &str,
        expected_owner: Option<&ClientSessionKey>,
        message: &str,
    ) -> Result<HostAck, CuaError> {
        self.mark_activity();
        self.expire_approvals();
        let approval = self
            .runtime
            .approval(approval_id)
            .cloned()
            .ok_or_else(|| CuaError::state_required("approval does not exist or expired"))?;
        if expected_owner.is_some_and(|owner| owner != &approval.owner) {
            return Err(CuaError::busy("approval belongs to another client/session"));
        }
        let pending = self.pending.remove(approval_id);
        self.runtime.remove_approval(approval_id);
        if let Some(identity) = pending
            .as_ref()
            .and_then(|pending| pending.dsh_call.as_ref())
        {
            self.shared
                .settle_scoped(identity, DshCallPhase::Failed, Some(message.to_string()));
        }
        let protocol_fingerprint = self.protocol_fingerprint(&approval.owner);
        self.record_audit(AuditRecord::tool(AuditToolMetadata {
            timestamp_unix_ms: (self.clock)(),
            client_id: approval.owner.client_id.clone(),
            session_id: approval.owner.session_id.clone(),
            app_bundle_id: approval.app_bundle_id.clone(),
            window_id: approval.window_id.clone(),
            tool: approval.tool.clone(),
            result: AuditResult::Denied,
            error_code: Some(CuaErrorCode::ApprovalDenied),
            action_digest: Some(approval.action_digest.clone()),
            protocol_fingerprint,
        }));
        if self.runtime.state() == ControlState::AwaitingApproval {
            let _ = self.change_runtime_state(ControlState::Ready);
        }
        if let Some(pending) = pending {
            let _ = pending.responder.send(BridgeResponse::err(
                pending.request_id,
                CuaError::approval_denied(message),
            ));
        }
        Ok(HostAck {
            accepted: true,
            state: self.runtime.state(),
            state_epoch: self.runtime.state_epoch(),
            approval_id: Some(approval_id.to_string()),
        })
    }

    fn cancel_bridge_request(&mut self, owner: &ClientSessionKey, request_id: &str) {
        self.mark_activity();
        self.shared.cancel_active_for_request(owner, request_id);
        let approval_id = self.pending.iter().find_map(|(approval_id, pending)| {
            (&pending.owner == owner && pending.request_id == request_id)
                .then(|| approval_id.clone())
        });
        if let Some(approval_id) = approval_id {
            let _ = self.deny_record(
                &approval_id,
                Some(owner),
                "computer use request was cancelled",
            );
        }
    }

    fn bridge_disconnected(&mut self, owner: &ClientSessionKey) {
        self.mark_activity();
        let owned_control = self.runtime.control_owner() == Some(owner);
        self.shared.cancel_active_for_owner(owner);
        self.snapshot_evidence.remove(owner);
        // The still outlives the bridge on purpose: the card shows what the
        // agent just did after the turn ends. It is bounded (one frame per
        // session, eight sessions) and is still dropped on pause, takeover,
        // recovery, stop and shutdown.
        self.shared.clear_preview_owner(owner);
        self.shared.release_connection(owner);
        self.shared
            .fail_scoped_for_owner(owner, "bridge disconnected before the call completed");
        let protocol_fingerprint = self.protocol_fingerprints.remove(owner).flatten();
        self.record_audit(AuditRecord {
            timestamp_unix_ms: (self.clock)(),
            kind: AuditKind::BridgeDisconnected,
            client_id: Some(owner.client_id.clone()),
            session_id: Some(owner.session_id.clone()),
            app_bundle_id: None,
            window_id: None,
            tool: None,
            result: AuditResult::Disconnected,
            error_code: None,
            action_digest: None,
            protocol_fingerprint,
        });
        let approvals = self.runtime.remove_approvals_for(owner);
        for approval in approvals {
            if let Some(pending) = self.pending.remove(&approval.approval_id) {
                let _ = pending.responder.send(BridgeResponse::err(
                    pending.request_id,
                    CuaError::state_required("bridge disconnected before approval resolved"),
                ));
            }
        }
        self.runtime.remove_session(owner);
        if self.runtime.state() == ControlState::AwaitingApproval {
            let _ = self.change_runtime_state(ControlState::Ready);
        } else if owned_control && self.runtime.state() == ControlState::Running {
            // The session that owned control went away. Leaving the runtime in
            // Running with no owner wedges every other client with "another
            // client/session owns control"; releasing control returns to Ready.
            let _ = self.change_runtime_state(ControlState::Ready);
        } else {
            let _ = self.sidecar.release_control();
        }
        self.sync_lifecycle();
    }

    fn pause(&mut self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.mark_activity();
        self.shared
            .settle_all_scoped(DshCallPhase::Paused, "Computer Use is paused");
        self.cancel_all_pending("Computer Use is paused");
        self.host_state_change(ControlState::Paused, reason)
    }

    fn resume(&mut self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.mark_activity();
        self.host_state_change(ControlState::Ready, reason)
    }

    fn stop(&mut self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.mark_activity();
        self.shared
            .settle_all_scoped(DshCallPhase::Failed, "Computer Use is stopped");
        self.cancel_all_pending("Computer Use is stopped");
        self.host_state_change(ControlState::Stopped, reason)
    }

    fn takeover(&mut self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.mark_activity();
        self.shared
            .settle_all_scoped(DshCallPhase::Takeover, "user has takeover");
        self.cancel_all_pending("user has takeover");
        self.host_state_change(ControlState::Takeover, reason)
    }

    /// Take over one exact DSH call. The shared registry has already compared
    /// all four identity fields and cancelled only that call's token; this
    /// method only resolves its pending approval and publishes the state.
    fn takeover_scoped_call(
        &mut self,
        matched: TakeoverReservation,
        reason: Option<String>,
    ) -> Result<HostAck, CuaError> {
        self.mark_activity();
        if !self.shared.finish_takeover(&matched) {
            return Err(CuaError::busy(
                "dsh call takeover reservation is no longer current",
            ));
        }
        if let Some(approval_id) = matched.approval_id {
            self.runtime.remove_approval(&approval_id);
            if let Some(pending) = self.pending.remove(&approval_id) {
                let message = reason
                    .clone()
                    .unwrap_or_else(|| "user has takeover".to_string());
                let _ = pending.responder.send(BridgeResponse::err(
                    pending.request_id,
                    CuaError::state_required(message),
                ));
            }
        }
        self.host_state_change(ControlState::Takeover, reason)
    }

    fn host_state_change(
        &mut self,
        to: ControlState,
        _reason: Option<String>,
    ) -> Result<HostAck, CuaError> {
        self.change_runtime_state(to)?;
        Ok(HostAck {
            accepted: true,
            state: self.runtime.state(),
            state_epoch: self.runtime.state_epoch(),
            approval_id: None,
        })
    }

    fn change_runtime_state(&mut self, to: ControlState) -> Result<TransitionOutcome, CuaError> {
        let outcome = self
            .runtime
            .transition_to(to)
            .map_err(|error| CuaError::protocol_mismatch(error.to_string()))?;
        if outcome.cleanup.invalidate_epochs || outcome.cleanup.clear_sessions {
            self.snapshot_evidence.clear();
            self.shared.clear_pointers();
            self.clear_thumbnail_evidence();
        }
        // Preview frames die with the grant, and the DSH lifecycle projection
        // only reflects the new state once the sidecar cleanup finished.
        if outcome.cleanup.clear_frames || outcome.cleanup.release_input_lease {
            self.shared.clear_preview_grant();
        }
        let cleanup_result = self.apply_sidecar_cleanup(outcome.cleanup);
        self.sync_lifecycle();
        cleanup_result?;
        self.publish_status(to);
        Ok(outcome)
    }

    fn preflight_screenshot_policy(
        &mut self,
        owner: &ClientSessionKey,
        tool: &str,
        arguments: &Value,
    ) -> Result<(), CuaError> {
        if tool == crate::tools::TOOL_GET_APP_STATE {
            if get_app_state_requests_screenshot(arguments)?
                && !self.sidecar.supports_screenshot_evidence()
            {
                return Err(screenshot_unavailable(
                    "broker mode cannot provide get_app_state screenshots; pass includeScreenshot=false",
                ));
            }
            return Ok(());
        }

        if coordinate_input_requires_screenshot(tool, arguments)? {
            self.require_current_screenshot_evidence(owner, tool, arguments)?;
        }
        Ok(())
    }

    fn require_current_screenshot_evidence(
        &self,
        owner: &ClientSessionKey,
        tool: &str,
        arguments: &Value,
    ) -> Result<(), CuaError> {
        let current_snapshot = self.runtime.session_snapshot_id(owner).ok_or_else(|| {
            screenshot_unavailable(format!(
                "{tool} coordinate input requires a current screenshot snapshot"
            ))
        })?;
        let evidence = self.snapshot_evidence.get(owner).ok_or_else(|| {
            screenshot_unavailable(format!(
                "{tool} coordinate input requires verified screenshot evidence"
            ))
        })?;
        if evidence.snapshot_id != current_snapshot {
            return Err(screenshot_unavailable(format!(
                "{tool} coordinate input has stale screenshot evidence"
            )));
        }
        let app_bundle_id = required_string(arguments, "appBundleId")?;
        let window_id = required_window_id(arguments)?;
        if evidence.app_bundle_id != app_bundle_id || evidence.window_id != window_id {
            return Err(screenshot_unavailable(format!(
                "{tool} screenshot evidence does not match the approved app/window"
            )));
        }
        let screenshot = evidence.screenshot.as_ref().ok_or_else(|| {
            screenshot_unavailable(format!(
                "{tool} coordinate input requires a screenshot in the current snapshot"
            ))
        })?;
        let window_scale = evidence.window_scale.ok_or_else(|| {
            screenshot_unavailable("current snapshot is missing window.scale evidence")
        })?;
        if screenshot.width == 0
            || screenshot.height == 0
            || !screenshot.scale.is_finite()
            || screenshot.scale <= 0.0
            || !window_scale.is_finite()
            || window_scale <= 0.0
            || (screenshot.scale - window_scale).abs() > 0.01
        {
            return Err(screenshot_unavailable(format!(
                "{tool} screenshot window/scale evidence does not match"
            )));
        }
        Ok(())
    }

    /// Keep the frame whose pixels the sidecar actually returned.
    ///
    /// Fail closed: `structuredContent` only claims a screenshot is present.
    /// The pixels ride on the MCP image block, and only a base64 PNG counts as
    /// evidence. Without those there is nothing to show, so nothing is stored —
    /// the indicator draws its placeholder rather than a picture nobody took.
    fn record_thumbnail(
        &mut self,
        owner: &ClientSessionKey,
        validated: &ValidatedState,
        content: &Value,
        identity: Option<&DshCallIdentity>,
    ) {
        let Some(screenshot) = validated.evidence.screenshot.as_ref() else {
            return;
        };
        let Some(png_base64) = screenshot_png_base64(content) else {
            return;
        };
        // The sidecar already told us which app and window this frame belongs
        // to; keep the human-readable parts so the HUD can label the card
        // without a second round trip.
        // `content` is the MCP result object: the app/window the sidecar bound
        // this frame to live under `structuredContent`, not at the top level.
        let structured = content.get("structuredContent").unwrap_or(content);
        let app_name = structured
            .get("app")
            .and_then(|app| app.get("name"))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let window_title = structured
            .get("window")
            .and_then(|window| window.get("title"))
            .and_then(Value::as_str)
            .map(str::to_string);
        let capture = ThumbnailCapture {
            snapshot_id: validated.snapshot_id.clone(),
            app_bundle_id: validated.evidence.app_bundle_id.clone(),
            app_name,
            window_id: validated.evidence.window_id.clone(),
            window_title,
            width: screenshot.width,
            height: screenshot.height,
            scale: screenshot.scale,
            png_base64,
            captured_at_unix_ms: (self.clock)(),
        };
        let stored = {
            let store = Arc::clone(&self.thumbnails);
            let mut guard = crate::thumbnails::lock(&store);
            guard.record_scoped(owner.clone(), capture, identity.cloned())
        };
        if stored {
            self.thumbnail_sessions.insert(owner.clone());
        }
    }

    /// Forget every frame this actor admitted. Called when the broker loses the
    /// right to show pixels — pause, takeover, recovery, stop — and on shutdown.
    /// Only this actor's sessions are touched: the store is process-wide.
    fn clear_thumbnail_evidence(&mut self) {
        if self.thumbnail_sessions.is_empty() {
            return;
        }
        let store = Arc::clone(&self.thumbnails);
        let mut guard = crate::thumbnails::lock(&store);
        for key in self.thumbnail_sessions.drain() {
            guard.remove_session(&key);
        }
    }

    fn apply_sidecar_cleanup(
        &mut self,
        cleanup: crate::state::CleanupPlan,
    ) -> Result<(), CuaError> {
        if cleanup.release_input_lease {
            self.sidecar.release_control()?;
        }
        if cleanup.stop_sidecar {
            self.sidecar.stop()?;
        }
        Ok(())
    }

    fn expire_approvals(&mut self) {
        let now = (self.clock)();
        let expired: Vec<String> = self
            .runtime
            .approvals()
            .values()
            .filter(|approval| approval.expires_at_unix_ms <= now)
            .map(|approval| approval.approval_id.clone())
            .collect();
        for approval_id in expired {
            if let Some(pending) = self.pending.remove(&approval_id) {
                if let Some(identity) = pending.dsh_call.as_ref() {
                    self.shared.settle_scoped(
                        identity,
                        DshCallPhase::Failed,
                        Some("approval expired".to_string()),
                    );
                }
                self.record_audit(AuditRecord::tool(AuditToolMetadata {
                    timestamp_unix_ms: now,
                    client_id: pending.owner.client_id.clone(),
                    session_id: pending.owner.session_id.clone(),
                    app_bundle_id: pending.app_bundle_id.clone(),
                    window_id: pending.window_id.clone(),
                    tool: pending.tool.clone(),
                    result: AuditResult::Expired,
                    error_code: Some(CuaErrorCode::ApprovalDenied),
                    action_digest: Some(pending.action_digest.clone()),
                    protocol_fingerprint: pending.protocol_fingerprint.clone(),
                }));
                let _ = pending.responder.send(BridgeResponse::err(
                    pending.request_id,
                    CuaError::approval_denied("approval expired: 请重试"),
                ));
            }
            self.runtime.remove_approval(&approval_id);
        }
        if self.runtime.state() == ControlState::AwaitingApproval
            && self.runtime.approvals().is_empty()
        {
            let _ = self.change_runtime_state(ControlState::Ready);
        }
        self.sync_lifecycle();
    }

    fn cancel_all_pending(&mut self, message: &str) {
        let pending = std::mem::take(&mut self.pending);
        for (_, pending) in pending {
            if let Some(identity) = pending.dsh_call.as_ref() {
                self.shared.settle_scoped(
                    identity,
                    DshCallPhase::Failed,
                    Some(message.to_string()),
                );
            }
            let _ = pending.responder.send(BridgeResponse::err(
                pending.request_id,
                CuaError::state_required(message),
            ));
        }
    }

    fn publish_approval(&self, approval: &ApprovalRecord) {
        self.shared.publish(BridgeEventKind::ApprovalRequested {
            approval: ApprovalRequestedEvent {
                approval_id: approval.approval_id.clone(),
                client_id: approval.owner.client_id.clone(),
                session_id: approval.owner.session_id.clone(),
                app_bundle_id: approval.app_bundle_id.clone(),
                window_id: approval.window_id.clone(),
                tool: approval.tool.clone(),
                action_digest: approval.action_digest.clone(),
                created_at_unix_ms: approval.created_at_unix_ms,
                expires_at_unix_ms: approval.expires_at_unix_ms,
            },
        });
    }

    fn publish_status(&self, state: ControlState) {
        self.shared.publish(BridgeEventKind::StatusChanged {
            status: StatusChangedEvent {
                state,
                reason: None,
            },
        });
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
enum RuntimeMessage {
    Snapshot {
        responder: oneshot::Sender<Result<BrokerSnapshot, CuaError>>,
    },
    Approve {
        approval_id: String,
        responder: oneshot::Sender<Result<HostAck, CuaError>>,
    },
    Deny {
        approval_id: String,
        responder: oneshot::Sender<Result<HostAck, CuaError>>,
    },
    Pause {
        reason: Option<String>,
        responder: oneshot::Sender<Result<HostAck, CuaError>>,
    },
    Resume {
        reason: Option<String>,
        responder: oneshot::Sender<Result<HostAck, CuaError>>,
    },
    Stop {
        reason: Option<String>,
        responder: oneshot::Sender<Result<HostAck, CuaError>>,
    },
    Takeover {
        reason: Option<String>,
        responder: oneshot::Sender<Result<HostAck, CuaError>>,
    },
    TakeoverScoped {
        matched: TakeoverReservation,
        reason: Option<String>,
        responder: oneshot::Sender<Result<HostAck, CuaError>>,
    },
    Bridge {
        identity: ClientSessionKey,
        request: BridgeRequest,
        responder: oneshot::Sender<BridgeResponse>,
    },
    CancelBridgeRequest {
        identity: ClientSessionKey,
        request_id: String,
    },
    BridgeDisconnected {
        identity: ClientSessionKey,
    },
    ClearAudit {
        responder: oneshot::Sender<AuditClearAck>,
    },
    AuditTail {
        limit: usize,
        responder: oneshot::Sender<AuditTail>,
    },
    Maintenance,
    Shutdown {
        responder: oneshot::Sender<()>,
    },
}

#[derive(Clone)]
pub struct BrokerHandle {
    tx: mpsc::Sender<RuntimeMessage>,
    shared: Arc<BrokerShared>,
    #[cfg(unix)]
    sidecar_events: SidecarEventMailbox,
}

impl BrokerHandle {
    pub async fn snapshot(&self) -> Result<BrokerSnapshot, CuaError> {
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::Snapshot { responder })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped snapshot reply"))?
    }

    pub fn subscribe(&self) -> BrokerSubscription {
        BrokerSubscription {
            receiver: self.shared.events.subscribe(),
        }
    }

    pub async fn approve(&self, approval_id: &str) -> Result<HostAck, CuaError> {
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::Approve {
                approval_id: approval_id.to_string(),
                responder,
            })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped approval reply"))?
    }

    pub async fn deny(&self, approval_id: &str) -> Result<HostAck, CuaError> {
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::Deny {
                approval_id: approval_id.to_string(),
                responder,
            })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped denial reply"))?
    }

    pub async fn pause(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.shared.cancel_all_active();
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::Pause { reason, responder })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped pause reply"))?
    }

    pub async fn resume(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::Resume { reason, responder })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped resume reply"))?
    }

    pub async fn stop(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.shared.cancel_all_active();
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::Stop { reason, responder })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped stop reply"))?
    }

    pub async fn takeover(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.shared.cancel_all_active();
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::Takeover { reason, responder })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped takeover reply"))?
    }

    /// Take over exactly one DSH call. The comparison and cancellation happen
    /// now, under the shared ownership lock, before the actor message is queued;
    /// a stale identity returns busy and never triggers a global cancel.
    pub async fn takeover_for(
        &self,
        identity: DshCallIdentity,
        reason: Option<String>,
    ) -> Result<HostAck, CuaError> {
        let permit = self
            .tx
            .reserve()
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        let matched = self.shared.takeover_scoped(&identity)?;
        let (responder, receiver) = oneshot::channel();
        permit.send(RuntimeMessage::TakeoverScoped {
            matched,
            reason,
            responder,
        });
        receiver.await.map_err(|_| {
            CuaError::sidecar_unavailable("broker runtime dropped scoped takeover reply")
        })?
    }

    pub fn activity_snapshot(&self) -> DshCallActivitySnapshot {
        self.shared.activity_snapshot()
    }

    pub async fn clear_audit(&self) -> Result<AuditClearAck, CuaError> {
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::ClearAudit { responder })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped audit reply"))
    }

    pub async fn audit_tail(&self, limit: usize) -> Result<AuditTail, CuaError> {
        let (responder, receiver) = oneshot::channel();
        self.tx
            .send(RuntimeMessage::AuditTail {
                limit: limit.min(10_000),
                responder,
            })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))?;
        receiver
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime dropped audit tail"))
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) async fn bridge_request(
        &self,
        identity: ClientSessionKey,
        request: BridgeRequest,
        responder: oneshot::Sender<BridgeResponse>,
    ) -> Result<(), CuaError> {
        self.tx
            .send(RuntimeMessage::Bridge {
                identity,
                request,
                responder,
            })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) async fn bridge_disconnected(
        &self,
        identity: ClientSessionKey,
    ) -> Result<(), CuaError> {
        self.tx
            .send(RuntimeMessage::BridgeDisconnected { identity })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) async fn cancel_bridge_request(
        &self,
        identity: ClientSessionKey,
        request_id: String,
    ) -> Result<(), CuaError> {
        self.tx
            .send(RuntimeMessage::CancelBridgeRequest {
                identity,
                request_id,
            })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is stopped"))
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn shared(&self) -> Arc<BrokerShared> {
        self.shared.clone()
    }

    #[cfg(unix)]
    pub fn sidecar_event_mailbox(&self) -> SidecarEventMailbox {
        self.sidecar_events.clone()
    }
}

pub struct BrokerSubscription {
    receiver: broadcast::Receiver<BridgeEvent>,
}

impl BrokerSubscription {
    pub async fn recv(&mut self) -> Result<BridgeEvent, CuaError> {
        self.receiver.recv().await.map_err(|error| {
            CuaError::sidecar_unavailable(format!("broker event subscription closed: {error}"))
        })
    }
}

pub struct BrokerRuntime {
    handle: BrokerHandle,
    task: tokio::task::JoinHandle<()>,
    maintenance_task: tokio::task::JoinHandle<()>,
    sidecar_event_task: Option<tokio::task::JoinHandle<()>>,
}

impl BrokerRuntime {
    pub fn start(actor: BrokerActor) -> Self {
        let maintenance_interval = actor.maintenance_interval();
        let shared = actor.shared();
        let (tx, rx) = mpsc::channel(64);
        #[cfg(unix)]
        let (sidecar_tx, mut sidecar_rx) = mpsc::channel::<SidecarEventMessage>(64);
        let handle = BrokerHandle {
            tx,
            shared: shared.clone(),
            #[cfg(unix)]
            sidecar_events: SidecarEventMailbox { sender: sidecar_tx },
        };
        let maintenance_tx = handle.tx.clone();
        let maintenance_task = tokio::spawn(async move {
            let mut interval = tokio::time::interval(maintenance_interval);
            loop {
                interval.tick().await;
                if maintenance_tx
                    .try_send(RuntimeMessage::Maintenance)
                    .is_err()
                    && maintenance_tx.is_closed()
                {
                    break;
                }
            }
        });
        #[cfg(unix)]
        let sidecar_event_task = Some(tokio::spawn({
            let shared = shared.clone();
            async move {
                while let Some(message) = sidecar_rx.recv().await {
                    shared.ingest_sidecar_event(message);
                }
            }
        }));
        #[cfg(not(unix))]
        let sidecar_event_task = None;
        let task = tokio::task::spawn_blocking(move || run_actor(actor, rx));
        Self {
            handle,
            task,
            maintenance_task,
            sidecar_event_task,
        }
    }

    pub fn handle(&self) -> BrokerHandle {
        self.handle.clone()
    }

    pub async fn shutdown(self) -> Result<(), CuaError> {
        self.handle.shared.cancel_all_active();
        let (responder, receiver) = oneshot::channel();
        self.handle
            .tx
            .send(RuntimeMessage::Shutdown { responder })
            .await
            .map_err(|_| CuaError::sidecar_unavailable("broker runtime is already stopped"))?;
        let _ = receiver.await;
        self.maintenance_task.abort();
        if let Some(task) = self.sidecar_event_task {
            task.abort();
        }
        self.task
            .await
            .map_err(|error| CuaError::sidecar_unavailable(format!("broker task failed: {error}")))
    }
}

fn run_actor(mut actor: BrokerActor, mut rx: mpsc::Receiver<RuntimeMessage>) {
    while let Some(message) = rx.blocking_recv() {
        match message {
            RuntimeMessage::Snapshot { responder } => {
                let _ = responder.send(Ok(actor.snapshot()));
            }
            RuntimeMessage::Approve {
                approval_id,
                responder,
            } => match actor.approve_record(&approval_id, None) {
                Ok((ack, approval, pending, lease)) => {
                    let _ = responder.send(Ok(ack));
                    actor.execute_approved(approval, pending, lease);
                }
                Err(error) => {
                    let _ = responder.send(Err(error));
                }
            },
            RuntimeMessage::Deny {
                approval_id,
                responder,
            } => {
                let result = actor.deny_record(&approval_id, None, "approval was denied");
                let _ = responder.send(result);
            }
            RuntimeMessage::Pause { reason, responder } => {
                let _ = responder.send(actor.pause(reason));
            }
            RuntimeMessage::Resume { reason, responder } => {
                let _ = responder.send(actor.resume(reason));
            }
            RuntimeMessage::Stop { reason, responder } => {
                let _ = responder.send(actor.stop(reason));
            }
            RuntimeMessage::Takeover { reason, responder } => {
                let _ = responder.send(actor.takeover(reason));
            }
            RuntimeMessage::TakeoverScoped {
                matched,
                reason,
                responder,
            } => {
                let _ = responder.send(actor.takeover_scoped_call(matched, reason));
            }
            RuntimeMessage::Bridge {
                identity,
                request,
                responder,
            } => actor.handle_bridge_request(&identity, request, responder),
            RuntimeMessage::CancelBridgeRequest {
                identity,
                request_id,
            } => actor.cancel_bridge_request(&identity, &request_id),
            RuntimeMessage::BridgeDisconnected { identity } => {
                actor.bridge_disconnected(&identity);
            }
            RuntimeMessage::ClearAudit { responder } => {
                let _ = responder.send(actor.clear_audit());
            }
            RuntimeMessage::AuditTail { limit, responder } => {
                let _ = responder.send(actor.audit_tail(limit));
            }
            RuntimeMessage::Maintenance => actor.check_maintenance(),
            RuntimeMessage::Shutdown { responder } => {
                actor.shared.cancel_all_active();
                actor.clear_thumbnail_evidence();
                let _ = responder.send(());
                break;
            }
        }
    }
}

/// Tools that do not address a window: they carry no app/window target and must
/// not consume the session snapshot. Audio capture is machine-wide, like the app
/// inventory.
fn is_target_free_tool(tool: &str) -> bool {
    tool == crate::tools::TOOL_LIST_APPS
        || tool == crate::tools::TOOL_START_AUDIO_RECORDING
        || tool == crate::tools::TOOL_STOP_AUDIO_RECORDING
}

fn approval_target(
    tool: &str,
    arguments: &Value,
    current_state_epoch: u64,
    current_snapshot_id: Option<&str>,
) -> Result<ActionTarget, CuaError> {
    if is_target_free_tool(tool) {
        return Ok(ActionTarget {
            app_bundle_id: String::new(),
            window_id: String::new(),
            snapshot_id: None,
        });
    }
    let normalized = crate::tools::normalize_tool_arguments(tool, arguments)?;
    let app_bundle_id = required_string(arguments, "appBundleId")?;
    let window_id = required_window_id(arguments)?;
    if normalized.get("app").and_then(Value::as_str) != Some(app_bundle_id.as_str()) {
        return Err(CuaError::protocol_mismatch(
            "normalized app does not match appBundleId",
        ));
    }
    let normalized_window_id = normalized
        .get("window_id")
        .and_then(Value::as_u64)
        .filter(|window_id| *window_id > 0)
        .ok_or_else(|| CuaError::state_required("windowId must be a positive integer"))?;
    if normalized_window_id.to_string() != window_id {
        return Err(CuaError::protocol_mismatch(
            "normalized window_id does not match windowId",
        ));
    }
    enforce_hard_deny(&app_bundle_id)?;
    if tool != crate::tools::TOOL_GET_APP_STATE {
        let state_epoch = arguments
            .get("stateEpoch")
            .and_then(Value::as_u64)
            .ok_or_else(|| CuaError::state_required("stateEpoch is required"))?;
        if state_epoch != current_state_epoch {
            return Err(CuaError::stale_element("stateEpoch is stale"));
        }
    }
    let snapshot_id = arguments
        .get("snapshotId")
        .and_then(Value::as_str)
        .map(str::to_owned);
    if tool != crate::tools::TOOL_GET_APP_STATE {
        let snapshot_id = snapshot_id
            .as_deref()
            .ok_or_else(|| CuaError::state_required("snapshotId is required"))?;
        if current_snapshot_id != Some(snapshot_id) {
            return Err(CuaError::stale_element("snapshotId is stale"));
        }
    }
    Ok(ActionTarget {
        app_bundle_id,
        window_id,
        snapshot_id,
    })
}

fn enforce_hard_deny(app_bundle_id: &str) -> Result<(), CuaError> {
    let lower = app_bundle_id.to_ascii_lowercase();
    const DENIED: &[&str] = &[
        "com.1password.1password",
        "com.bitwarden.desktop",
        "org.keepassxc.keepassxc",
        "com.apple.keychainaccess",
        "com.apple.securityagent",
        "com.apple.loginwindow",
        "com.apple.systempreferences",
        "com.apple.systemsettings",
    ];
    if DENIED
        .iter()
        .any(|bundle| lower == *bundle || lower.starts_with(&format!("{bundle}.")))
    {
        return Err(CuaError::app_denied(
            "this application is denied by Computer Use policy",
        ));
    }
    Ok(())
}

fn validate_structured_state(
    content: &Value,
    target: &ActionTarget,
) -> Result<ValidatedState, CuaError> {
    let structured = content
        .get("structuredContent")
        .and_then(Value::as_object)
        .ok_or_else(|| CuaError::protocol_mismatch("get_app_state omitted structuredContent"))?;
    let app_bundle_id = structured
        .get("app")
        .and_then(Value::as_object)
        .and_then(|app| app.get("bundleId"))
        .and_then(Value::as_str)
        .ok_or_else(|| CuaError::protocol_mismatch("structuredContent.app.bundleId is missing"))?;
    if app_bundle_id != target.app_bundle_id {
        return Err(CuaError::app_denied(
            "sidecar returned a different app bundle than requested",
        ));
    }
    let window_id = structured
        .get("window")
        .and_then(Value::as_object)
        .and_then(|window| window.get("id"))
        .and_then(Value::as_u64)
        .filter(|window_id| *window_id > 0)
        .ok_or_else(|| CuaError::window_gone("structuredContent.window.id is missing"))?;
    if window_id.to_string() != target.window_id {
        return Err(CuaError::window_gone(
            "sidecar returned a different window than requested",
        ));
    }
    let sidecar_state_epoch = structured
        .get("stateEpoch")
        .and_then(Value::as_u64)
        .ok_or_else(|| CuaError::protocol_mismatch("structuredContent.stateEpoch is missing"))?;
    let snapshot_id = structured
        .get("snapshotId")
        .and_then(Value::as_str)
        .filter(|snapshot_id| !snapshot_id.trim().is_empty())
        .ok_or_else(|| CuaError::protocol_mismatch("structuredContent.snapshotId is missing"))?;
    let window = structured
        .get("window")
        .and_then(Value::as_object)
        .ok_or_else(|| CuaError::protocol_mismatch("structuredContent.window is missing"))?;
    let window_scale =
        optional_positive_f64(window.get("scale"), "structuredContent.window.scale")?;
    let screenshot = match structured.get("screenshot") {
        None | Some(Value::Null) => None,
        Some(Value::Object(screenshot)) => {
            let present = screenshot
                .get("present")
                .and_then(Value::as_bool)
                .ok_or_else(|| {
                    CuaError::protocol_mismatch("structuredContent.screenshot.present is missing")
                })?;
            if present {
                let width = required_positive_u64(screenshot.get("width"), "screenshot.width")?;
                let height = required_positive_u64(screenshot.get("height"), "screenshot.height")?;
                let scale = required_positive_f64(screenshot.get("scale"), "screenshot.scale")?;
                Some(ScreenshotEvidence {
                    width,
                    height,
                    scale,
                })
            } else {
                None
            }
        }
        Some(_) => {
            return Err(CuaError::protocol_mismatch(
                "structuredContent.screenshot must be an object",
            ));
        }
    };
    // Retained next to the screenshot it belongs to. A reported frame wins
    // because it is already in points; otherwise the validated pixel size and
    // capture scale give the same window. Missing geometry stays `None` rather
    // than being guessed, so no pointer is drawn.
    let window_points = window_frame_points(window).or_else(|| {
        screenshot
            .as_ref()
            .and_then(WindowSizePoints::from_screenshot)
    });
    Ok(ValidatedState {
        snapshot_id: snapshot_id.to_string(),
        sidecar_state_epoch,
        evidence: SnapshotEvidence {
            snapshot_id: snapshot_id.to_string(),
            app_bundle_id: target.app_bundle_id.clone(),
            window_id: target.window_id.clone(),
            window_scale,
            screenshot,
            window_points,
        },
    })
}

/// The window frame in points, when the sidecar reported a usable one.
///
/// This is deliberately lenient: an older sidecar may omit `frame`, or report
/// an all-zero frame for an off-screen window. That must not fail a state
/// request; it only means the pointer cannot be normalized from the frame.
fn window_frame_points(window: &serde_json::Map<String, Value>) -> Option<WindowSizePoints> {
    let frame = window.get("frame")?.as_object()?;
    let width = frame
        .get("width")
        .and_then(Value::as_f64)
        .filter(|width| width.is_finite() && *width > 0.0)?;
    let height = frame
        .get("height")
        .and_then(Value::as_f64)
        .filter(|height| height.is_finite() && *height > 0.0)?;
    Some(WindowSizePoints { width, height })
}

/// Normalize the coordinate a coordinate-bearing tool acts on into `0..=1`.
///
/// `click` uses its `x`/`y`; `drag` uses its start (`fromX`/`fromY`) because
/// that is where the Agent pressed down. Arguments are screenshot pixels, so
/// they are divided by the window scale and then by the window size in points.
/// Both axes are clamped to the window edge; a call with unknown window
/// geometry or non-finite coordinates produces no pointer at all.
fn coordinate_pointer(
    tool: &str,
    arguments: &Value,
    evidence: Option<&SnapshotEvidence>,
) -> Option<DshCallPointer> {
    let (x_key, y_key) = match tool {
        crate::tools::TOOL_CLICK => ("x", "y"),
        crate::tools::TOOL_DRAG => ("fromX", "fromY"),
        _ => return None,
    };
    let x = arguments.get(x_key).and_then(Value::as_f64)?;
    let y = arguments.get(y_key).and_then(Value::as_f64)?;
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let evidence = evidence?;
    let screenshot = evidence.screenshot.as_ref()?;
    if !screenshot.scale.is_finite() || screenshot.scale <= 0.0 {
        return None;
    }
    let window = evidence.window_points?;
    DshCallPointer::normalized(
        x / screenshot.scale / window.width,
        y / screenshot.scale / window.height,
    )
}

fn rewrite_get_app_state_identity(content: &mut Value, epoch: u64, snapshot_id: &str) {
    if let Some(structured) = content
        .get_mut("structuredContent")
        .and_then(Value::as_object_mut)
    {
        structured.insert("stateEpoch".to_string(), Value::Number(epoch.into()));
        structured.insert(
            "snapshotId".to_string(),
            Value::String(snapshot_id.to_string()),
        );
    }

    let Some(items) = content.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for item in items {
        if item.get("type").and_then(Value::as_str) != Some("text") {
            continue;
        }
        let Some(text) = item.get("text").and_then(Value::as_str) else {
            continue;
        };
        if let Some(text) = rewrite_canonical_state_line(text, epoch, snapshot_id) {
            item["text"] = Value::String(text);
            return;
        }
    }
}

fn rewrite_canonical_state_line(text: &str, epoch: u64, snapshot_id: &str) -> Option<String> {
    let replacement = format!("state: epoch={epoch} snapshot={snapshot_id}");
    let mut rewritten = String::with_capacity(text.len().max(replacement.len()));
    let mut changed = false;
    for segment in text.split_inclusive('\n') {
        let line = segment
            .strip_suffix('\n')
            .and_then(|line| line.strip_suffix('\r'))
            .or_else(|| segment.strip_suffix('\n'))
            .unwrap_or(segment);
        if !changed && is_canonical_state_line(line) {
            rewritten.push_str(&replacement);
            if let Some(ending) = segment.strip_prefix(line) {
                rewritten.push_str(ending);
            }
            changed = true;
        } else {
            rewritten.push_str(segment);
        }
    }
    changed.then_some(rewritten)
}

fn is_canonical_state_line(line: &str) -> bool {
    let Some(rest) = line.strip_prefix("state: epoch=") else {
        return false;
    };
    let Some((epoch, snapshot_id)) = rest.split_once(" snapshot=") else {
        return false;
    };
    !epoch.is_empty()
        && epoch.bytes().all(|byte| byte.is_ascii_digit())
        && !snapshot_id.is_empty()
        && snapshot_id.bytes().all(|byte| !byte.is_ascii_whitespace())
}

/// The PNG exactly as the sidecar returned it, from the MCP image block.
///
/// The first block that is a PNG image and carries a well-formed base64
/// payload wins. Anything else — a text-only answer, a URL, another MIME type,
/// an empty payload — means there are no pixels to keep.
fn screenshot_png_base64(content: &Value) -> Option<String> {
    content
        .get("content")
        .and_then(Value::as_array)?
        .iter()
        .find_map(|block| {
            let block = block.as_object()?;
            if block.get("type").and_then(Value::as_str) != Some("image") {
                return None;
            }
            if block.get("mimeType").and_then(Value::as_str) != Some("image/png") {
                return None;
            }
            let data = block.get("data").and_then(Value::as_str)?;
            is_png_base64(data).then(|| data.to_string())
        })
}

fn optional_positive_f64(value: Option<&Value>, field: &str) -> Result<Option<f64>, CuaError> {
    let Some(value) = value else {
        return Ok(None);
    };
    let value = value
        .as_f64()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| CuaError::protocol_mismatch(format!("{field} must be a positive number")))?;
    Ok(Some(value))
}

fn required_positive_f64(value: Option<&Value>, field: &str) -> Result<f64, CuaError> {
    optional_positive_f64(value, field)?
        .ok_or_else(|| CuaError::protocol_mismatch(format!("{field} is missing")))
}

fn required_positive_u64(value: Option<&Value>, field: &str) -> Result<u64, CuaError> {
    value
        .and_then(Value::as_u64)
        .filter(|value| *value > 0)
        .ok_or_else(|| CuaError::protocol_mismatch(format!("{field} must be a positive integer")))
}

fn screenshot_unavailable(message: impl Into<String>) -> CuaError {
    CuaError::sidecar_unavailable(format!("SCREENSHOT_UNAVAILABLE: {}", message.into()))
}

fn required_window_id(arguments: &Value) -> Result<String, CuaError> {
    let value = arguments
        .get("windowId")
        .ok_or_else(|| CuaError::state_required("windowId is required"))?;
    if let Some(window_id) = value.as_u64() {
        return Ok(window_id.to_string());
    }
    if let Some(window_id) = value.as_i64() {
        return Ok(window_id.to_string());
    }
    Err(CuaError::state_required(
        "windowId must be an integer window id",
    ))
}

fn required_string(arguments: &Value, field: &str) -> Result<String, CuaError> {
    arguments
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .ok_or_else(|| CuaError::state_required(format!("{field} is required")))
}

fn activity_target_fields(arguments: &Value) -> (Option<String>, Option<String>) {
    (
        arguments
            .get("appBundleId")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned),
        required_window_id(arguments).ok(),
    )
}

fn action_digest(tool: &str, arguments: &Value) -> String {
    let encoded = serde_json::to_vec(arguments).unwrap_or_default();
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in tool.as_bytes().iter().chain(encoded.iter()) {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    format!("{hash:016x}")
}

fn duration_millis(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;
    use std::sync::Condvar;

    use crate::protocol::DshCallActivity;
    #[cfg(unix)]
    use crate::protocol::{FrameEvent, ToolProgressEvent};
    #[cfg(unix)]
    use crate::sidecar_events::SidecarEvent;
    use serde_json::json;

    use super::*;
    use crate::audit::{AuditError, FileAuditSink};

    #[derive(Clone)]
    struct AckRaceSidecar {
        injected: Arc<AtomicUsize>,
    }

    struct SlowSidecar;

    impl SidecarClient for SlowSidecar {
        fn call_tool(&mut self, tool: &str, _arguments: &Value) -> Result<Value, CuaError> {
            std::thread::sleep(Duration::from_millis(80));
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    struct NoScreenshotSidecar {
        calls: Arc<AtomicUsize>,
    }

    impl SidecarClient for NoScreenshotSidecar {
        fn call_tool(&mut self, tool: &str, _arguments: &Value) -> Result<Value, CuaError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    struct MissingScreenshotEvidenceSidecar;

    impl SidecarClient for MissingScreenshotEvidenceSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                return Ok(json!({
                    "content": [{ "type": "text", "text": "state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": { "id": window_id, "scale": 2.0 },
                        "stateEpoch": 1,
                        "snapshotId": format!("snapshot-swift-{window_id}"),
                        "screenshot": {
                            "present": false,
                            "width": null,
                            "height": null,
                            "scale": null
                        }
                    },
                    "isError": false
                }));
            }
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn supports_screenshot_evidence(&mut self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    struct MismatchedScreenshotSidecar;

    impl SidecarClient for MismatchedScreenshotSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                return Ok(json!({
                    "content": [{ "type": "text", "text": "state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": { "id": window_id, "scale": 1.0 },
                        "stateEpoch": 1,
                        "snapshotId": format!("snapshot-swift-{window_id}"),
                        "screenshot": {
                            "present": true,
                            "width": 1600,
                            "height": 1200,
                            "scale": 2.0
                        }
                    },
                    "isError": false
                }));
            }
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn supports_screenshot_evidence(&mut self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    struct GateSidecar {
        release: Arc<(std::sync::Mutex<bool>, Condvar)>,
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    struct PreviewGrantSidecar {
        release: Arc<(std::sync::Mutex<bool>, Condvar)>,
    }

    impl SidecarClient for PreviewGrantSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            let (lock, ready) = &*self.release;
            let released = lock.lock().unwrap();
            let (released, _) = ready
                .wait_timeout_while(released, Duration::from_secs(5), |released| !*released)
                .unwrap();
            if !*released {
                return Err(CuaError::sidecar_unavailable(
                    "test preview sidecar gate timed out",
                ));
            }
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                let include_screenshot = arguments
                    .get("include_screenshot")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let screenshot = if include_screenshot {
                    json!({
                        "present": true,
                        "width": 1600,
                        "height": 1200,
                        "scale": 2.0
                    })
                } else {
                    json!({
                        "present": false,
                        "width": null,
                        "height": null,
                        "scale": null
                    })
                };
                return Ok(json!({
                    "content": [{ "type": "text", "text": "fake state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": { "id": window_id, "scale": 2.0 },
                        "stateEpoch": 1,
                        "snapshotId": format!("snapshot-swift-{window_id}"),
                        "screenshot": screenshot
                    },
                    "isError": false
                }));
            }
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn supports_screenshot_evidence(&mut self) -> bool {
            true
        }

        fn validate_target(&mut self, target: &ActionTarget) -> Result<(), CuaError> {
            if target.app_bundle_id.trim().is_empty() || target.window_id.trim().is_empty() {
                return Err(CuaError::app_denied(
                    "app bundle and window are required before execution",
                ));
            }
            Ok(())
        }
    }

    impl SidecarClient for GateSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            let (lock, ready) = &*self.release;
            let released = lock.lock().unwrap();
            let (released, _) = ready
                .wait_timeout_while(released, Duration::from_secs(2), |released| !*released)
                .unwrap();
            if !*released {
                return Err(CuaError::sidecar_unavailable("test sidecar gate timed out"));
            }
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                return Ok(json!({
                    "content": [{ "type": "text", "text": "state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": { "id": window_id, "scale": 2.0 },
                        "stateEpoch": 1,
                        "snapshotId": format!("snapshot-swift-{window_id}"),
                        "screenshot": {
                            "present": false,
                            "width": null,
                            "height": null,
                            "scale": null
                        }
                    },
                    "isError": false
                }));
            }
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    struct FailingAuditSink;

    struct FailingMutationSidecar;

    impl SidecarClient for FailingMutationSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                return Ok(json!({
                    "content": [{ "type": "text", "text": "state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": { "id": window_id },
                        "stateEpoch": 1,
                        "snapshotId": format!("snapshot-swift-{window_id}")
                    },
                    "isError": false
                }));
            }
            Err(CuaError::sidecar_unavailable(
                "mutation result is intentionally uncertain",
            ))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    impl AuditSink for FailingAuditSink {
        fn persistent(&self) -> bool {
            true
        }

        fn capacity_bytes(&self) -> u64 {
            1
        }

        fn append(&self, _record: &AuditRecord) -> Result<(), AuditError> {
            Err(AuditError::RecordTooLarge)
        }

        fn clear(&self) -> Result<(), AuditError> {
            Err(AuditError::RecordTooLarge)
        }

        fn tail(&self, _limit: usize) -> Result<Vec<AuditRecord>, AuditError> {
            Err(AuditError::RecordTooLarge)
        }

        fn count(&self) -> Result<usize, AuditError> {
            Err(AuditError::RecordTooLarge)
        }
    }

    impl SidecarClient for AckRaceSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                return Ok(json!({
                    "content": [{ "type": "text", "text": "state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": { "id": window_id },
                        "stateEpoch": 1,
                        "snapshotId": format!("snapshot-swift-{window_id}")
                    },
                    "isError": false
                }));
            }
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn call_tool_cancellable(
            &mut self,
            tool: &str,
            arguments: &Value,
            cancel: &SidecarCancelToken,
        ) -> Result<Value, CuaError> {
            if tool != crate::tools::TOOL_CLICK {
                return self.call_tool(tool, arguments);
            }
            let deadline = std::time::Instant::now() + Duration::from_millis(50);
            while !cancel.is_cancelled() && std::time::Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            if cancel.is_cancelled() {
                return Err(CuaError::state_required(
                    "ACK-boundary sidecar call was cancelled",
                ));
            }
            self.injected.fetch_add(1, Ordering::SeqCst);
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    async fn initialize(handle: &BrokerHandle, client: &str, session: &str) {
        let identity = ClientSessionKey::new(client, session);
        let (responder, receiver) = oneshot::channel();
        handle
            .bridge_request(
                identity.clone(),
                BridgeRequest::new(
                    format!("init-{client}-{session}"),
                    BridgeCommand::InitializeClient {
                        client_id: identity.client_id.clone(),
                        session_id: identity.session_id.clone(),
                        protocol_fingerprint: Some("agi-cua/1".to_string()),
                        capabilities: Vec::new(),
                    },
                ),
                responder,
            )
            .await
            .unwrap();
        let response = receiver.await.unwrap();
        assert!(response.error.is_none());
    }

    async fn call(
        handle: &BrokerHandle,
        client: &str,
        session: &str,
        tool: &str,
        arguments: Value,
    ) -> oneshot::Receiver<BridgeResponse> {
        let (responder, receiver) = oneshot::channel();
        handle
            .bridge_request(
                ClientSessionKey::new(client, session),
                BridgeRequest::new(
                    format!("call-{client}-{session}-{tool}"),
                    BridgeCommand::CallTool {
                        client_id: client.to_string(),
                        session_id: session.to_string(),
                        tool: tool.to_string(),
                        arguments,
                        dsh_call: None,
                        via_js: false,
                    },
                ),
                responder,
            )
            .await
            .unwrap();
        receiver
    }

    async fn get_state_binding(
        handle: &BrokerHandle,
        client: &str,
        session: &str,
    ) -> (String, u64) {
        get_state_binding_with_screenshot(handle, client, session, false).await
    }

    async fn get_state_binding_with_screenshot(
        handle: &BrokerHandle,
        client: &str,
        session: &str,
        include_screenshot: bool,
    ) -> (String, u64) {
        let pending = call(
            handle,
            client,
            session,
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": include_screenshot
            }),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                let snapshot = handle.snapshot().await.unwrap();
                if let Some(approval) = snapshot.approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        state_binding(pending.await.unwrap())
    }

    fn state_binding(response: BridgeResponse) -> (String, u64) {
        match response.result.expect("state result") {
            BridgeResult::ToolResult { content } => {
                let structured = content
                    .get("structuredContent")
                    .expect("structured content");
                (
                    structured["snapshotId"]
                        .as_str()
                        .expect("snapshot id")
                        .to_string(),
                    structured["stateEpoch"].as_u64().expect("state epoch"),
                )
            }
            other => panic!("unexpected state result: {other:?}"),
        }
    }

    #[derive(Debug, Default)]
    struct EpochRecordingSidecar {
        calls: std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>,
    }

    impl SidecarClient for EpochRecordingSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            self.calls
                .lock()
                .unwrap()
                .push((tool.to_string(), arguments.clone()));
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                return Ok(json!({
                    "content": [{ "type": "text", "text": "state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": { "id": window_id, "scale": 2.0 },
                        "stateEpoch": 7,
                        "snapshotId": format!("snapshot-swift-{window_id}"),
                        "screenshot": {
                            "present": true,
                            "width": 1600,
                            "height": 1200,
                            "scale": 2.0
                        }
                    },
                    "isError": false
                }));
            }
            Ok(json!({ "content": [{ "type": "text", "text": "ok" }], "isError": false }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn supports_screenshot_evidence(&mut self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    /// The Agent sees the broker's epoch, but actions must carry the epoch the
    /// sidecar minted; forwarding the broker's value makes every action stale.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn actions_forward_the_sidecar_state_epoch() {
        let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            EpochRecordingSidecar {
                calls: std::sync::Arc::clone(&calls),
            },
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let (snapshot_id, agent_epoch) =
            get_state_binding_with_screenshot(&handle, "client", "session", true).await;
        assert_ne!(
            agent_epoch, 7,
            "the broker keeps its own Agent-visible epoch"
        );

        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": agent_epoch,
                "snapshotId": snapshot_id,
                "elementIndex": 1
            }),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        assert!(pending.await.unwrap().error.is_none());

        {
            // Scoped so the guard cannot outlive the assertions: the lint
            // checks the lexical scope, and a later `await` in this test would
            // otherwise look like holding a lock across a yield point.
            let calls = calls.lock().unwrap();
            let (_, click_arguments) = calls
                .iter()
                .find(|(tool, _)| tool == crate::tools::TOOL_CLICK)
                .expect("click reached the sidecar");
            assert_eq!(click_arguments["state_epoch"], json!(7));
            assert_eq!(click_arguments["snapshot_id"], json!(snapshot_id));
        }
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn control_owner_disconnect_returns_the_broker_to_ready() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let (_, _) = get_state_binding_with_screenshot(&handle, "client", "session", false).await;
        assert_eq!(
            handle.snapshot().await.unwrap().state,
            ControlState::Running,
            "an approved state call takes control"
        );

        handle
            .bridge_disconnected(ClientSessionKey::new("client", "session"))
            .await
            .unwrap();
        let snapshot = handle.snapshot().await.unwrap();
        assert_eq!(
            snapshot.state,
            ControlState::Ready,
            "control must be released"
        );
        assert!(snapshot.control_owner.is_none());

        initialize(&handle, "client-2", "session-2").await;
        let response = call(
            &handle,
            "client-2",
            "session-2",
            crate::tools::TOOL_LIST_APPS,
            json!({ "includeInstalled": false }),
        )
        .await
        .await
        .unwrap();
        assert!(
            response.error.is_none(),
            "another client must not inherit a stale control owner"
        );
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approval_result_returns_to_original_bridge_request() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        tokio::time::timeout(
            Duration::from_secs(5),
            initialize(&handle, "client", "session"),
        )
        .await
        .expect("initialize timed out");

        let state_pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": false
            }),
        )
        .await;
        let state_approval_id = tokio::time::timeout(Duration::from_secs(5), handle.snapshot())
            .await
            .expect("state approval snapshot timed out")
            .unwrap()
            .approvals[0]
            .approval_id
            .clone();
        tokio::time::timeout(Duration::from_secs(5), handle.approve(&state_approval_id))
            .await
            .expect("state approval timed out")
            .unwrap();
        let state_response = tokio::time::timeout(Duration::from_secs(5), state_pending)
            .await
            .expect("get_app_state timed out")
            .expect("get_app_state response");
        assert!(state_response.error.is_none());
        let snapshot_id = match state_response.result.expect("state result") {
            BridgeResult::ToolResult { content } => content
                .get("structuredContent")
                .and_then(|structured| structured.get("snapshotId"))
                .and_then(Value::as_str)
                .expect("snapshot id")
                .to_string(),
            other => panic!("unexpected result: {other:?}"),
        };

        let before_approval = tokio::time::timeout(Duration::from_secs(5), handle.snapshot())
            .await
            .expect("snapshot timed out")
            .unwrap();
        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": before_approval.state_epoch,
                "elementIndex": 0,
                "snapshotId": snapshot_id
            }),
        )
        .await;
        let approval_id = {
            let snapshot = tokio::time::timeout(Duration::from_secs(5), handle.snapshot())
                .await
                .expect("approval snapshot timed out")
                .unwrap();
            assert_eq!(snapshot.approval_count, 1);
            snapshot.approvals[0].approval_id.clone()
        };
        let ack = tokio::time::timeout(Duration::from_secs(5), handle.approve(&approval_id))
            .await
            .expect("approve timed out")
            .unwrap();
        assert!(ack.accepted);
        let response = tokio::time::timeout(Duration::from_secs(5), pending)
            .await
            .expect("original bridge response timed out")
            .expect("original bridge response");
        assert!(response.error.is_none());
        assert_eq!(response.request_id, "call-client-session-click");
        tokio::time::timeout(Duration::from_secs(5), runtime.shutdown())
            .await
            .expect("shutdown timed out")
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn takeover_at_approval_ack_cancels_before_sidecar_injection() {
        let injected = Arc::new(AtomicUsize::new(0));
        let sidecar = AckRaceSidecar {
            injected: injected.clone(),
        };
        let runtime = BrokerRuntime::start(BrokerActor::new(ControlState::Ready, sidecar));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let state_pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": false
            }),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        let state_response = state_pending.await.unwrap();
        let snapshot_id = match state_response.result.expect("state result") {
            BridgeResult::ToolResult { content } => content["structuredContent"]["snapshotId"]
                .as_str()
                .unwrap()
                .to_string(),
            other => panic!("unexpected state result: {other:?}"),
        };

        let snapshot = handle.snapshot().await.unwrap();
        let click_pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": snapshot.state_epoch,
                "snapshotId": snapshot_id,
                "elementIndex": 0
            }),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();

        let takeover = tokio::spawn({
            let handle = handle.clone();
            async move { handle.takeover(Some("ACK race test".to_string())).await }
        });
        let response = tokio::time::timeout(Duration::from_secs(5), click_pending)
            .await
            .expect("cancelled click response timed out")
            .unwrap();
        assert!(response.error.is_some());
        let ack = takeover.await.unwrap().unwrap();
        assert_eq!(ack.state, ControlState::Takeover);
        assert_eq!(injected.load(Ordering::SeqCst), 0);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn approval_expiry_is_independent_of_ui_snapshot() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_approval_ttl(Duration::from_millis(10)),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
        )
        .await;
        let response = tokio::time::timeout(Duration::from_secs(2), pending)
            .await
            .expect("approval should expire without a snapshot call")
            .unwrap();
        assert_eq!(
            response.error.expect("expired approval error").code,
            CuaErrorCode::ApprovalDenied
        );
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hard_denied_app_is_rejected_before_an_approval_event() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let response = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.1password.1password",
                "windowId": 1,
                "stateEpoch": 1,
                "snapshotId": "snapshot-1",
                "elementIndex": 0
            }),
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            response.error.expect("hard deny").code,
            CuaErrorCode::AppDenied
        );
        assert_eq!(handle.snapshot().await.unwrap().approval_count, 0);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn default_get_app_state_is_rejected_before_sidecar_without_screenshot_support() {
        let calls = Arc::new(AtomicUsize::new(0));
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            NoScreenshotSidecar {
                calls: calls.clone(),
            },
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let response = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
        )
        .await
        .await
        .unwrap();
        let error = response.error.expect("screenshot request rejected");
        assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
        assert!(error.message.starts_with("SCREENSHOT_UNAVAILABLE:"));
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_eq!(handle.snapshot().await.unwrap().approval_count, 0);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn default_get_app_state_screenshot_is_admitted_when_sidecar_advertises_capability() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        // Default Agent arguments: includeScreenshot is absent, so it defaults
        // to true. Admission must follow the negotiated capability instead of
        // a blanket rejection.
        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                let snapshot = handle.snapshot().await.unwrap();
                if let Some(approval) = snapshot.approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        let response = pending.await.unwrap();
        assert!(
            response.error.is_none(),
            "screenshot request must be admitted"
        );
        match response.result.expect("state result") {
            BridgeResult::ToolResult { content } => {
                let screenshot = &content["structuredContent"]["screenshot"];
                assert_eq!(screenshot["present"], json!(true));
                assert_eq!(screenshot["width"], json!(1600));
                assert_eq!(screenshot["height"], json!(1200));
                assert_eq!(screenshot["scale"], json!(2.0));
            }
            other => panic!("unexpected state result: {other:?}"),
        }
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn requested_screenshot_without_returned_pixels_is_rejected() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            MissingScreenshotEvidenceSidecar,
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        let response = pending.await.unwrap();
        let error = response.error.expect("missing screenshot pixels");
        assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
        assert!(error.message.starts_with("SCREENSHOT_UNAVAILABLE:"));
        assert_eq!(handle.snapshot().await.unwrap().sessions.len(), 1);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coordinate_click_and_drag_without_screenshot_are_rejected_before_approval() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let (snapshot_id, state_epoch) =
            get_state_binding_with_screenshot(&handle, "client", "session", false).await;

        for (tool, arguments) in [
            (
                crate::tools::TOOL_CLICK,
                json!({
                    "appBundleId": "com.example.app",
                    "windowId": 1,
                    "stateEpoch": state_epoch,
                    "snapshotId": snapshot_id,
                    "x": 10.0,
                    "y": 20.0
                }),
            ),
            (
                crate::tools::TOOL_DRAG,
                json!({
                    "appBundleId": "com.example.app",
                    "windowId": 1,
                    "stateEpoch": state_epoch,
                    "snapshotId": snapshot_id,
                    "fromX": 10.0,
                    "fromY": 20.0,
                    "toX": 30.0,
                    "toY": 40.0
                }),
            ),
        ] {
            let response = call(&handle, "client", "session", tool, arguments)
                .await
                .await
                .unwrap();
            let error = response.error.expect("coordinate input rejected");
            assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
            assert!(error.message.starts_with("SCREENSHOT_UNAVAILABLE:"));
        }
        assert_eq!(handle.snapshot().await.unwrap().approval_count, 0);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn matching_screenshot_allows_coordinate_click_then_consumes_evidence() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let (snapshot_id, state_epoch) =
            get_state_binding_with_screenshot(&handle, "client", "session", true).await;
        let arguments = json!({
            "appBundleId": "com.example.app",
            "windowId": 1,
            "stateEpoch": state_epoch,
            "snapshotId": snapshot_id,
            "x": 10.0,
            "y": 20.0
        });
        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            arguments.clone(),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        assert!(pending.await.unwrap().error.is_none());

        let replay = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            arguments,
        )
        .await
        .await
        .unwrap();
        let error = replay.error.expect("consumed evidence rejected");
        assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
        assert!(error.message.starts_with("SCREENSHOT_UNAVAILABLE:"));
        assert_eq!(handle.snapshot().await.unwrap().approval_count, 0);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn window_scale_mismatch_rejects_coordinate_click_before_approval() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            MismatchedScreenshotSidecar,
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let (snapshot_id, state_epoch) =
            get_state_binding_with_screenshot(&handle, "client", "session", true).await;
        let response = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": state_epoch,
                "snapshotId": snapshot_id,
                "x": 10.0,
                "y": 20.0
            }),
        )
        .await
        .await
        .unwrap();
        let error = response.error.expect("mismatch rejected");
        assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
        assert!(error.message.contains("window/scale"));
        assert_eq!(handle.snapshot().await.unwrap().approval_count, 0);
        runtime.shutdown().await.unwrap();
    }

    fn window_evidence(window_points: Option<WindowSizePoints>) -> SnapshotEvidence {
        SnapshotEvidence {
            snapshot_id: "snapshot-1".to_string(),
            app_bundle_id: "com.example.app".to_string(),
            window_id: "1".to_string(),
            window_scale: Some(2.0),
            screenshot: Some(ScreenshotEvidence {
                width: 1600,
                height: 1200,
                scale: 2.0,
            }),
            window_points,
        }
    }

    fn points() -> Option<WindowSizePoints> {
        Some(WindowSizePoints {
            width: 800.0,
            height: 600.0,
        })
    }

    #[test]
    fn coordinate_pointer_normalizes_click_and_drag_into_the_window() {
        let evidence = window_evidence(points());
        // Screenshot pixels are divided by the window scale first, then by the
        // window size in points: 200px @2.0 -> 100pt -> 100/800.
        assert_eq!(
            coordinate_pointer(
                crate::tools::TOOL_CLICK,
                &json!({ "x": 200.0, "y": 300.0 }),
                Some(&evidence)
            ),
            DshCallPointer::normalized(0.125, 0.25)
        );
        // A drag acts at the point where it presses down.
        assert_eq!(
            coordinate_pointer(
                crate::tools::TOOL_DRAG,
                &json!({ "fromX": 400.0, "fromY": 300.0, "toX": 10.0, "toY": 10.0 }),
                Some(&evidence)
            ),
            DshCallPointer::normalized(0.25, 0.25)
        );
        // An element click carries no point at all.
        assert_eq!(
            coordinate_pointer(
                crate::tools::TOOL_CLICK,
                &json!({ "elementIndex": 3 }),
                Some(&evidence)
            ),
            None
        );
        // Tools without coordinates never get a pointer.
        assert_eq!(
            coordinate_pointer(
                crate::tools::TOOL_PRESS_KEY,
                &json!({ "key": "Return" }),
                Some(&evidence)
            ),
            None
        );
    }

    #[test]
    fn coordinate_pointer_is_none_when_the_window_size_is_unknown() {
        let coordinates = json!({ "x": 200.0, "y": 300.0 });
        assert_eq!(
            coordinate_pointer(crate::tools::TOOL_CLICK, &coordinates, None),
            None,
            "no accepted evidence means no window size"
        );
        assert_eq!(
            coordinate_pointer(
                crate::tools::TOOL_CLICK,
                &coordinates,
                Some(&window_evidence(None))
            ),
            None
        );
        let no_screenshot = SnapshotEvidence {
            screenshot: None,
            ..window_evidence(points())
        };
        assert_eq!(
            coordinate_pointer(crate::tools::TOOL_CLICK, &coordinates, Some(&no_screenshot)),
            None
        );
        assert_eq!(
            coordinate_pointer(
                crate::tools::TOOL_CLICK,
                &json!({ "x": 200.0 }),
                Some(&window_evidence(points()))
            ),
            None,
            "a half-specified point is dropped, not guessed"
        );
    }

    #[test]
    fn coordinates_outside_the_window_are_clamped_to_its_edge() {
        let evidence = window_evidence(points());
        assert_eq!(
            coordinate_pointer(
                crate::tools::TOOL_CLICK,
                &json!({ "x": -400.0, "y": 9000.0 }),
                Some(&evidence)
            ),
            DshCallPointer::normalized(0.0, 1.0)
        );
    }

    struct PointerGateSidecar {
        release: Arc<std::sync::atomic::AtomicBool>,
    }

    impl SidecarClient for PointerGateSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            if tool == crate::tools::TOOL_GET_APP_STATE {
                let app = arguments
                    .get("app")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let window_id = arguments
                    .get("window_id")
                    .and_then(Value::as_u64)
                    .unwrap_or_default();
                return Ok(json!({
                    "content": [{ "type": "text", "text": "state" }],
                    "structuredContent": {
                        "app": { "bundleId": app },
                        "window": {
                            "id": window_id,
                            "scale": 2.0,
                            "frame": { "x": 12.0, "y": 24.0, "width": 800.0, "height": 600.0 }
                        },
                        "stateEpoch": 1,
                        "snapshotId": format!("snapshot-swift-{window_id}"),
                        "screenshot": { "present": true, "width": 1600, "height": 1200, "scale": 2.0 }
                    },
                    "isError": false
                }));
            }
            while tool == crate::tools::TOOL_CLICK && !self.release.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(2));
            }
            Ok(json!({ "ok": true, "tool": tool }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn supports_screenshot_evidence(&mut self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn coordinate_click_publishes_a_normalized_pointer_that_survives_completion() {
        let release = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                PointerGateSidecar {
                    release: release.clone(),
                },
            )
            .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let (snapshot_id, state_epoch) =
            get_state_binding_with_screenshot(&handle, "client", "session", true).await;

        let identity = dsh_identity("dsh-session", 4, "pointer-click");
        let pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": state_epoch,
                "snapshotId": snapshot_id,
                "x": 200.0,
                "y": 300.0
            }),
            dsh_proof(identity.clone(), "nonce-pointer-click", "valid-mac"),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(approval) = handle.snapshot().await.unwrap().approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline, "approval timed out");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        wait_for_active_call(&handle).await;

        // The actor is inside the blocking sidecar call, so this reads the
        // shared registry directly.
        let running = wait_for_activity(&handle, &identity, |activity| {
            activity.phase == DshCallPhase::Running && activity.pointer.is_some()
        })
        .await;
        assert_eq!(running.pointer, DshCallPointer::normalized(0.125, 0.25));
        // The UI reads the projection, so assert the exact wire shape too.
        let wire = serde_json::to_value(&running).expect("activity serializes");
        assert_eq!(wire["phase"], "running");
        assert_eq!(wire["pointer"], json!({ "x": 0.125, "y": 0.25 }));

        release.store(true, Ordering::SeqCst);
        let response = pending.await.unwrap();
        assert!(response.error.is_none(), "{response:?}");
        let completed = wait_for_activity(&handle, &identity, |activity| {
            activity.phase == DshCallPhase::Completed
        })
        .await;
        assert_eq!(
            completed.pointer,
            DshCallPointer::normalized(0.125, 0.25),
            "the completed card keeps the point so the badge can sit there"
        );
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn idle_timeout_stops_after_activity_but_not_pending_or_paused() {
        let idle_actor = BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
            .with_idle_timeout(Duration::from_millis(30));
        let runtime = BrokerRuntime::start(idle_actor);
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            handle.snapshot().await.unwrap().state,
            ControlState::Stopped
        );
        runtime.shutdown().await.unwrap();

        let pending_actor = BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
            .with_idle_timeout(Duration::from_millis(30));
        let runtime = BrokerRuntime::start(pending_actor);
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let _pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
        )
        .await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        let snapshot = handle.snapshot().await.unwrap();
        assert_eq!(snapshot.state, ControlState::AwaitingApproval);
        assert_eq!(snapshot.approval_count, 1);
        let approval_id = snapshot.approvals[0].approval_id.clone();
        let _ = handle.deny(&approval_id).await;
        handle.pause(Some("test".to_string())).await.unwrap();
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(handle.snapshot().await.unwrap().state, ControlState::Paused);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stopped_broker_accepts_a_fresh_authenticated_initialize() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_idle_timeout(Duration::from_millis(30)),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            handle.snapshot().await.unwrap().state,
            ControlState::Stopped
        );
        assert_eq!(
            handle
                .stop(Some("idempotent stop".to_string()))
                .await
                .unwrap()
                .state,
            ControlState::Stopped
        );
        assert_eq!(
            handle
                .stop(Some("idempotent stop".to_string()))
                .await
                .unwrap()
                .state,
            ControlState::Stopped
        );

        initialize(&handle, "client", "session").await;
        assert_eq!(handle.snapshot().await.unwrap().state, ControlState::Ready);
        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
        )
        .await;
        let snapshot = handle.snapshot().await.unwrap();
        assert_eq!(snapshot.state, ControlState::AwaitingApproval);
        assert_eq!(snapshot.approval_count, 1);
        let approval_id = snapshot.approvals[0].approval_id.clone();
        let _ = handle.deny(&approval_id).await;
        drop(pending);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn active_call_defers_idle_stop_until_after_completion() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, SlowSidecar)
                .with_idle_timeout(Duration::from_millis(30)),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let response = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
        )
        .await
        .await
        .unwrap();
        assert!(response.error.is_none());
        assert_eq!(handle.snapshot().await.unwrap().state, ControlState::Ready);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(
            handle.snapshot().await.unwrap().state,
            ControlState::Stopped
        );
        runtime.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sidecar_progress_requires_the_active_event_correlation_and_frames_are_dropped() {
        let release = Arc::new((std::sync::Mutex::new(false), Condvar::new()));
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            GateSidecar {
                release: release.clone(),
            },
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let mut subscription = handle.subscribe();
        let pending = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
        )
        .await;
        while !handle.shared().has_active_call() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let mailbox = handle.sidecar_event_mailbox();
        let event_correlation_id = handle
            .shared()
            .active_event_correlation_for_test()
            .expect("active event correlation");

        mailbox
            .send(SidecarEventMessage {
                request_id: "another-request".to_string(),
                event: SidecarEvent::tool_progress(
                    "wrong-request",
                    ToolProgressEvent {
                        tool: crate::tools::TOOL_LIST_APPS.to_string(),
                        message: "must not leak".to_string(),
                        percent: Some(10.0),
                    },
                ),
            })
            .await
            .unwrap();
        mailbox
            .send(SidecarEventMessage {
                request_id: event_correlation_id.clone(),
                event: SidecarEvent::frame(
                    "frame-1",
                    FrameEvent {
                        window_id: "1".to_string(),
                        width: 1,
                        height: 1,
                        scale: 1.0,
                        encoding: "raw".to_string(),
                        data: vec![1, 2, 3],
                    },
                ),
            })
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(50), subscription.recv())
                .await
                .is_err()
        );

        mailbox
            .send(SidecarEventMessage {
                request_id: event_correlation_id.clone(),
                event: SidecarEvent::tool_progress(
                    "progress-1",
                    ToolProgressEvent {
                        tool: crate::tools::TOOL_LIST_APPS.to_string(),
                        message: "raw progress text must not leak".to_string(),
                        percent: Some(42.0),
                    },
                ),
            })
            .await
            .unwrap();
        let event = tokio::time::timeout(Duration::from_secs(2), subscription.recv())
            .await
            .expect("progress event")
            .unwrap();
        match event.event {
            BridgeEventKind::ToolProgress { progress } => {
                assert_eq!(progress.tool, crate::tools::TOOL_LIST_APPS);
                assert_eq!(progress.message, "sidecar progress");
                assert_eq!(progress.percent, Some(42.0));
            }
            other => panic!("unexpected progress event: {other:?}"),
        }

        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        let response = pending.await.unwrap();
        assert!(response.error.is_none());

        mailbox
            .send(SidecarEventMessage {
                request_id: event_correlation_id,
                event: SidecarEvent::tool_progress(
                    "stale-progress",
                    ToolProgressEvent {
                        tool: crate::tools::TOOL_LIST_APPS.to_string(),
                        message: "stale".to_string(),
                        percent: Some(90.0),
                    },
                ),
            })
            .await
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(100), subscription.recv())
                .await
                .is_err()
        );
        runtime.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn preview_grant_admits_matching_frames_and_clears_on_pause() {
        let release = Arc::new((std::sync::Mutex::new(false), Condvar::new()));
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            PreviewGrantSidecar {
                release: release.clone(),
            },
        ));
        let handle = runtime.handle();
        initialize(&handle, "preview-client", "preview-session").await;
        let request_id = "call-preview-client-preview-session-get_app_state".to_string();
        let pending = call(
            &handle,
            "preview-client",
            "preview-session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": false
            }),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                let snapshot = handle.snapshot().await.unwrap();
                if let Some(approval) = snapshot.approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline);
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        while !handle.shared().has_active_call() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let mailbox = handle.sidecar_event_mailbox();
        let owner = ClientSessionKey::new("preview-client", "preview-session");
        let preview_store = live_preview_store();
        let session_frames = || lock_preview(&preview_store).session_frames(&owner);

        let admissible = |encoding: &str, window_id: &str, width: u32| FrameEvent {
            window_id: window_id.to_string(),
            width,
            height: 312,
            scale: 2.0,
            encoding: encoding.to_string(),
            data: vec![0xFF, 0xD8, 0xFF, 0xD9],
        };

        mailbox
            .send(SidecarEventMessage {
                request_id: request_id.clone(),
                event: SidecarEvent::frame("frame-ok", admissible("jpeg", "1", 480)),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        let frames = session_frames();
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].window_id, "1");

        for event_id in [
            "frame-png",
            "frame-window",
            "frame-wide",
            "frame-stale-request",
        ] {
            let (encoding, window_id, width, req) = match event_id {
                "frame-png" => ("png", "1", 480u32, request_id.as_str()),
                "frame-window" => ("jpeg", "2", 480, request_id.as_str()),
                "frame-wide" => ("jpeg", "1", 641, request_id.as_str()),
                _ => ("jpeg", "1", 480, "no-such-request"),
            };
            mailbox
                .send(SidecarEventMessage {
                    request_id: req.to_string(),
                    event: SidecarEvent::frame(event_id, admissible(encoding, window_id, width)),
                })
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(10)).await;
            let frames = session_frames();
            assert_eq!(frames.len(), 1, "unexpected frame count after {event_id}");
            assert_eq!(frames[0].window_id, "1");
        }

        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        let response = pending.await.unwrap();
        assert!(response.error.is_none());

        handle.pause(None).await.unwrap();
        assert!(session_frames().is_empty());

        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mutating_dispatch_consumes_only_the_owner_snapshot() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        initialize(&handle, "client-a", "session-a").await;
        initialize(&handle, "client-b", "session-b").await;
        let (snapshot_id, state_epoch) = get_state_binding(&handle, "client-a", "session-a").await;
        let click_args = json!({
            "appBundleId": "com.example.app",
            "windowId": 1,
            "stateEpoch": state_epoch,
            "snapshotId": snapshot_id,
            "elementIndex": 0
        });
        let pending = call(
            &handle,
            "client-a",
            "session-a",
            crate::tools::TOOL_CLICK,
            click_args.clone(),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        assert!(pending.await.unwrap().error.is_none());

        let stale = call(
            &handle,
            "client-a",
            "session-a",
            crate::tools::TOOL_CLICK,
            click_args,
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            stale.error.expect("stale snapshot").code,
            CuaErrorCode::StaleElement
        );
        let snapshot = handle.snapshot().await.unwrap();
        assert_eq!(snapshot.approval_count, 0);
        assert_eq!(snapshot.sessions.len(), 2);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn uncertain_mutation_failure_still_consumes_snapshot_without_clearing_sessions() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FailingMutationSidecar,
        ));
        let handle = runtime.handle();
        initialize(&handle, "client-a", "session-a").await;
        initialize(&handle, "client-b", "session-b").await;
        let (snapshot_id, state_epoch) = get_state_binding(&handle, "client-a", "session-a").await;
        let click_args = json!({
            "appBundleId": "com.example.app",
            "windowId": 1,
            "stateEpoch": state_epoch,
            "snapshotId": snapshot_id,
            "elementIndex": 0
        });
        let pending = call(
            &handle,
            "client-a",
            "session-a",
            crate::tools::TOOL_CLICK,
            click_args.clone(),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        assert_eq!(
            pending
                .await
                .unwrap()
                .error
                .expect("uncertain mutation error")
                .code,
            CuaErrorCode::SidecarUnavailable
        );

        let stale = call(
            &handle,
            "client-a",
            "session-a",
            crate::tools::TOOL_CLICK,
            click_args,
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            stale.error.expect("stale after uncertain failure").code,
            CuaErrorCode::StaleElement
        );
        let snapshot = handle.snapshot().await.unwrap();
        assert_eq!(snapshot.sessions.len(), 2);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_sink_records_metadata_and_clear_without_raw_payloads() {
        let dir = std::env::temp_dir().join(format!(
            "agi-cua-broker-audit-{}-{}",
            std::process::id(),
            now_unix_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("computer-use-audit.jsonl");
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_audit_sink(FileAuditSink::new(path)),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let response = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
        )
        .await
        .await
        .unwrap();
        assert!(response.error.is_none());
        handle
            .bridge_disconnected(ClientSessionKey::new("client", "session"))
            .await
            .unwrap();

        let tail = handle.audit_tail(10).await.unwrap();
        assert!(tail.persistent);
        assert!(tail.error.is_none());
        assert!(tail.records.iter().any(|record| {
            record.kind == AuditKind::Tool
                && record.tool.as_deref() == Some(crate::tools::TOOL_LIST_APPS)
                && record.protocol_fingerprint.as_deref() == Some("agi-cua/1")
        }));
        assert!(tail
            .records
            .iter()
            .any(|record| record.kind == AuditKind::BridgeDisconnected));
        let serialized = serde_json::to_string(&tail.records).unwrap();
        assert!(!serialized.contains("hello"));
        assert!(!serialized.contains("screenshot"));

        let ack = handle.clear_audit().await.unwrap();
        assert!(ack.cleared);
        assert!(handle.audit_tail(10).await.unwrap().records.is_empty());
        runtime.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audit_persistence_failure_is_reported_not_faked() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_audit_sink(FailingAuditSink),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let response = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
        )
        .await
        .await
        .unwrap();
        assert!(response.error.is_none());
        let snapshot = handle.snapshot().await.unwrap();
        assert!(snapshot.audit.persistent);
        assert!(snapshot.audit.records.is_none());
        assert!(snapshot.audit.last_error.is_some());
        let ack = handle.clear_audit().await.unwrap();
        assert!(!ack.cleared);
        assert!(ack.error.is_some());
        runtime.shutdown().await.unwrap();
    }

    /// A sidecar whose `get_app_state` answers with real pixels, a structured
    /// "present" claim, or neither — the three cases the broker must tell apart.
    struct PixelSidecar {
        png_base64: Option<String>,
        mime_type: &'static str,
        include_image_block: bool,
    }

    impl PixelSidecar {
        fn with_pixels(png_base64: String) -> Self {
            Self {
                png_base64: Some(png_base64),
                mime_type: "image/png",
                include_image_block: true,
            }
        }

        fn without_pixels() -> Self {
            Self {
                png_base64: None,
                mime_type: "image/png",
                include_image_block: false,
            }
        }
    }

    impl SidecarClient for PixelSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            if tool != crate::tools::TOOL_GET_APP_STATE {
                return Ok(json!({ "ok": true, "tool": tool }));
            }
            let app = arguments
                .get("app")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let window_id = arguments
                .get("window_id")
                .and_then(Value::as_u64)
                .unwrap_or_default();
            let include_screenshot = arguments
                .get("include_screenshot")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let mut content = vec![json!({ "type": "text", "text": "state" })];
            if include_screenshot && self.include_image_block {
                if let Some(png) = self.png_base64.clone() {
                    content.push(json!({
                        "type": "image",
                        "data": png,
                        "mimeType": self.mime_type
                    }));
                }
            }
            Ok(json!({
                "content": content,
                "structuredContent": {
                    "app": { "bundleId": app },
                    "window": { "id": window_id, "scale": 2.0 },
                    "stateEpoch": 1,
                    "snapshotId": format!("snapshot-swift-{window_id}"),
                    "screenshot": {
                        "present": include_screenshot,
                        "width": include_screenshot.then_some(1600),
                        "height": include_screenshot.then_some(1200),
                        "scale": include_screenshot.then_some(2.0)
                    }
                },
                "isError": false
            }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn supports_screenshot_evidence(&mut self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    struct CanonicalStateSidecar {
        press_key_arguments: Arc<Mutex<Vec<Value>>>,
    }

    impl SidecarClient for CanonicalStateSidecar {
        fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
            if tool == crate::tools::TOOL_GET_APP_STATE {
                return Ok(json!({
                    "content": [
                        {
                            "type": "text",
                            "text": "app: Example [com.example.app] pid=4242\nwindowId: 1\nstate: epoch=1 snapshot=snapshot-1\nwindow: \"Example Window\" @0,0 800x600pt\nscreenshot: 1600x1200px  scale=2.0\n\nelements: 2  changed: 2\nAXWindow \"Example Window\"\n  AXButton \"Continue\" #0\n"
                        },
                        {
                            "type": "image",
                            "data": crate::thumbnails::png_base64(640),
                            "mimeType": "image/png"
                        }
                    ],
                    "structuredContent": {
                        "app": { "bundleId": "com.example.app" },
                        "window": { "id": 1, "scale": 2.0 },
                        "stateEpoch": 1,
                        "snapshotId": "snapshot-1",
                        "screenshot": {
                            "present": true,
                            "width": 1600,
                            "height": 1200,
                            "scale": 2.0
                        }
                    },
                    "isError": false
                }));
            }
            if tool == crate::tools::TOOL_PRESS_KEY {
                self.press_key_arguments
                    .lock()
                    .unwrap()
                    .push(arguments.clone());
            }
            Ok(json!({ "content": [{ "type": "text", "text": "ok" }], "isError": false }))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }

        fn supports_screenshot_evidence(&mut self) -> bool {
            true
        }

        fn validate_target(&mut self, _target: &ActionTarget) -> Result<(), CuaError> {
            Ok(())
        }
    }

    fn thumbnail_store() -> Arc<Mutex<crate::thumbnails::ThumbnailStore>> {
        Arc::new(Mutex::new(crate::thumbnails::ThumbnailStore::new()))
    }

    fn stored_views(
        store: &Arc<Mutex<crate::thumbnails::ThumbnailStore>>,
    ) -> Vec<crate::thumbnails::ThumbnailView> {
        store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .snapshot()
    }

    /// Run one `get_app_state` through its approval and return the answer.
    async fn get_app_state_response(
        handle: &BrokerHandle,
        client: &str,
        session: &str,
        include_screenshot: bool,
    ) -> BridgeResponse {
        let pending = call(
            handle,
            client,
            session,
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": include_screenshot
            }),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                let snapshot = handle.snapshot().await.unwrap();
                if let Some(approval) = snapshot.approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline, "approval timed out");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        pending.await.unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_admitted_screenshot_is_readable_as_a_thumbnail() {
        let png = crate::thumbnails::png_base64(640);
        let store = thumbnail_store();
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, PixelSidecar::with_pixels(png.clone()))
                .with_thumbnail_store(store.clone()),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let response = get_app_state_response(&handle, "client", "session", true).await;
        assert!(response.error.is_none());

        let views = stored_views(&store);
        assert_eq!(views.len(), 1);
        let view = &views[0];
        assert_eq!(view.client_id, "client");
        assert_eq!(view.session_id, "session");
        assert_eq!(view.snapshot_id, "snapshot-swift-1");
        assert_eq!(view.app_bundle_id, "com.example.app");
        assert_eq!(view.window_id, "1");
        assert_eq!(view.width, 1600);
        assert_eq!(view.height, 1200);
        assert_eq!(view.scale, 2.0);
        assert_eq!(view.png_base64.as_deref(), Some(png.as_str()));
        assert!(!view.stale);
        assert!(view.captured_at_unix_ms > 0);

        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_state_without_pixels_never_becomes_a_thumbnail() {
        let store = thumbnail_store();
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, PixelSidecar::without_pixels())
                .with_thumbnail_store(store.clone()),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        // The structured claim says "present" but no image block came back:
        // there are no pixels, so there is nothing to show and nothing stored.
        let _ = get_app_state_response(&handle, "client", "session", true).await;
        assert!(stored_views(&store).is_empty());

        runtime.shutdown().await.unwrap();
        assert!(stored_views(&store).is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_non_png_image_block_is_not_evidence() {
        let store = thumbnail_store();
        let mut sidecar = PixelSidecar::with_pixels(crate::thumbnails::png_base64(640));
        sidecar.mime_type = "image/jpeg";
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, sidecar).with_thumbnail_store(store.clone()),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let _ = get_app_state_response(&handle, "client", "session", true).await;
        assert!(stored_views(&store).is_empty());

        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_screenshot_the_agent_did_not_ask_for_is_not_stored() {
        let store = thumbnail_store();
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                PixelSidecar::with_pixels(crate::thumbnails::png_base64(640)),
            )
            .with_thumbnail_store(store.clone()),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let response = get_app_state_response(&handle, "client", "session", false).await;
        assert!(response.error.is_none());
        assert!(stored_views(&store).is_empty());

        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn get_app_state_rewrites_canonical_text_identity_for_bound_actions() {
        let press_key_arguments = Arc::new(Mutex::new(Vec::new()));
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                CanonicalStateSidecar {
                    press_key_arguments: Arc::clone(&press_key_arguments),
                },
            )
            .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let state_identity = dsh_identity("dsh-session", 12, "canonical-state");
        let state_pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": true
            }),
            dsh_proof(state_identity, "nonce-canonical-state", "valid-mac"),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(approval) = handle.snapshot().await.unwrap().approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline, "approval timed out");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        let response = state_pending.await.unwrap();
        assert!(response.error.is_none());
        let content = match response.result.expect("state result") {
            BridgeResult::ToolResult { content } => content,
            other => panic!("unexpected state result: {other:?}"),
        };

        let epoch = content["structuredContent"]["stateEpoch"]
            .as_u64()
            .expect("broker epoch");
        let snapshot_id = content["structuredContent"]["snapshotId"]
            .as_str()
            .expect("snapshot id");
        assert_eq!(snapshot_id, "snapshot-1");
        assert_ne!(epoch, 1, "broker must publish its own epoch");
        let expected_state_line = format!("state: epoch={epoch} snapshot={snapshot_id}");
        let expected_text = format!(
            "app: Example [com.example.app] pid=4242\nwindowId: 1\n{expected_state_line}\nwindow: \"Example Window\" @0,0 800x600pt\nscreenshot: 1600x1200px  scale=2.0\n\nelements: 2  changed: 2\nAXWindow \"Example Window\"\n  AXButton \"Continue\" #0\n"
        );
        assert_eq!(content["content"][0]["text"], expected_text);
        assert_eq!(content["content"][1]["type"], "image");
        assert_eq!(content["content"][1]["mimeType"], "image/png");
        assert!(content["content"][1]["data"]
            .as_str()
            .is_some_and(|data| !data.is_empty()));

        let press_identity = dsh_identity("dsh-session", 12, "canonical-press");
        let press_pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_PRESS_KEY,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": epoch,
                "snapshotId": snapshot_id,
                "key": "Return"
            }),
            dsh_proof(press_identity, "nonce-canonical-press", "valid-mac"),
        )
        .await;
        let press_approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                let snapshot = handle.snapshot().await.unwrap();
                if let Some(approval) = snapshot
                    .approvals
                    .iter()
                    .find(|approval| approval.tool == crate::tools::TOOL_PRESS_KEY)
                {
                    break approval.approval_id.clone();
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "press_key with the returned broker identity must reach approval"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&press_approval_id).await.unwrap();
        assert!(press_pending.await.unwrap().error.is_none());
        assert_eq!(press_key_arguments.lock().unwrap().len(), 1);

        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn losing_control_forgets_the_frames() {
        let store = thumbnail_store();
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                PixelSidecar::with_pixels(crate::thumbnails::png_base64(640)),
            )
            .with_thumbnail_store(store.clone()),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let response = get_app_state_response(&handle, "client", "session", true).await;
        assert!(response.error.is_none());
        assert_eq!(stored_views(&store).len(), 1);

        handle.pause(Some("user paused".to_string())).await.unwrap();
        assert!(stored_views(&store).is_empty());

        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_oversized_frame_is_kept_as_stale_metadata() {
        let store = thumbnail_store();
        let oversized =
            crate::thumbnails::png_base64(crate::thumbnails::MAX_THUMBNAIL_PNG_BYTES + 3);
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, PixelSidecar::with_pixels(oversized))
                .with_thumbnail_store(store.clone()),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let response = get_app_state_response(&handle, "client", "session", true).await;
        assert!(response.error.is_none());

        let views = stored_views(&store);
        assert_eq!(views.len(), 1);
        assert!(views[0].stale);
        assert_eq!(views[0].png_base64, None);

        runtime.shutdown().await.unwrap();
    }
    fn dsh_identity(session: &str, turn: u64, call: &str) -> DshCallIdentity {
        DshCallIdentity {
            session_id: session.to_string(),
            turn,
            call_id: call.to_string(),
            root_call_id: format!("root-{call}"),
        }
    }

    fn dsh_proof(identity: DshCallIdentity, nonce: &str, mac: &str) -> DshCallProof {
        DshCallProof {
            identity,
            issued_at_unix_ms: i64::try_from(now_unix_ms()).unwrap_or(i64::MAX),
            nonce: nonce.to_string(),
            mac: mac.to_string(),
        }
    }

    fn accepting_verifier(proof: &DshCallProof, raw_tool: &str) -> bool {
        proof.mac == "valid-mac" && !raw_tool.trim().is_empty()
    }

    async fn scoped_call(
        handle: &BrokerHandle,
        client: &str,
        session: &str,
        tool: &str,
        arguments: Value,
        proof: DshCallProof,
    ) -> oneshot::Receiver<BridgeResponse> {
        scoped_call_with_request_id(
            handle,
            client,
            session,
            &format!("call-{client}-{session}-{tool}"),
            tool,
            arguments,
            proof,
        )
        .await
    }

    async fn scoped_call_with_request_id(
        handle: &BrokerHandle,
        client: &str,
        session: &str,
        request_id: &str,
        tool: &str,
        arguments: Value,
        proof: DshCallProof,
    ) -> oneshot::Receiver<BridgeResponse> {
        let (responder, receiver) = oneshot::channel();
        handle
            .bridge_request(
                ClientSessionKey::new(client, session),
                BridgeRequest::new(
                    request_id,
                    BridgeCommand::CallTool {
                        client_id: client.to_string(),
                        session_id: session.to_string(),
                        tool: tool.to_string(),
                        arguments,
                        dsh_call: Some(proof),
                        via_js: true,
                    },
                ),
                responder,
            )
            .await
            .unwrap();
        receiver
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    async fn wait_for_active_call(handle: &BrokerHandle) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        while !handle.shared().has_active_call() {
            assert!(
                tokio::time::Instant::now() < deadline,
                "active call timed out"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    async fn wait_for_activity(
        handle: &BrokerHandle,
        identity: &DshCallIdentity,
        predicate: impl Fn(&DshCallActivity) -> bool,
    ) -> DshCallActivity {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let snapshot = handle.activity_snapshot();
            if let Some(activity) = snapshot
                .activities
                .into_iter()
                .find(|activity| &activity.identity == identity && predicate(activity))
            {
                return activity;
            }
            assert!(tokio::time::Instant::now() < deadline, "activity timed out");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn forged_proof_and_nonce_replay_fail_closed_before_any_activity() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let identity = dsh_identity("dsh-session", 1, "call-1");
        let forged = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(identity.clone(), "nonce-forged", "forged-mac"),
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            forged.error.expect("forged proof rejected").code,
            CuaErrorCode::ProtocolMismatch
        );
        assert!(handle.activity_snapshot().activities.is_empty());

        let proof = dsh_proof(identity.clone(), "nonce-once", "valid-mac");
        let accepted = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            proof.clone(),
        )
        .await
        .await
        .unwrap();
        assert!(accepted.error.is_none());
        let activity = wait_for_activity(&handle, &identity, |activity| {
            activity.phase == DshCallPhase::Completed
        })
        .await;
        assert_eq!(activity.phase, DshCallPhase::Completed);

        let replay = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            proof,
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            replay.error.expect("nonce replay rejected").code,
            CuaErrorCode::Busy
        );
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proof_verifier_receives_the_raw_tool_and_a_different_tool_never_starts_work() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let calls = Arc::new(AtomicUsize::new(0));
        let verifier_seen = seen.clone();
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                NoScreenshotSidecar {
                    calls: calls.clone(),
                },
            )
            .with_dsh_call_verifier(move |proof, raw_tool| {
                verifier_seen
                    .lock()
                    .unwrap()
                    .push((raw_tool.to_string(), proof.clone()));
                proof.mac == format!("mac:{raw_tool}")
            }),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let accepted_proof = dsh_proof(
            dsh_identity("dsh-session", 1, "raw-tool-accepted"),
            "nonce-raw-tool-accepted",
            "mac:list_apps",
        );
        let accepted = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            accepted_proof.clone(),
        )
        .await
        .await
        .unwrap();
        assert!(accepted.error.is_none());
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let mismatched_proof = dsh_proof(
            dsh_identity("dsh-session", 1, "raw-tool-mismatched"),
            "nonce-raw-tool-mismatched",
            "mac:list_apps",
        );
        let rejected = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
            mismatched_proof.clone(),
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            rejected.error.expect("tool mismatch rejected").code,
            CuaErrorCode::ProtocolMismatch
        );
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "verification must fail before sidecar work"
        );

        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.len(), 2);
            assert_eq!(seen[0].0, crate::tools::TOOL_LIST_APPS);
            assert_eq!(seen[0].1, accepted_proof);
            assert_eq!(seen[1].0, crate::tools::TOOL_GET_APP_STATE);
            assert_eq!(seen[1].1, mismatched_proof);
        }
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn replay_rejection_does_not_bind_the_connection_scope() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client-a", "session-a").await;
        initialize(&handle, "client-b", "session-b").await;

        let proof = dsh_proof(
            dsh_identity("dsh-session", 1, "scope-replay"),
            "nonce-scope-replay",
            "valid-mac",
        );
        let first = scoped_call(
            &handle,
            "client-a",
            "session-a",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            proof.clone(),
        )
        .await
        .await
        .unwrap();
        assert!(first.error.is_none());

        let replay = scoped_call(
            &handle,
            "client-b",
            "session-b",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            proof,
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            replay.error.expect("replay rejected").code,
            CuaErrorCode::Busy
        );

        let fresh_turn = dsh_identity("dsh-session", 2, "scope-after-replay");
        let accepted = scoped_call(
            &handle,
            "client-b",
            "session-b",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(fresh_turn.clone(), "nonce-scope-after-replay", "valid-mac"),
        )
        .await
        .await
        .unwrap();
        assert!(
            accepted.error.is_none(),
            "failed replay must not bind the connection to the old turn"
        );
        wait_for_activity(&handle, &fresh_turn, |activity| {
            activity.phase == DshCallPhase::Completed
        })
        .await;
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn proof_scope_allows_calls_within_one_turn_and_rejects_turn_switch_or_identity_reuse() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let first = dsh_identity("dsh-session", 4, "call-a");
        let second = dsh_identity("dsh-session", 4, "call-b");
        for (identity, nonce) in [
            (first.clone(), "scope-nonce-a"),
            (second.clone(), "scope-nonce-b"),
        ] {
            let response = scoped_call(
                &handle,
                "client",
                "session",
                crate::tools::TOOL_LIST_APPS,
                json!({}),
                dsh_proof(identity, nonce, "valid-mac"),
            )
            .await
            .await
            .unwrap();
            assert!(response.error.is_none());
        }

        let replay_identity = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(first.clone(), "scope-nonce-reused-identity", "valid-mac"),
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            replay_identity.error.expect("identity reuse rejected").code,
            CuaErrorCode::Busy
        );

        let turn_switch = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(
                dsh_identity("dsh-session", 5, "call-c"),
                "scope-nonce-turn-switch",
                "valid-mac",
            ),
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            turn_switch
                .error
                .expect("one bridge connection cannot switch DSH turns")
                .code,
            CuaErrorCode::ProtocolMismatch
        );

        let activities = handle.activity_snapshot().activities;
        assert_eq!(activities.len(), 2);
        assert_eq!(activities[0].identity, first);
        assert_eq!(activities[1].identity, second);
        assert!(activities
            .iter()
            .all(|activity| activity.phase == DshCallPhase::Completed));
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scoped_proof_fails_closed_without_a_verifier_while_legacy_calls_work() {
        let runtime = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let identity = dsh_identity("dsh-session", 1, "no-verifier");
        let rejected = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(identity, "nonce-no-verifier", "valid-mac"),
        )
        .await
        .await
        .unwrap();
        assert_eq!(
            rejected.error.expect("scoped proof fail-closed").code,
            CuaErrorCode::ProtocolMismatch
        );
        assert!(handle.activity_snapshot().activities.is_empty());

        let legacy = call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
        )
        .await
        .await
        .unwrap();
        assert!(legacy.error.is_none(), "legacy unscoped calls keep working");
        assert!(handle.activity_snapshot().activities.is_empty());
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn two_sessions_and_turns_stay_separate_and_stale_takeover_is_busy() {
        let runtime = BrokerRuntime::start(
            BrokerActor::new(ControlState::Ready, FakeSidecarClient::default())
                .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client-a", "session-a").await;
        initialize(&handle, "client-b", "session-b").await;

        let first = dsh_identity("dsh-session", 1, "call-a");
        let second = dsh_identity("dsh-session", 2, "call-b");
        for (client, session, identity, nonce) in [
            ("client-a", "session-a", first.clone(), "nonce-a"),
            ("client-b", "session-b", second.clone(), "nonce-b"),
        ] {
            let response = scoped_call(
                &handle,
                client,
                session,
                crate::tools::TOOL_LIST_APPS,
                json!({}),
                dsh_proof(identity, nonce, "valid-mac"),
            )
            .await
            .await
            .unwrap();
            assert!(response.error.is_none());
        }
        let activities = handle.activity_snapshot().activities;
        assert_eq!(activities.len(), 2);
        assert!(activities
            .iter()
            .all(|activity| activity.phase == DshCallPhase::Completed));
        assert!(activities
            .iter()
            .any(|activity| activity.identity.turn == 1));
        assert!(activities
            .iter()
            .any(|activity| activity.identity.turn == 2));

        // A new pending call in turn 2 must not be cancellable by turn 1.
        let pending_identity = dsh_identity("dsh-session", 2, "pending-b");
        let pending = scoped_call(
            &handle,
            "client-b",
            "session-b",
            crate::tools::TOOL_GET_APP_STATE,
            json!({ "appBundleId": "com.example.app", "windowId": 1 }),
            dsh_proof(pending_identity.clone(), "nonce-pending-b", "valid-mac"),
        )
        .await;
        let pending_activity = wait_for_activity(&handle, &pending_identity, |activity| {
            activity.phase == DshCallPhase::AwaitingApproval
        })
        .await;
        assert_eq!(
            pending_activity.app_bundle_id.as_deref(),
            Some("com.example.app")
        );
        assert_eq!(pending_activity.window_id.as_deref(), Some("1"));
        let projection = handle.activity_snapshot();
        assert_eq!(projection.state, ControlState::AwaitingApproval);
        assert_eq!(
            projection.actionable_identity.as_ref(),
            Some(&pending_identity)
        );
        assert_eq!(
            projection
                .actionable_owner
                .as_ref()
                .map(|owner| owner.client_id.as_str()),
            Some("client-b")
        );
        assert!(projection
            .actionable_approval_id
            .as_deref()
            .is_some_and(|approval_id| approval_id.starts_with("approval-")));

        let stale = handle
            .takeover_for(first, Some("old ui".to_string()))
            .await
            .expect_err("completed turn is stale");
        assert_eq!(stale.code, CuaErrorCode::Busy);
        assert_eq!(
            handle.snapshot().await.unwrap().state,
            ControlState::AwaitingApproval,
            "a stale takeover must not change global state"
        );
        let still_pending = wait_for_activity(&handle, &pending_identity, |activity| {
            activity.phase == DshCallPhase::AwaitingApproval
        })
        .await;
        assert_eq!(still_pending.phase, DshCallPhase::AwaitingApproval);

        let ack = handle
            .takeover_for(pending_identity.clone(), Some("user took over".to_string()))
            .await
            .expect("exact identity takeover");
        assert!(ack.accepted);
        assert_eq!(ack.state, ControlState::Takeover);
        let response = pending.await.unwrap();
        assert_eq!(
            response.error.expect("pending call cancelled").code,
            CuaErrorCode::StateRequired
        );
        let taken = wait_for_activity(&handle, &pending_identity, |activity| {
            activity.phase == DshCallPhase::Takeover
        })
        .await;
        assert_eq!(taken.phase, DshCallPhase::Takeover);
        runtime.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn mailbox_progress_updates_only_the_scoped_identity() {
        let release = Arc::new((std::sync::Mutex::new(false), Condvar::new()));
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                GateSidecar {
                    release: release.clone(),
                },
            )
            .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let identity = dsh_identity("dsh-session", 3, "progress-call");
        let pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": false
            }),
            dsh_proof(identity.clone(), "nonce-progress", "valid-mac"),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(approval) = handle.snapshot().await.unwrap().approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline, "approval timed out");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        wait_for_active_call(&handle).await;

        handle
            .sidecar_event_mailbox()
            .send(SidecarEventMessage {
                request_id: handle
                    .shared()
                    .active_event_correlation_for_test()
                    .expect("active event correlation"),
                event: SidecarEvent::tool_progress(
                    "progress-real",
                    ToolProgressEvent {
                        tool: crate::tools::TOOL_GET_APP_STATE.to_string(),
                        message: "reading the approved window".to_string(),
                        percent: Some(42.0),
                    },
                ),
            })
            .await
            .unwrap();
        // The actor is inside the blocking sidecar call, so read the shared
        // registry directly instead of asking the actor for a snapshot.
        let activity = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(activity) =
                    handle
                        .activity_snapshot()
                        .activities
                        .into_iter()
                        .find(|activity| {
                            activity.identity == identity && activity.percent == Some(42.0)
                        })
                {
                    break activity;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "shared progress timed out"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        assert_eq!(activity.tool, crate::tools::TOOL_GET_APP_STATE);
        assert_eq!(
            activity.message.as_deref(),
            Some("reading the approved window")
        );
        assert_eq!(activity.phase, DshCallPhase::Running);
        let blocked_snapshot = handle.activity_snapshot();
        assert_eq!(blocked_snapshot.state, ControlState::Running);
        assert!(blocked_snapshot
            .control_owner
            .as_ref()
            .is_some_and(|owner| owner.client_id == "client"));
        assert_eq!(
            blocked_snapshot.actionable_identity.as_ref(),
            Some(&identity)
        );

        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        let response = pending.await.unwrap();
        assert!(response.error.is_none());
        let completed = wait_for_activity(&handle, &identity, |activity| {
            activity.phase == DshCallPhase::Completed
        })
        .await;
        assert_eq!(completed.phase, DshCallPhase::Completed);
        runtime.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn active_scoped_takeover_cas_cancels_before_sidecar_release() {
        let release = Arc::new((std::sync::Mutex::new(false), Condvar::new()));
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                GateSidecar {
                    release: release.clone(),
                },
            )
            .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;
        let identity = dsh_identity("dsh-session", 7, "active-takeover");
        let pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(identity.clone(), "nonce-active-takeover", "valid-mac"),
        )
        .await;
        wait_for_active_call(&handle).await;

        let takeover = tokio::spawn({
            let handle = handle.clone();
            let identity = identity.clone();
            async move {
                handle
                    .takeover_for(identity, Some("active takeover".to_string()))
                    .await
            }
        });
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            let snapshot = handle.activity_snapshot();
            if snapshot.activities.iter().any(|activity| {
                activity.identity == identity && activity.phase == DshCallPhase::Takeover
            }) {
                assert!(snapshot.actionable_identity.is_none());
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "takeover CAS did not publish while actor was blocked"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        let response = pending.await.unwrap();
        assert!(response.error.is_some());
        let ack = takeover.await.unwrap().unwrap();
        assert!(ack.accepted);
        assert_eq!(ack.state, ControlState::Takeover);
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn scoped_takeover_closes_the_approval_to_active_race() {
        let injected = Arc::new(AtomicUsize::new(0));
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                AckRaceSidecar {
                    injected: injected.clone(),
                },
            )
            .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let state_identity = dsh_identity("dsh-session", 8, "race-state");
        let state_pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": false
            }),
            dsh_proof(state_identity.clone(), "nonce-race-state", "valid-mac"),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        let state_response = state_pending.await.unwrap();
        let snapshot_id = match state_response.result.expect("state result") {
            BridgeResult::ToolResult { content } => content["structuredContent"]["snapshotId"]
                .as_str()
                .expect("snapshot id")
                .to_string(),
            other => panic!("unexpected state result: {other:?}"),
        };

        let click_identity = DshCallIdentity {
            call_id: "race-click".to_string(),
            ..state_identity
        };
        let snapshot = handle.snapshot().await.unwrap();
        let click_pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": snapshot.state_epoch,
                "snapshotId": snapshot_id,
                "elementIndex": 0
            }),
            dsh_proof(click_identity.clone(), "nonce-race-click", "valid-mac"),
        )
        .await;
        let approval_id = handle.snapshot().await.unwrap().approvals[0]
            .approval_id
            .clone();
        handle.approve(&approval_id).await.unwrap();
        let takeover = tokio::spawn({
            let handle = handle.clone();
            async move {
                handle
                    .takeover_for(click_identity, Some("approval active race".to_string()))
                    .await
            }
        });
        let response = tokio::time::timeout(Duration::from_secs(5), click_pending)
            .await
            .expect("cancelled click response timed out")
            .unwrap();
        assert!(response.error.is_some());
        let ack = takeover.await.unwrap().unwrap();
        assert_eq!(ack.state, ControlState::Takeover);
        assert_eq!(injected.load(Ordering::SeqCst), 0);
        runtime.shutdown().await.unwrap();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stale_event_with_the_same_bridge_request_id_and_tool_cannot_cross_scopes() {
        let release = Arc::new((std::sync::Mutex::new(true), Condvar::new()));
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                GateSidecar {
                    release: release.clone(),
                },
            )
            .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client-a", "session-a").await;
        initialize(&handle, "client-b", "session-b").await;

        let first_identity = dsh_identity("dsh-session", 1, "event-scope-first");
        let first = scoped_call_with_request_id(
            &handle,
            "client-a",
            "session-a",
            "bridge-1",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(
                first_identity.clone(),
                "nonce-event-scope-first",
                "valid-mac",
            ),
        )
        .await;
        assert!(first.await.unwrap().error.is_none());

        *release.0.lock().unwrap() = false;
        let second_identity = dsh_identity("dsh-session", 2, "event-scope-second");
        let second = scoped_call_with_request_id(
            &handle,
            "client-b",
            "session-b",
            "bridge-1",
            crate::tools::TOOL_LIST_APPS,
            json!({}),
            dsh_proof(
                second_identity.clone(),
                "nonce-event-scope-second",
                "valid-mac",
            ),
        )
        .await;
        wait_for_active_call(&handle).await;
        let active_correlation = handle
            .shared()
            .active_event_correlation_for_test()
            .expect("active event correlation");
        assert_ne!(active_correlation, "bridge-1");

        let mailbox = handle.sidecar_event_mailbox();
        mailbox
            .send(SidecarEventMessage {
                request_id: "bridge-1".to_string(),
                event: SidecarEvent::tool_progress(
                    "stale-across-connection",
                    ToolProgressEvent {
                        tool: crate::tools::TOOL_LIST_APPS.to_string(),
                        message: "stale event from the old connection".to_string(),
                        percent: Some(10.0),
                    },
                ),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            handle
                .activity_snapshot()
                .activities
                .iter()
                .find(|activity| activity.identity == second_identity)
                .is_some_and(|activity| activity.percent.is_none()),
            "the raw bridge request ID must not route an event across connection scopes"
        );

        mailbox
            .send(SidecarEventMessage {
                request_id: active_correlation,
                event: SidecarEvent::tool_progress(
                    "active-correlation",
                    ToolProgressEvent {
                        tool: crate::tools::TOOL_LIST_APPS.to_string(),
                        message: "active event".to_string(),
                        percent: Some(55.0),
                    },
                ),
            })
            .await
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
        loop {
            if handle
                .activity_snapshot()
                .activities
                .iter()
                .any(|activity| {
                    activity.identity == second_identity && activity.percent == Some(55.0)
                })
            {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "active event correlation did not update the scoped activity"
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        *release.0.lock().unwrap() = true;
        release.1.notify_all();
        assert!(second.await.unwrap().error.is_none());
        runtime.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn only_verified_scoped_screenshots_carry_the_call_identity() {
        let store = thumbnail_store();
        let runtime = BrokerRuntime::start(
            BrokerActor::new(
                ControlState::Ready,
                PixelSidecar::with_pixels(crate::thumbnails::png_base64(640)),
            )
            .with_thumbnail_store(store.clone())
            .with_dsh_call_verifier(accepting_verifier),
        );
        let handle = runtime.handle();
        initialize(&handle, "client", "session").await;

        let identity = dsh_identity("dsh-session", 9, "thumbnail-call");
        let pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_GET_APP_STATE,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "includeScreenshot": true
            }),
            dsh_proof(identity.clone(), "nonce-thumbnail", "valid-mac"),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(approval) = handle.snapshot().await.unwrap().approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(tokio::time::Instant::now() < deadline, "approval timed out");
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        let response = pending.await.unwrap();
        assert!(response.error.is_none());

        let views = stored_views(&store);
        assert_eq!(views.len(), 1);
        assert_eq!(views[0].identity.as_ref(), Some(&identity));

        let content = match response.result.expect("state result") {
            BridgeResult::ToolResult { content } => content,
            other => panic!("unexpected get_app_state result: {other:?}"),
        };
        let snapshot_id = content["structuredContent"]["snapshotId"]
            .as_str()
            .expect("snapshot id")
            .to_string();
        let broker_snapshot = handle.snapshot().await.unwrap();
        let click_identity = DshCallIdentity {
            call_id: "thumbnail-click".to_string(),
            ..identity.clone()
        };
        let click_pending = scoped_call(
            &handle,
            "client",
            "session",
            crate::tools::TOOL_CLICK,
            json!({
                "appBundleId": "com.example.app",
                "windowId": 1,
                "stateEpoch": broker_snapshot.state_epoch,
                "snapshotId": snapshot_id,
                "elementIndex": 0
            }),
            dsh_proof(click_identity, "nonce-thumbnail-click", "valid-mac"),
        )
        .await;
        let approval_id = {
            let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
            loop {
                if let Some(approval) = handle.snapshot().await.unwrap().approvals.first() {
                    break approval.approval_id.clone();
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "click approval timed out"
                );
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        handle.approve(&approval_id).await.unwrap();
        assert!(click_pending.await.unwrap().error.is_none());
        let views = stored_views(&store);
        assert_eq!(views.len(), 1);
        assert_eq!(
            views[0].identity.as_ref(),
            Some(&identity),
            "click must not replace the verified get_app_state source identity"
        );

        // An unscoped legacy call through the same connection replaces the
        // frame and must clear the DSH binding; turn 9 is no longer current.
        let response = get_app_state_response(&handle, "client", "session", true).await;
        assert!(response.error.is_none());
        let views = stored_views(&store);
        assert_eq!(views.len(), 1);
        assert!(views[0].identity.is_none());
        runtime.shutdown().await.unwrap();
    }
}
