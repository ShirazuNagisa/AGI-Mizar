//! Computer Use broker control plane.
//!
//! This crate deliberately keeps the first slice small: wire framing, stable
//! request/event types, the control state machine, the fixed Agent tool list,
//! and a single-owner broker actor. The Swift sidecar and UI are adapters; they
//! do not write broker state.

pub mod audit;
pub mod broker;
pub mod contract;
mod dsh_activity;
mod dsh_call;
pub mod error;
pub mod frame;
pub mod preview_frames;
pub mod protocol;
pub mod sidecar;
#[cfg(unix)]
pub mod sidecar_events;
pub mod state;
pub mod thumbnails;
pub mod tools;
#[cfg(unix)]
pub mod unix_broker;

pub use audit::{
    AuditClearAck, AuditError, AuditKind, AuditRecord, AuditResult, AuditSink, AuditSnapshot,
    AuditTail, AuditToolMetadata, FileAuditSink, NoopAuditSink, AUDIT_RETENTION_DAYS,
    DEFAULT_AUDIT_MAX_BYTES,
};
pub use broker::{
    ActionTarget, BrokerActor, BrokerHandle, BrokerRuntime, BrokerSubscription,
    DshCallProofVerifier, FakeSidecarClient, HostAck, SidecarCancelToken, SidecarClient,
};
#[cfg(unix)]
pub use broker::{SidecarEventMailbox, SidecarEventMessage};
pub use error::{CuaError, CuaErrorCode, FrameError};
pub use preview_frames::{
    frame_is_admissible, live_preview_store, PreviewFrameStore, PreviewFrameView,
    MAX_FRAME_BYTES, MAX_FRAME_EDGE,
};
pub use protocol::{
    DshCallActivity, DshCallActivitySnapshot, DshCallIdentity, DshCallPhase, DshCallProof,
};
pub use state::{
    ApprovalRecord, ApprovalView, BrokerSnapshot, BrokerState, CleanupPlan, ClientSession,
    ClientSessionKey, ControlState, StateTransitionError, TransitionOutcome,
};
pub use thumbnails::{
    clear_live_thumbnails, live_thumbnail_store, live_thumbnails, ThumbnailCapture, ThumbnailStore,
    ThumbnailView, MAX_THUMBNAILS, MAX_THUMBNAIL_BASE64_BYTES, MAX_THUMBNAIL_PNG_BYTES,
};
pub use tools::{agent_tools, is_agent_tool, ToolDefinition, AGENT_TOOL_NAMES};
#[cfg(unix)]
pub use unix_broker::{
    default_broker_socket_path, AuthorizedBridge, BridgePeer, BridgePeerVerifier,
    FailClosedPeerVerifier, UnixBrokerConfig, UnixBrokerRuntime,
};
