use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use crate::dsh_call::{validate_scoped_proof, ProofReplayCache};
use crate::error::CuaError;
use crate::protocol::{
    DshCallActivity, DshCallActivitySnapshot, DshCallIdentity, DshCallPhase, DshCallPointer,
    DshCallProof, ToolProgressEvent,
};
use crate::state::{ClientSessionKey, ControlState};

const MAX_SCOPED_ACTIVITIES: usize = 64;
#[cfg_attr(not(unix), allow(dead_code))]
const MAX_SEEN_SIDECAR_EVENTS: usize = 256;

/// One-action cancellation token shared with a cancellation-aware sidecar
/// adapter. A default sidecar is not considered safe enough to start a call.
#[derive(Debug, Clone)]
pub struct SidecarCancelToken {
    request_id: Arc<str>,
    event_correlation_id: Arc<str>,
    cancelled: Arc<AtomicBool>,
}

impl SidecarCancelToken {
    fn new(request_id: impl Into<Arc<str>>) -> Self {
        Self {
            request_id: request_id.into(),
            event_correlation_id: format!("event-{}", uuid::Uuid::new_v4().simple()).into(),
            cancelled: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn request_id(&self) -> &str {
        &self.request_id
    }

    pub(crate) fn event_correlation_id(&self) -> &str {
        &self.event_correlation_id
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone)]
pub(crate) struct SidecarCallLease {
    pub(crate) owner: ClientSessionKey,
    pub(crate) request_id: String,
    pub(crate) tool: String,
    pub(crate) cancel: SidecarCancelToken,
    pub(crate) generation: u64,
    pub(crate) dsh_call: Option<DshCallIdentity>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnectionScope {
    identity: DshCallIdentity,
}

#[derive(Debug, Clone)]
struct ActiveInvocation {
    owner: ClientSessionKey,
    request_id: String,
    tool: String,
    cancel: SidecarCancelToken,
    generation: u64,
    dsh_call: Option<DshCallIdentity>,
}

#[derive(Debug, Clone)]
struct ScopedActivity {
    identity: DshCallIdentity,
    owner: ClientSessionKey,
    request_id: String,
    tool: String,
    phase: DshCallPhase,
    message: Option<String>,
    percent: Option<f64>,
    approval_id: Option<String>,
    generation: u64,
    sequence: u64,
    app_bundle_id: Option<String>,
    window_id: Option<String>,
    /// Normalized action point, only while this exact call is running. Every
    /// path that settles or re-runs the call clears it.
    pointer: Option<DshCallPointer>,
}

#[derive(Debug, Clone)]
pub(crate) struct TakeoverReservation {
    pub(crate) identity: DshCallIdentity,
    pub(crate) owner: ClientSessionKey,
    pub(crate) approval_id: Option<String>,
    pub(crate) generation: u64,
    token: u64,
}

#[derive(Debug, Clone)]
struct SharedLifecycle {
    state: ControlState,
    state_epoch: u64,
    control_owner: Option<ClientSessionKey>,
    input_lease: Option<ClientSessionKey>,
}

impl Default for SharedLifecycle {
    fn default() -> Self {
        Self {
            state: ControlState::Unavailable,
            state_epoch: 1,
            control_owner: None,
            input_lease: None,
        }
    }
}

#[derive(Debug)]
struct RegistryState {
    lifecycle: SharedLifecycle,
    active: Option<ActiveInvocation>,
    activities: Vec<ScopedActivity>,
    owner_generations: HashMap<ClientSessionKey, u64>,
    connection_scopes: HashMap<ClientSessionKey, ConnectionScope>,
    proof_replay: ProofReplayCache,
    pending_takeover: Option<TakeoverReservation>,
    #[cfg_attr(not(unix), allow(dead_code))]
    seen_sidecar_events: VecDeque<String>,
    next_sequence: u64,
    next_takeover_token: u64,
}

impl Default for RegistryState {
    fn default() -> Self {
        Self {
            lifecycle: SharedLifecycle::default(),
            active: None,
            activities: Vec::new(),
            owner_generations: HashMap::new(),
            connection_scopes: HashMap::new(),
            proof_replay: ProofReplayCache::default(),
            pending_takeover: None,
            seen_sidecar_events: VecDeque::new(),
            next_sequence: 1,
            next_takeover_token: 1,
        }
    }
}

/// The single lock behind DSH activity projection, active invocation, proof
/// scope, generation, and takeover CAS.
#[derive(Debug)]
pub(crate) struct DshCallActivityRegistry {
    inner: Mutex<RegistryState>,
}

impl Default for DshCallActivityRegistry {
    fn default() -> Self {
        Self {
            inner: Mutex::new(RegistryState::default()),
        }
    }
}

impl DshCallActivityRegistry {
    fn lock(&self) -> MutexGuard<'_, RegistryState> {
        self.inner.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn update_lifecycle(
        &self,
        state: ControlState,
        state_epoch: u64,
        control_owner: Option<ClientSessionKey>,
        input_lease: Option<ClientSessionKey>,
    ) {
        let mut registry = self.lock();
        registry.lifecycle = SharedLifecycle {
            state,
            state_epoch,
            control_owner,
            input_lease,
        };
    }

    pub(crate) fn snapshot(&self) -> DshCallActivitySnapshot {
        let registry = self.lock();
        let mut calls: Vec<&ScopedActivity> = registry.activities.iter().collect();
        calls.sort_by_key(|activity| activity.sequence);
        let activities = calls.into_iter().map(ScopedActivity::public).collect();
        let actionable = registry.actionable();
        DshCallActivitySnapshot {
            state: registry.lifecycle.state,
            state_epoch: registry.lifecycle.state_epoch,
            control_owner: registry.lifecycle.control_owner.clone(),
            input_lease: registry.lifecycle.input_lease.clone(),
            actionable_owner: actionable.as_ref().map(|item| item.0.clone()),
            actionable_identity: actionable.as_ref().map(|item| item.1.clone()),
            actionable_approval_id: actionable.and_then(|item| item.2),
            activities,
        }
    }

    pub(crate) fn admit_scoped_proof(
        &self,
        owner: &ClientSessionKey,
        proof: &DshCallProof,
        now_unix_ms: u64,
    ) -> Result<(), CuaError> {
        validate_scoped_proof(proof, now_unix_ms)?;
        let mut registry = self.lock();
        let next_scope = ConnectionScope {
            identity: proof.identity.clone(),
        };
        if registry.connection_scopes.get(owner).is_some_and(|scope| {
            scope.identity.session_id != next_scope.identity.session_id
                || scope.identity.turn != next_scope.identity.turn
        }) {
            return Err(CuaError::protocol_mismatch(
                "bridge connection is bound to a different DSH session/turn",
            ));
        }
        registry.proof_replay.admit(proof, now_unix_ms)?;
        registry
            .connection_scopes
            .entry(owner.clone())
            .or_insert(next_scope);
        Ok(())
    }

    pub(crate) fn release_connection(&self, owner: &ClientSessionKey) {
        self.lock().connection_scopes.remove(owner);
    }

    /// The DSH identity the outer `js` call bound to this bridge connection.
    ///
    /// Nested `cua.*` calls have no proof of their own; this is what lets the
    /// broker attribute them to the same session/turn for the in-conversation
    /// preview without reusing a single-use MAC.
    pub(crate) fn connection_identity(&self, owner: &ClientSessionKey) -> Option<DshCallIdentity> {
        self.lock()
            .connection_scopes
            .get(owner)
            .map(|scope| scope.identity.clone())
    }

    pub(crate) fn generation_for(&self, owner: &ClientSessionKey) -> u64 {
        *self
            .lock()
            .owner_generations
            .entry(owner.clone())
            .or_insert(1)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn register_pending_approval(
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
        let mut registry = self.lock();
        if registry.pending_takeover.is_some() {
            return Err(CuaError::busy("a scoped takeover is being applied"));
        }
        if let Some(activity) = registry
            .activities
            .iter_mut()
            .find(|activity| activity.identity == identity)
        {
            // One `js` turn makes several nested calls with the same turn
            // identity. Each approval-required call moves that same activity
            // back to AwaitingApproval instead of claiming a second one.
            if activity.owner != owner {
                return Err(CuaError::busy("dsh call belongs to another bridge owner"));
            }
            if activity.phase == DshCallPhase::Takeover {
                return Err(CuaError::busy("dsh call was taken over"));
            }
            activity.request_id = request_id;
            activity.tool = tool;
            activity.phase = DshCallPhase::AwaitingApproval;
            activity.message = None;
            activity.percent = None;
            activity.approval_id = Some(approval_id);
            activity.generation = generation;
            activity.app_bundle_id = app_bundle_id;
            activity.window_id = window_id;
            activity.pointer = None;
            return Ok(());
        }
        let sequence = next_sequence(&mut registry);
        registry.activities.push(ScopedActivity {
            identity,
            owner,
            request_id,
            tool,
            phase: DshCallPhase::AwaitingApproval,
            message: None,
            percent: None,
            approval_id: Some(approval_id),
            generation,
            sequence,
            app_bundle_id,
            window_id,
            pointer: None,
        });
        trim_activities(&mut registry);
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin_active_call(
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
        let mut registry = self.lock();
        if registry.pending_takeover.is_some() {
            return Err(CuaError::busy("a scoped takeover is being applied"));
        }
        if registry.active.is_some() {
            return Err(CuaError::busy("another Computer Use call is active"));
        }
        if let Some(identity) = dsh_call.as_ref() {
            if let Some(activity) = registry
                .activities
                .iter_mut()
                .find(|activity| &activity.identity == identity)
            {
                if activity.owner != *owner {
                    return Err(CuaError::busy("dsh call belongs to another bridge owner"));
                }
                if activity.phase == DshCallPhase::Takeover {
                    return Err(CuaError::busy("dsh call was taken over"));
                }
                if approval_id.is_some() {
                    if activity.phase != DshCallPhase::AwaitingApproval
                        || activity.approval_id.as_deref() != approval_id
                    {
                        return Err(CuaError::busy("approval is no longer actionable"));
                    }
                } else if !matches!(
                    activity.phase,
                    DshCallPhase::Running | DshCallPhase::Completed | DshCallPhase::Failed
                ) {
                    return Err(CuaError::busy("dsh call is not ready to run"));
                }
                activity.phase = DshCallPhase::Running;
                activity.message = None;
                activity.percent = None;
                activity.approval_id = None;
                activity.pointer = None;
                activity.generation = generation;
                activity.request_id = request_id.to_string();
                activity.tool = tool.to_string();
                if app_bundle_id.is_some() {
                    activity.app_bundle_id = app_bundle_id;
                }
                if window_id.is_some() {
                    activity.window_id = window_id;
                }
            } else {
                if approval_id.is_some() {
                    return Err(CuaError::busy("approval activity does not exist"));
                }
                let sequence = next_sequence(&mut registry);
                registry.activities.push(ScopedActivity {
                    identity: identity.clone(),
                    owner: owner.clone(),
                    request_id: request_id.to_string(),
                    tool: tool.to_string(),
                    phase: DshCallPhase::Running,
                    message: None,
                    percent: None,
                    approval_id: None,
                    generation,
                    sequence,
                    app_bundle_id,
                    window_id,
                    pointer: None,
                });
                trim_activities(&mut registry);
            }
        }
        let cancel = SidecarCancelToken::new(request_id);
        registry.active = Some(ActiveInvocation {
            owner: owner.clone(),
            request_id: request_id.to_string(),
            tool: tool.to_string(),
            cancel: cancel.clone(),
            generation,
            dsh_call: dsh_call.clone(),
        });
        Ok(SidecarCallLease {
            owner: owner.clone(),
            request_id: request_id.to_string(),
            tool: tool.to_string(),
            cancel,
            generation,
            dsh_call,
        })
    }

    pub(crate) fn abort_active_start(&self, lease: &SidecarCallLease, restore_approval: bool) {
        let mut registry = self.lock();
        if active_matches(&registry.active, lease) {
            registry.active = None;
        }
        if let Some(identity) = lease.dsh_call.as_ref() {
            if let Some(activity) = registry
                .activities
                .iter_mut()
                .find(|activity| &activity.identity == identity)
            {
                if activity.phase == DshCallPhase::Running {
                    if restore_approval {
                        activity.phase = DshCallPhase::AwaitingApproval;
                    } else {
                        activity.phase = DshCallPhase::Failed;
                        activity.message = Some("computer use call was cancelled".to_string());
                    }
                    activity.percent = None;
                    activity.pointer = None;
                }
            }
        }
    }

    pub(crate) fn finish_active_call(
        &self,
        lease: &SidecarCallLease,
        phase: DshCallPhase,
        message: Option<String>,
    ) -> bool {
        let mut registry = self.lock();
        if !active_matches(&registry.active, lease) {
            return false;
        }
        registry.active = None;
        if let Some(identity) = lease.dsh_call.as_ref() {
            if let Some(activity) = registry
                .activities
                .iter_mut()
                .find(|activity| &activity.identity == identity)
            {
                if activity.phase == DshCallPhase::Running {
                    activity.phase = phase;
                    activity.message = message;
                    activity.percent = None;
                    activity.pointer = None;
                }
            }
        }
        true
    }

    pub(crate) fn complete_active_success(
        &self,
        lease: &SidecarCallLease,
        expected_state_epoch: u64,
    ) -> bool {
        let mut registry = self.lock();
        if registry.lifecycle.state_epoch != expected_state_epoch
            || lease.cancel.is_cancelled()
            || registry
                .owner_generations
                .get(&lease.owner)
                .copied()
                .unwrap_or(1)
                != lease.generation
            || !active_matches(&registry.active, lease)
        {
            return false;
        }
        registry.active = None;
        if let Some(identity) = lease.dsh_call.as_ref() {
            if let Some(activity) = registry
                .activities
                .iter_mut()
                .find(|activity| &activity.identity == identity)
            {
                if activity.phase == DshCallPhase::Running {
                    activity.phase = DshCallPhase::Completed;
                    activity.message = None;
                    activity.percent = None;
                }
            }
        }
        true
    }

    pub(crate) fn settle_activity(
        &self,
        identity: &DshCallIdentity,
        phase: DshCallPhase,
        message: Option<String>,
    ) {
        let mut registry = self.lock();
        if let Some(activity) = registry
            .activities
            .iter_mut()
            .find(|activity| &activity.identity == identity)
        {
            if matches!(
                activity.phase,
                DshCallPhase::AwaitingApproval | DshCallPhase::Running
            ) {
                activity.phase = phase;
                activity.message = message;
                activity.percent = None;
                // The point survives a completed or failed call: the PiP draws
                // the success/failure badge there, and the arrow fades on its
                // own. Every other settle path drops it.
                if !matches!(phase, DshCallPhase::Completed | DshCallPhase::Failed) {
                    activity.pointer = None;
                }
            }
        }
    }

    pub(crate) fn fail_scoped_for_owner(&self, owner: &ClientSessionKey, message: &str) {
        let mut registry = self.lock();
        for activity in &mut registry.activities {
            if &activity.owner == owner
                && matches!(
                    activity.phase,
                    DshCallPhase::AwaitingApproval | DshCallPhase::Running
                )
            {
                activity.phase = DshCallPhase::Failed;
                activity.message = Some(message.to_string());
                activity.percent = None;
                activity.pointer = None;
            }
        }
    }

    pub(crate) fn settle_all(&self, phase: DshCallPhase, message: &str) {
        let mut registry = self.lock();
        for activity in &mut registry.activities {
            if matches!(
                activity.phase,
                DshCallPhase::AwaitingApproval | DshCallPhase::Running
            ) {
                activity.phase = phase;
                activity.message = Some(message.to_string());
                activity.percent = None;
                activity.pointer = None;
            }
        }
    }

    /// Drop every activity pointer. Called wherever the broker loses the right
    /// to show or retarget pixels (pause, takeover, stop, recovery), so an
    /// arrow can never outlive the evidence it was derived from.
    pub(crate) fn clear_pointers(&self) {
        let mut registry = self.lock();
        for activity in &mut registry.activities {
            activity.pointer = None;
        }
    }

    pub(crate) fn cancel_active_for_owner(&self, owner: &ClientSessionKey) {
        let mut registry = self.lock();
        bump_generation_locked(&mut registry, owner);
        if let Some(active) = registry
            .active
            .as_mut()
            .filter(|active| &active.owner == owner)
        {
            active.cancel.cancel();
        }
    }

    pub(crate) fn cancel_active_for_request(&self, owner: &ClientSessionKey, request_id: &str) {
        let mut registry = self.lock();
        let active_matches_request = registry
            .active
            .as_ref()
            .is_some_and(|active| &active.owner == owner && active.request_id == request_id);
        if active_matches_request {
            if let Some(active) = registry.active.as_mut() {
                active.cancel.cancel();
            }
            bump_generation_locked(&mut registry, owner);
            return;
        }
        if registry.activities.iter().any(|activity| {
            &activity.owner == owner
                && activity.request_id == request_id
                && activity.phase == DshCallPhase::AwaitingApproval
        }) {
            bump_generation_locked(&mut registry, owner);
        }
    }

    pub(crate) fn cancel_all_active(&self) {
        let mut registry = self.lock();
        for generation in registry.owner_generations.values_mut() {
            *generation = generation.saturating_add(1);
        }
        if let Some(active) = registry.active.as_ref() {
            active.cancel.cancel();
        }
    }

    pub(crate) fn lease_is_current(&self, lease: &SidecarCallLease) -> bool {
        let registry = self.lock();
        !lease.cancel.is_cancelled()
            && active_matches(&registry.active, lease)
            && registry
                .owner_generations
                .get(&lease.owner)
                .copied()
                .unwrap_or(1)
                == lease.generation
    }

    pub(crate) fn has_active_call(&self) -> bool {
        self.lock().active.is_some()
    }

    /// Publish where the running call acted, for the picture-in-picture.
    ///
    /// A no-op unless this exact lease is still the active invocation: a
    /// cancelled, superseded, or settled call can never leave an arrow behind.
    pub(crate) fn set_active_pointer(&self, lease: &SidecarCallLease, pointer: DshCallPointer) {
        if !pointer.is_normalized() {
            return;
        }
        let mut registry = self.lock();
        if lease.cancel.is_cancelled() || !active_matches(&registry.active, lease) {
            return;
        }
        let Some(identity) = lease.dsh_call.as_ref() else {
            return;
        };
        if let Some(activity) = registry
            .activities
            .iter_mut()
            .find(|activity| &activity.identity == identity)
        {
            if activity.phase == DshCallPhase::Running {
                activity.pointer = Some(pointer);
            }
        }
    }

    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn apply_sidecar_progress(
        &self,
        event_correlation_id: &str,
        event_id: &str,
        progress: ToolProgressEvent,
    ) -> Option<ToolProgressEvent> {
        if event_id.trim().is_empty() {
            return None;
        }
        let mut registry = self.lock();
        let (active_tool, active_identity) = {
            let active = registry.active.as_ref()?;
            if active.cancel.is_cancelled()
                || active.cancel.event_correlation_id() != event_correlation_id
                || progress.tool != active.tool
            {
                return None;
            }
            (active.tool.clone(), active.dsh_call.clone())
        };
        let event_key = format!("{event_correlation_id}\u{0}{event_id}");
        if registry
            .seen_sidecar_events
            .iter()
            .any(|seen| seen == &event_key)
        {
            return None;
        }
        registry.seen_sidecar_events.push_back(event_key);
        while registry.seen_sidecar_events.len() > MAX_SEEN_SIDECAR_EVENTS {
            registry.seen_sidecar_events.pop_front();
        }

        let percent = progress
            .percent
            .filter(|percent| percent.is_finite())
            .map(|percent| percent.clamp(0.0, 100.0));
        if let Some(identity) = active_identity.as_ref() {
            if let Some(activity) = registry
                .activities
                .iter_mut()
                .find(|activity| &activity.identity == identity)
            {
                if activity.phase == DshCallPhase::Running {
                    activity.message = Some(progress.message.clone());
                    activity.percent = percent;
                }
            }
        }
        Some(ToolProgressEvent {
            tool: active_tool,
            message: "sidecar progress".to_string(),
            percent,
        })
    }

    pub(crate) fn takeover_scoped(
        &self,
        identity: &DshCallIdentity,
    ) -> Result<TakeoverReservation, CuaError> {
        let mut registry = self.lock();
        if registry.pending_takeover.is_some() {
            return Err(CuaError::busy("another scoped takeover is pending"));
        }
        let active_matches_identity = registry.active.as_ref().is_some_and(|active| {
            active.dsh_call.as_ref() == Some(identity)
                && !active.cancel.is_cancelled()
                && registry
                    .owner_generations
                    .get(&active.owner)
                    .copied()
                    .unwrap_or(1)
                    == active.generation
        });
        let activity_index = registry
            .activities
            .iter()
            .position(|activity| &activity.identity == identity)
            .ok_or_else(|| CuaError::busy("dsh call identity is stale or already finished"))?;
        let (approval_id, owner, identity) = {
            let activity = &mut registry.activities[activity_index];
            if !matches!(
                activity.phase,
                DshCallPhase::AwaitingApproval | DshCallPhase::Running
            ) {
                return Err(CuaError::busy(
                    "dsh call identity is stale or already finished",
                ));
            }
            if activity.phase == DshCallPhase::Running && !active_matches_identity {
                return Err(CuaError::busy(
                    "dsh call is no longer the active invocation",
                ));
            }

            let approval_id = activity.approval_id.take();
            activity.phase = DshCallPhase::Takeover;
            activity.message = Some("user has takeover".to_string());
            activity.percent = None;
            activity.pointer = None;
            (
                approval_id,
                activity.owner.clone(),
                activity.identity.clone(),
            )
        };
        let generation = bump_generation_locked(&mut registry, &owner);
        registry.activities[activity_index].generation = generation;
        if let Some(active) = registry
            .active
            .as_mut()
            .filter(|active| active.dsh_call.as_ref() == Some(&identity))
        {
            active.cancel.cancel();
        }
        let token = registry.next_takeover_token;
        registry.next_takeover_token = registry.next_takeover_token.saturating_add(1);
        let reservation = TakeoverReservation {
            identity,
            owner,
            approval_id,
            generation,
            token,
        };
        registry.pending_takeover = Some(reservation.clone());
        Ok(reservation)
    }

    pub(crate) fn finish_takeover(&self, reservation: &TakeoverReservation) -> bool {
        let mut registry = self.lock();
        if registry
            .pending_takeover
            .as_ref()
            .is_none_or(|pending| pending.token != reservation.token)
        {
            return false;
        }
        registry.pending_takeover = None;
        registry.activities.iter().any(|activity| {
            activity.identity == reservation.identity
                && activity.owner == reservation.owner
                && activity.generation == reservation.generation
                && activity.phase == DshCallPhase::Takeover
        })
    }

    #[cfg(test)]
    #[cfg_attr(not(unix), allow(dead_code))]
    pub(crate) fn active_event_correlation_for_test(&self) -> Option<String> {
        self.lock()
            .active
            .as_ref()
            .map(|active| active.cancel.event_correlation_id().to_string())
    }
}

impl RegistryState {
    fn actionable(&self) -> Option<(ClientSessionKey, DshCallIdentity, Option<String>)> {
        if let Some(active) = self.active.as_ref() {
            if let Some(identity) = active.dsh_call.as_ref() {
                if !active.cancel.is_cancelled()
                    && self.activities.iter().any(|activity| {
                        &activity.identity == identity && activity.phase == DshCallPhase::Running
                    })
                {
                    return Some((active.owner.clone(), identity.clone(), None));
                }
            }
        }
        let mut pending = self.activities.iter().filter(|activity| {
            activity.phase == DshCallPhase::AwaitingApproval && activity.approval_id.is_some()
        });
        let first = pending.next()?;
        if pending.next().is_some() {
            return None;
        }
        Some((
            first.owner.clone(),
            first.identity.clone(),
            first.approval_id.clone(),
        ))
    }
}

impl ScopedActivity {
    fn public(&self) -> DshCallActivity {
        DshCallActivity {
            identity: self.identity.clone(),
            bridge_owner: self.owner.clone(),
            tool: self.tool.clone(),
            phase: self.phase,
            message: self.message.clone(),
            percent: self.percent,
            app_bundle_id: self.app_bundle_id.clone(),
            window_id: self.window_id.clone(),
            pointer: self.pointer,
        }
    }
}

fn active_matches(active: &Option<ActiveInvocation>, lease: &SidecarCallLease) -> bool {
    active.as_ref().is_some_and(|active| {
        active.owner == lease.owner
            && active.request_id == lease.request_id
            && active.tool == lease.tool
            && active.generation == lease.generation
            && active.dsh_call == lease.dsh_call
    })
}

fn bump_generation_locked(registry: &mut RegistryState, owner: &ClientSessionKey) -> u64 {
    let generation = registry.owner_generations.entry(owner.clone()).or_insert(1);
    *generation = generation.saturating_add(1);
    *generation
}

fn next_sequence(registry: &mut RegistryState) -> u64 {
    let sequence = registry.next_sequence;
    registry.next_sequence = registry.next_sequence.saturating_add(1);
    sequence
}

fn trim_activities(registry: &mut RegistryState) {
    while registry.activities.len() > MAX_SCOPED_ACTIVITIES {
        let Some((index, _)) = registry
            .activities
            .iter()
            .enumerate()
            .min_by_key(|(_, activity)| activity.sequence)
        else {
            break;
        };
        registry.activities.remove(index);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::DshCallProof;

    fn owner() -> ClientSessionKey {
        ClientSessionKey::new("client", "session")
    }

    fn identity(call_id: &str) -> DshCallIdentity {
        DshCallIdentity {
            session_id: "dsh-session".to_string(),
            turn: 1,
            call_id: call_id.to_string(),
            root_call_id: "root".to_string(),
        }
    }

    #[test]
    fn cancellation_preempts_pending_approval_without_cancelling_a_newer_request() {
        let registry = DshCallActivityRegistry::default();
        let owner = owner();
        let generation = registry.generation_for(&owner);
        let pending_identity = identity("pending");
        registry
            .register_pending_approval(
                pending_identity.clone(),
                owner.clone(),
                "bridge-1".to_string(),
                "click".to_string(),
                "approval-1".to_string(),
                generation,
                None,
                None,
            )
            .unwrap();

        registry.cancel_active_for_request(&owner, "bridge-1");
        let stale_lease = registry
            .begin_active_call(
                &owner,
                "bridge-1",
                "click",
                generation,
                Some(pending_identity),
                Some("approval-1"),
                None,
                None,
            )
            .unwrap();
        assert!(
            !registry.lease_is_current(&stale_lease),
            "the pending approval's original generation must stay preempted"
        );
        assert!(!registry.complete_active_success(&stale_lease, 1));
        assert!(registry.finish_active_call(
            &stale_lease,
            DshCallPhase::Failed,
            Some("cancelled".to_string()),
        ));

        let current_generation = registry.generation_for(&owner);
        let newer_lease = registry
            .begin_active_call(
                &owner,
                "bridge-2",
                crate::tools::TOOL_LIST_APPS,
                current_generation,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        registry.cancel_active_for_request(&owner, "bridge-1");
        assert!(
            registry.lease_is_current(&newer_lease),
            "a stale cancellation must not invalidate a newer invocation"
        );
        assert!(registry.complete_active_success(&newer_lease, 1));
    }

    #[test]
    fn success_completion_is_one_fail_closed_cas() {
        let registry = DshCallActivityRegistry::default();
        let owner = owner();
        let generation = registry.generation_for(&owner);
        let lease = registry
            .begin_active_call(
                &owner,
                "bridge-1",
                crate::tools::TOOL_LIST_APPS,
                generation,
                None,
                None,
                None,
                None,
            )
            .unwrap();

        registry.cancel_active_for_request(&owner, "bridge-1");
        assert!(!registry.complete_active_success(&lease, 1));
        assert!(!registry.lease_is_current(&lease));
        assert!(registry.finish_active_call(
            &lease,
            DshCallPhase::Failed,
            Some("cancelled".to_string()),
        ));
        assert!(!registry.has_active_call());
    }

    fn activity_pointer(
        snapshot: &DshCallActivitySnapshot,
        identity: &DshCallIdentity,
    ) -> Option<DshCallPointer> {
        snapshot
            .activities
            .iter()
            .find(|activity| &activity.identity == identity)
            .and_then(|activity| activity.pointer)
    }

    #[test]
    fn pointer_survives_completion_until_it_is_cleared() {
        let registry = DshCallActivityRegistry::default();
        let owner = owner();
        let generation = registry.generation_for(&owner);
        let identity = identity("click");
        registry
            .register_pending_approval(
                identity.clone(),
                owner.clone(),
                "bridge-1".to_string(),
                "click".to_string(),
                "approval-1".to_string(),
                generation,
                None,
                None,
            )
            .unwrap();
        let lease = registry
            .begin_active_call(
                &owner,
                "bridge-1",
                "click",
                generation,
                Some(identity.clone()),
                Some("approval-1"),
                None,
                None,
            )
            .unwrap();

        let pointer = DshCallPointer::normalized(0.25, 0.5).unwrap();
        registry.set_active_pointer(&lease, pointer);
        let running = registry.snapshot();
        assert_eq!(activity_pointer(&running, &identity), Some(pointer));

        assert!(registry.complete_active_success(&lease, 1));
        let completed = registry.snapshot();
        let activity = completed
            .activities
            .iter()
            .find(|activity| activity.identity == identity)
            .expect("completed activity");
        assert_eq!(activity.phase, DshCallPhase::Completed);
        assert_eq!(
            activity.pointer,
            Some(pointer),
            "the completed card keeps the point so the badge can sit there"
        );
        registry.clear_pointers();
        assert_eq!(activity_pointer(&registry.snapshot(), &identity), None);
    }

    #[test]
    fn losing_control_or_cancelling_drops_the_pointer() {
        let registry = DshCallActivityRegistry::default();
        let owner = owner();
        let generation = registry.generation_for(&owner);
        let identity = identity("drag");
        let lease = registry
            .begin_active_call(
                &owner,
                "bridge-1",
                "drag",
                generation,
                Some(identity.clone()),
                None,
                None,
                None,
            )
            .unwrap();
        registry.set_active_pointer(&lease, DshCallPointer::normalized(0.5, 0.5).unwrap());
        assert!(activity_pointer(&registry.snapshot(), &identity).is_some());

        registry.settle_all(DshCallPhase::Paused, "Computer Use is paused");
        assert_eq!(activity_pointer(&registry.snapshot(), &identity), None);
    }

    #[test]
    fn a_global_clear_drops_a_pointer_even_while_the_call_is_running() {
        let registry = DshCallActivityRegistry::default();
        let owner = owner();
        let generation = registry.generation_for(&owner);
        let identity = identity("click");
        let lease = registry
            .begin_active_call(
                &owner,
                "bridge-1",
                "click",
                generation,
                Some(identity.clone()),
                None,
                None,
                None,
            )
            .unwrap();
        registry.set_active_pointer(&lease, DshCallPointer::normalized(0.5, 0.5).unwrap());
        assert!(activity_pointer(&registry.snapshot(), &identity).is_some());

        registry.clear_pointers();
        assert_eq!(activity_pointer(&registry.snapshot(), &identity), None);
    }

    #[test]
    fn cancelled_lease_cannot_attach_a_pointer() {
        let registry = DshCallActivityRegistry::default();
        let owner = owner();
        let generation = registry.generation_for(&owner);
        let identity = identity("click");
        let lease = registry
            .begin_active_call(
                &owner,
                "bridge-1",
                "click",
                generation,
                Some(identity.clone()),
                None,
                None,
                None,
            )
            .unwrap();
        registry.cancel_active_for_owner(&owner);
        registry.set_active_pointer(&lease, DshCallPointer::normalized(0.5, 0.5).unwrap());
        assert_eq!(activity_pointer(&registry.snapshot(), &identity), None);
    }
    #[test]
    fn the_outer_turn_identity_is_reused_and_can_reopen_between_nested_calls() {
        let registry = DshCallActivityRegistry::default();
        let owner = owner();
        let identity = identity("js");
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let proof = DshCallProof {
            identity: identity.clone(),
            issued_at_unix_ms: now as i64,
            nonce: "nonce-1".to_string(),
            mac: "mac-1".to_string(),
        };
        registry
            .admit_scoped_proof(&owner, &proof, now)
            .expect("scope admits");
        assert_eq!(registry.connection_identity(&owner), Some(identity.clone()));

        let generation = registry.generation_for(&owner);
        let first = registry
            .begin_active_call(
                &owner,
                "req-1",
                "get_app_state",
                generation,
                Some(identity.clone()),
                None,
                Some("com.apple.calculator".to_string()),
                Some("42".to_string()),
            )
            .expect("first nested call");
        registry.finish_active_call(&first, DshCallPhase::Completed, None);
        assert_eq!(
            registry
                .snapshot()
                .activities
                .iter()
                .find(|activity| activity.identity == identity)
                .map(|activity| activity.phase),
            Some(DshCallPhase::Completed)
        );

        let second = registry
            .begin_active_call(
                &owner,
                "req-2",
                "click",
                generation,
                Some(identity.clone()),
                None,
                Some("com.apple.calculator".to_string()),
                Some("42".to_string()),
            )
            .expect("a later nested call reopens the same turn activity");
        registry.finish_active_call(&second, DshCallPhase::Completed, None);
    }
}
