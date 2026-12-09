//! Lifecycle owner for the desktop-only Computer Use broker.
//!
//! This module intentionally stays below the HTTP and phone command surfaces.
//! A trusted desktop adapter starts the host, then uses the local handle for
//! snapshots and host controls. Every path is fail-closed: without the explicit
//! feature gate, signed app bundle resources, and peer allowlist, no UDS is
//! bound and no sidecar is started.

use std::collections::HashSet;
use std::fmt;
use std::os::fd::BorrowedFd;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use agi_computer_use::sidecar::StdioSidecar;
use agi_computer_use::sidecar_events::{default_sidecar_event_run_dir, sidecar_event_socket_path};
use agi_computer_use::{
    AuditClearAck, AuditTail, AuthorizedBridge, BridgePeer, BridgePeerVerifier, BrokerActor,
    BrokerHandle, BrokerSnapshot, BrokerSubscription, ControlState, CuaError,
    DshCallActivitySnapshot, DshCallIdentity, DshCallProof, FileAuditSink, HostAck,
    UnixBrokerConfig, UnixBrokerRuntime,
};
use hmac::{Hmac, Mac};
use sha2::Sha256;
use tokio::sync::Mutex as AsyncMutex;

use crate::computer_use_events::ComputerUseEventHost;
use crate::computer_use_peer::{ComputerUsePeerVerifier, VerifiedBridgePeer};
use crate::tools;

/// Options supplied by the trusted desktop adapter.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
    socket_path: Option<PathBuf>,
    enrollment_ids: Vec<String>,
}

impl StartOptions {
    /// Use an explicit broker UDS instead of the product default.
    pub fn with_socket_path(mut self, socket_path: impl Into<PathBuf>) -> Self {
        self.socket_path = Some(socket_path.into());
        self
    }

    /// Explicit client enrollment IDs accepted by the bridge verifier.
    pub fn with_enrollment_ids(mut self, enrollment_ids: Vec<String>) -> Self {
        self.enrollment_ids = enrollment_ids;
        self
    }

    pub fn socket_path(&self) -> Option<&Path> {
        self.socket_path.as_deref()
    }

    pub fn enrollment_ids(&self) -> &[String] {
        &self.enrollment_ids
    }
}

/// Read-only facts about a running broker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeInfo {
    pub socket_path: PathBuf,
    pub bridge_executable: PathBuf,
    pub dsh_adapter_module: PathBuf,
    pub audit_path: PathBuf,
    pub event_socket_path: PathBuf,
    pub event_instance_id: String,
}

/// Execution availability for the Core-owned host.
///
/// `execution_available` mirrors the host's own lifecycle fact — whether this
/// Core still owns a running broker — and `unavailable_reason` is the sentence
/// the surfaces show when it does not. These two fields are **reporting only**:
/// no execution path is gated by them. Every request still goes through broker
/// peer verification, per-request confirmation, and sidecar capability
/// negotiation, so a true value here never widens what a client may do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComputerUseHostStatus {
    pub listener_running: bool,
    pub execution_available: bool,
    pub unavailable_reason: Option<&'static str>,
    pub runtime: Option<RuntimeInfo>,
}

/// The sentence surfaces show while this Core owns no running broker.
pub const BROKER_NOT_RUNNING: &str = "the broker is not running";

/// Startup failures are typed so the adapter can report a closed state without
/// inferring from logs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComputerUseStartError {
    AlreadyRunning,
    ToolDisabled,
    ProofVerifierUnavailable,
    FeatureDisabled,
    PlatformUnavailable,
    NotPackaged(String),
    ResourceUnavailable {
        resource: &'static str,
        reason: &'static str,
    },
    SecurityUnavailable(String),
    AuditUnavailable(String),
    EventUnavailable(String),
    InvalidEnrollmentId,
    RuntimeUnavailable(String),
}

impl fmt::Display for ComputerUseStartError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AlreadyRunning => formatter.write_str("computer use host is already running"),
            Self::ToolDisabled => {
                formatter.write_str("computer use toolbox preference is disabled")
            }
            Self::ProofVerifierUnavailable => formatter
                .write_str("computer use host requires a configured ToolExecution proof verifier"),
            Self::FeatureDisabled => formatter.write_str(
                "computer use was forced off by AGI_MIZAR_COMPUTER_USE_PARITY_DISABLED=1",
            ),
            Self::PlatformUnavailable => {
                formatter.write_str("computer use requires macOS 14 or newer")
            }
            Self::NotPackaged(detail) => {
                write!(
                    formatter,
                    "current executable is not a packaged app: {detail}"
                )
            }
            Self::ResourceUnavailable { resource, reason } => {
                write!(formatter, "packaged {resource} is unavailable: {reason}")
            }
            Self::SecurityUnavailable(detail) => {
                write!(
                    formatter,
                    "computer use peer security is unavailable: {detail}"
                )
            }
            Self::AuditUnavailable(detail) => {
                write!(formatter, "computer use audit is unavailable: {detail}")
            }
            Self::EventUnavailable(detail) => {
                write!(
                    formatter,
                    "computer use event socket is unavailable: {detail}"
                )
            }
            Self::InvalidEnrollmentId => {
                formatter.write_str("computer use enrollment allowlist contains a blank ID")
            }
            Self::RuntimeUnavailable(detail) => {
                write!(formatter, "computer use broker did not start: {detail}")
            }
        }
    }
}

impl std::error::Error for ComputerUseStartError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResourceReadiness {
    ExecutableRegularFile,
    RegularFile,
    Missing,
    NotRegularFile,
    NotExecutable,
    Symlink,
    Uninspectable,
}

impl ResourceReadiness {
    fn reason(self) -> &'static str {
        match self {
            Self::ExecutableRegularFile => "ready",
            Self::RegularFile => "ready",
            Self::Missing => "file is missing",
            Self::NotRegularFile => "path is not a regular file",
            Self::NotExecutable => "file is not executable",
            Self::Symlink => "path is a symbolic link",
            Self::Uninspectable => "path cannot be inspected",
        }
    }
}

/// Pure startup decision. The caller resolves environment, package layout, and
/// filesystem facts first; this helper makes the fail-closed combinations
/// testable without changing process-wide state.
fn startup_gate(
    rollback_value: Option<&str>,
    tools_available: bool,
    executable_in_app_bundle: bool,
    cua_mcp: ResourceReadiness,
    bridge: ResourceReadiness,
    dsh_adapter: ResourceReadiness,
) -> Result<(), ComputerUseStartError> {
    if tools::computer_use_rollback_disabled(rollback_value) {
        return Err(ComputerUseStartError::FeatureDisabled);
    }
    if !tools_available {
        return Err(ComputerUseStartError::PlatformUnavailable);
    }
    if !executable_in_app_bundle {
        return Err(ComputerUseStartError::NotPackaged(
            "not in a strict .app/Contents/MacOS layout".to_string(),
        ));
    }
    if cua_mcp != ResourceReadiness::ExecutableRegularFile {
        return Err(ComputerUseStartError::ResourceUnavailable {
            resource: tools::CUA_MCP_RESOURCE,
            reason: cua_mcp.reason(),
        });
    }
    if bridge != ResourceReadiness::ExecutableRegularFile {
        return Err(ComputerUseStartError::ResourceUnavailable {
            resource: tools::CUA_BRIDGE_RESOURCE,
            reason: bridge.reason(),
        });
    }
    if dsh_adapter != ResourceReadiness::RegularFile {
        return Err(ComputerUseStartError::ResourceUnavailable {
            resource: tools::DSH_COMPUTER_USE_ADAPTER_RESOURCE,
            reason: dsh_adapter.reason(),
        });
    }
    Ok(())
}

fn inspect_executable_regular_file(path: &Path) -> ResourceReadiness {
    match inspect_regular_file(path) {
        ResourceReadiness::RegularFile => {
            let permitted = std::fs::symlink_metadata(path)
                .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
                .unwrap_or(false);
            if permitted {
                ResourceReadiness::ExecutableRegularFile
            } else {
                ResourceReadiness::NotExecutable
            }
        }
        readiness => readiness,
    }
}

fn inspect_regular_file(path: &Path) -> ResourceReadiness {
    let metadata = match std::fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return ResourceReadiness::Missing;
        }
        Err(_) => return ResourceReadiness::Uninspectable,
    };
    let file_type = metadata.file_type();
    if file_type.is_symlink() {
        return ResourceReadiness::Symlink;
    }
    if !file_type.is_file() {
        return ResourceReadiness::NotRegularFile;
    }
    ResourceReadiness::RegularFile
}

fn audit_path_for_home(home: &Path) -> PathBuf {
    home.join("Library")
        .join("Application Support")
        .join("AGI Mizar")
        .join("computer-use")
        .join("audit.jsonl")
}

fn native_audit_path() -> Result<PathBuf, ComputerUseStartError> {
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| {
            ComputerUseStartError::AuditUnavailable(
                "HOME is unavailable, so the audit path cannot be resolved".to_string(),
            )
        })?;
    Ok(audit_path_for_home(&home))
}

fn prepare_private_audit_directory(audit_path: &Path) -> Result<(), ComputerUseStartError> {
    let Some(directory) = audit_path.parent() else {
        return Err(ComputerUseStartError::AuditUnavailable(
            "audit path has no parent directory".to_string(),
        ));
    };
    std::fs::create_dir_all(directory).map_err(|error| {
        ComputerUseStartError::AuditUnavailable(format!(
            "cannot create audit directory {}: {error}",
            directory.display()
        ))
    })?;
    std::fs::set_permissions(directory, std::fs::Permissions::from_mode(0o700)).map_err(
        |error| {
            ComputerUseStartError::AuditUnavailable(format!(
                "cannot secure audit directory {}: {error}",
                directory.display()
            ))
        },
    )?;
    Ok(())
}

/// The protocol fingerprint required by the broker's Unix socket contract.
pub fn required_protocol_fingerprint() -> Option<String> {
    Some(agi_computer_use::contract::PROTOCOL_FINGERPRINT.to_string())
}

type DshCallMac = Hmac<Sha256>;

fn verify_dsh_call_mac(keyed_mac: &DshCallMac, proof: &DshCallProof, raw_tool: &str) -> bool {
    let (hex_pairs, remainder) = proof.mac.as_bytes().as_chunks::<2>();
    let mut supplied = [0; 32];
    if hex_pairs.len() != supplied.len() || !remainder.is_empty() {
        return false;
    }
    for (&[high, low], byte) in hex_pairs.iter().zip(&mut supplied) {
        let (Some(high), Some(low)) = (lowercase_hex_nibble(high), lowercase_hex_nibble(low))
        else {
            return false;
        };
        *byte = (high << 4) | low;
    }

    let identity = &proof.identity;
    let Ok(payload) = serde_json::to_vec(&(
        1,
        &identity.session_id,
        identity.turn,
        &identity.call_id,
        &identity.root_call_id,
        raw_tool,
        proof.issued_at_unix_ms,
        &proof.nonce,
    )) else {
        return false;
    };
    let mut mac = keyed_mac.clone();
    mac.update(b"agi-mizar/dsh-computer-use\0");
    mac.update(&payload);
    mac.verify_slice(&supplied).is_ok()
}

fn lowercase_hex_nibble(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

/// Signature verification boundary. Production wraps
/// [`ComputerUsePeerVerifier`]; tests provide a synthetic verifier so they can
/// exercise enrollment and runtime lifecycle without weakening production.
trait SignedPeerVerifier: Send + Sync + 'static {
    fn verify_signed_peer(
        &self,
        accepted_socket: BorrowedFd<'_>,
    ) -> Result<VerifiedBridgePeer, CuaError>;
}

impl SignedPeerVerifier for ComputerUsePeerVerifier {
    fn verify_signed_peer(
        &self,
        accepted_socket: BorrowedFd<'_>,
    ) -> Result<VerifiedBridgePeer, CuaError> {
        self.verify_peer(accepted_socket)
            .map_err(|error| CuaError::protocol_mismatch(format!("{:?}: {error}", error.kind())))
    }
}

struct AllowlistedPeerVerifier<V> {
    signed: Arc<V>,
    enrollment_ids: Arc<HashSet<String>>,
}

impl<V> AllowlistedPeerVerifier<V> {
    fn new(signed: V, enrollment_ids: HashSet<String>) -> Self {
        Self {
            signed: Arc::new(signed),
            enrollment_ids: Arc::new(enrollment_ids),
        }
    }
}

impl<V> BridgePeerVerifier for AllowlistedPeerVerifier<V>
where
    V: SignedPeerVerifier,
{
    fn verify(
        &self,
        peer: &BridgePeer,
        accepted_socket: BorrowedFd<'_>,
    ) -> Result<AuthorizedBridge, CuaError> {
        // The accepted socket's live code signature is checked before any
        // claimed identity is considered.
        let verified = self.signed.verify_signed_peer(accepted_socket)?;

        if peer.claimed_client_id.trim().is_empty() {
            return Err(CuaError::protocol_mismatch(
                "initializeClient clientId is empty",
            ));
        }
        if peer.claimed_session_id.trim().is_empty() {
            return Err(CuaError::protocol_mismatch(
                "initializeClient sessionId is empty",
            ));
        }
        if !self.enrollment_ids.contains(&peer.claimed_client_id) {
            return Err(CuaError::protocol_mismatch(
                "initializeClient clientId is not enrolled",
            ));
        }

        Ok(AuthorizedBridge {
            client_id: peer.claimed_client_id.clone(),
            session_id: peer.claimed_session_id.clone(),
            executable: verified.executable,
        })
    }
}

fn enrollment_allowlist(ids: &[String]) -> Result<HashSet<String>, ComputerUseStartError> {
    if ids.iter().any(|id| id.trim().is_empty()) {
        return Err(ComputerUseStartError::InvalidEnrollmentId);
    }
    // Exact match, no trimming or normalization.
    Ok(ids.iter().cloned().collect())
}

struct RunningHost {
    runtime: UnixBrokerRuntime,
    handle: BrokerHandle,
    info: RuntimeInfo,
}

impl RunningHost {
    fn new(
        runtime: UnixBrokerRuntime,
        bridge_executable: PathBuf,
        dsh_adapter_module: PathBuf,
        audit_path: PathBuf,
        event_socket_path: PathBuf,
        event_instance_id: String,
    ) -> Self {
        let handle = runtime.handle();
        let info = RuntimeInfo {
            socket_path: runtime.socket_path().to_path_buf(),
            bridge_executable,
            dsh_adapter_module,
            audit_path,
            event_socket_path,
            event_instance_id,
        };
        Self {
            runtime,
            handle,
            info,
        }
    }
}

/// The Core-owned Computer Use host.
///
/// The host starts fully closed. It has no listener, runtime handle, or sidecar
/// until the trusted desktop adapter calls [`ComputerUseHost::start`].
pub struct ComputerUseHost {
    lifecycle: AsyncMutex<()>,
    state: Mutex<Option<RunningHost>>,
    proof_verifier: Mutex<Option<DshCallMac>>,
}

impl Default for ComputerUseHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ComputerUseHost {
    pub(crate) const fn new() -> Self {
        Self {
            lifecycle: AsyncMutex::const_new(()),
            state: Mutex::new(None),
            proof_verifier: Mutex::new(None),
        }
    }

    /// Store or replace the ToolExecution proof verifier from the boot token.
    ///
    /// There is deliberately no generated fallback token. An empty token is
    /// rejected, and the previous verifier remains in place on rejection.
    pub fn configure_dsh_tool_execution_proof_verifier(
        &self,
        plugin_token: &str,
    ) -> Result<(), &'static str> {
        if plugin_token.is_empty() {
            return Err("computer use proof verifier requires a nonempty key");
        }
        let verifier = DshCallMac::new_from_slice(plugin_token.as_bytes())
            .map_err(|_| "computer use proof verifier could not initialize")?;
        *self
            .proof_verifier
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(verifier);
        Ok(())
    }

    /// Start the broker after all fail-closed preconditions pass.
    pub async fn start(&self, options: StartOptions) -> Result<RuntimeInfo, ComputerUseStartError> {
        self.start_if(options, || true).await
    }

    pub(crate) async fn start_if<F>(
        &self,
        options: StartOptions,
        allowed: F,
    ) -> Result<RuntimeInfo, ComputerUseStartError>
    where
        F: FnOnce() -> bool,
    {
        let _lifecycle = self.lifecycle.lock().await;
        if !allowed() {
            return Err(ComputerUseStartError::ToolDisabled);
        }
        self.start_locked(options).await
    }

    async fn start_locked(
        &self,
        options: StartOptions,
    ) -> Result<RuntimeInfo, ComputerUseStartError> {
        if self.is_running() {
            return Err(ComputerUseStartError::AlreadyRunning);
        }
        let dsh_call_verifier = self
            .proof_verifier
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
            .ok_or(ComputerUseStartError::ProofVerifierUnavailable)?;

        let rollback_value = std::env::var_os(tools::COMPUTER_USE_ROLLBACK_ENV);
        let rollback_value = rollback_value.as_deref().and_then(std::ffi::OsStr::to_str);
        let tools_available = tools::computer_use_available();
        let current_exe = std::env::current_exe().map_err(|error| {
            ComputerUseStartError::NotPackaged(format!("cannot locate current executable: {error}"))
        })?;
        let resources = tools::packaged_computer_use_resources(&current_exe);
        let executable_in_app_bundle = resources.is_ok();
        let (cua_mcp_path, bridge_path, dsh_adapter_module, cua_mcp, bridge, dsh_adapter) =
            match resources {
                Ok(resources) => (
                    Some(resources.cua_mcp.clone()),
                    Some(resources.bridge.clone()),
                    Some(resources.dsh_adapter_module.clone()),
                    inspect_executable_regular_file(&resources.cua_mcp),
                    inspect_executable_regular_file(&resources.bridge),
                    inspect_regular_file(&resources.dsh_adapter_module),
                ),
                Err(_) => (
                    None,
                    None,
                    None,
                    ResourceReadiness::Missing,
                    ResourceReadiness::Missing,
                    ResourceReadiness::Missing,
                ),
            };
        startup_gate(
            rollback_value,
            tools_available,
            executable_in_app_bundle,
            cua_mcp,
            bridge,
            dsh_adapter,
        )?;

        let enrollment_ids = enrollment_allowlist(options.enrollment_ids())?;
        let bridge_path = bridge_path.ok_or_else(|| {
            ComputerUseStartError::NotPackaged("bridge resource path is unavailable".to_string())
        })?;
        let cua_mcp_path = cua_mcp_path.ok_or_else(|| {
            ComputerUseStartError::NotPackaged("cua-mcp resource path is unavailable".to_string())
        })?;
        let dsh_adapter_module = dsh_adapter_module.ok_or_else(|| {
            ComputerUseStartError::NotPackaged(
                "DSH Computer Use adapter path is unavailable".to_string(),
            )
        })?;
        let peer_verifier = ComputerUsePeerVerifier::new(bridge_path).map_err(|error| {
            ComputerUseStartError::SecurityUnavailable(format!("{:?}: {error}", error.kind()))
        })?;
        let bridge_executable = peer_verifier.expected_executable().to_path_buf();
        let verifier = AllowlistedPeerVerifier::new(peer_verifier, enrollment_ids);
        let audit_path = native_audit_path()?;
        prepare_private_audit_directory(&audit_path)?;
        let event_host = Arc::new(
            ComputerUseEventHost::new(cua_mcp_path.clone())
                .map_err(ComputerUseStartError::EventUnavailable)?,
        );
        let event_instance_id = uuid::Uuid::new_v4().simple().to_string();
        let event_run_dir = default_sidecar_event_run_dir()
            .map_err(|error| ComputerUseStartError::EventUnavailable(error.to_string()))?;
        let event_socket_path = sidecar_event_socket_path(&event_run_dir, &event_instance_id)
            .map_err(|error| ComputerUseStartError::EventUnavailable(error.to_string()))?;
        let event_socket_config = ComputerUseEventHost::socket_config(
            Arc::clone(&event_host),
            event_instance_id.clone(),
            event_socket_path.clone(),
        );

        let socket_path = options
            .socket_path()
            .map(Path::to_path_buf)
            .unwrap_or_else(agi_computer_use::default_broker_socket_path);
        let socket_existed_before_start = std::fs::symlink_metadata(&socket_path).is_ok();
        let mut config = UnixBrokerConfig::new(socket_path.clone()).with_verifier(verifier);
        config.required_protocol_fingerprint = required_protocol_fingerprint();
        let sidecar = StdioSidecar::new(cua_mcp_path).with_event_socket(event_socket_config);
        let actor = BrokerActor::new(ControlState::Ready, sidecar)
            .with_audit_sink(FileAuditSink::new(audit_path.clone()))
            .with_dsh_call_verifier(move |proof, raw_tool| {
                verify_dsh_call_mac(&dsh_call_verifier, proof, raw_tool)
            });
        let runtime = match UnixBrokerRuntime::start(actor, config) {
            Ok(runtime) => runtime,
            Err(error) => {
                if !socket_existed_before_start {
                    remove_socket_if_present(&socket_path);
                }
                return Err(ComputerUseStartError::RuntimeUnavailable(error.to_string()));
            }
        };
        if let Err(error) = event_host.install_mailbox(runtime.handle().sidecar_event_mailbox()) {
            let _ = runtime.shutdown().await;
            remove_socket_if_present(&socket_path);
            return Err(ComputerUseStartError::EventUnavailable(error));
        }

        let running = RunningHost::new(
            runtime,
            bridge_executable,
            dsh_adapter_module,
            audit_path,
            event_socket_path,
            event_instance_id,
        );
        let info = running.info.clone();
        let duplicate = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if state.is_some() {
                Some(running)
            } else {
                *state = Some(running);
                None
            }
        };
        if let Some(running) = duplicate {
            let _ = running.runtime.shutdown().await;
            remove_socket_if_present(&socket_path);
            return Err(ComputerUseStartError::AlreadyRunning);
        }
        Ok(info)
    }

    /// Explicitly close the host and await runtime shutdown.
    pub async fn shutdown(&self) -> Result<(), CuaError> {
        self.shutdown_with_reason("computer use host shutdown")
            .await
    }

    pub(crate) async fn shutdown_with_reason(&self, reason: &str) -> Result<(), CuaError> {
        let _lifecycle = self.lifecycle.lock().await;
        let running = {
            self.state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .take()
        };
        let Some(running) = running else {
            return Ok(());
        };
        let socket_path = running.info.socket_path.clone();

        // Cancel active work and ask the sidecar to stop before awaiting the
        // broker runtime's own shutdown.
        let _ = running.handle.stop(Some(reason.to_string())).await;
        let shutdown = running.runtime.shutdown().await;
        remove_socket_if_present(&socket_path);
        shutdown
    }

    pub fn is_running(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_some()
    }

    pub fn runtime_info(&self) -> Option<RuntimeInfo> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|running| running.info.clone())
    }

    /// Report the host's real lifecycle state.
    ///
    /// The listener and the execution surface come from the same evidence: the
    /// Core-owned broker is either running (this host holds a live runtime) or
    /// it is not. There is no third "listener up but execution withheld" state,
    /// because nothing downstream ever read these fields as a gate.
    pub fn status(&self) -> ComputerUseHostStatus {
        let runtime = self.runtime_info();
        let listener_running = runtime.is_some();
        ComputerUseHostStatus {
            listener_running,
            execution_available: listener_running,
            unavailable_reason: if listener_running {
                None
            } else {
                Some(BROKER_NOT_RUNNING)
            },
            runtime,
        }
    }

    /// Read a host-owned snapshot. A closed host has no snapshot, not an error.
    pub async fn snapshot(&self) -> Result<Option<BrokerSnapshot>, CuaError> {
        let Some(handle) = self.handle()? else {
            return Ok(None);
        };
        handle.snapshot().await.map(Some)
    }

    /// Read the scoped DSH registry without waiting for the broker actor.
    pub fn activity_snapshot(&self) -> Result<Option<DshCallActivitySnapshot>, CuaError> {
        Ok(self.handle()?.map(|handle| handle.activity_snapshot()))
    }

    /// Subscribe to broker events. A closed host has no event source.
    pub fn subscribe(&self) -> Result<BrokerSubscription, CuaError> {
        self.handle()?
            .map(|handle| handle.subscribe())
            .ok_or_else(stopped_error)
    }

    pub async fn approve(&self, approval_id: &str) -> Result<HostAck, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .approve(approval_id)
            .await
    }

    pub async fn deny(&self, approval_id: &str) -> Result<HostAck, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .deny(approval_id)
            .await
    }

    pub async fn pause(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .pause(reason)
            .await
    }

    pub async fn resume(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .resume(reason)
            .await
    }

    pub async fn takeover(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .takeover(reason)
            .await
    }

    pub async fn takeover_for(
        &self,
        identity: DshCallIdentity,
        reason: Option<String>,
    ) -> Result<HostAck, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .takeover_for(identity, reason)
            .await
    }

    pub async fn stop(&self, reason: Option<String>) -> Result<HostAck, CuaError> {
        self.handle()?.ok_or_else(stopped_error)?.stop(reason).await
    }

    pub async fn clear_audit(&self) -> Result<AuditClearAck, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .clear_audit()
            .await
    }

    pub async fn audit_tail(&self, limit: usize) -> Result<AuditTail, CuaError> {
        self.handle()?
            .ok_or_else(stopped_error)?
            .audit_tail(limit)
            .await
    }

    fn handle(&self) -> Result<Option<BrokerHandle>, CuaError> {
        Ok(self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref()
            .map(|running| running.handle.clone()))
    }

    #[cfg(test)]
    fn attach_runtime_for_test(
        &self,
        runtime: UnixBrokerRuntime,
        audit_path: PathBuf,
    ) -> RuntimeInfo {
        let running = RunningHost::new(
            runtime,
            PathBuf::from("/tmp/test-bridge"),
            PathBuf::from("/tmp/test-adapter.js"),
            audit_path,
            PathBuf::from("/tmp/test-events.sock"),
            "test-event-instance".to_string(),
        );
        let info = running.info.clone();
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(state.is_none(), "test host already has a runtime");
        *state = Some(running);
        info
    }
}

fn stopped_error() -> CuaError {
    CuaError::sidecar_unavailable("computer use host is not running")
}

fn remove_socket_if_present(path: &Path) {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_socket() => {
            let _ = std::fs::remove_file(path);
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;
    use std::os::unix::net::UnixStream as StdUnixStream;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    use agi_computer_use::frame::{decode_frame, read_frame, write_frame};
    use agi_computer_use::protocol::{
        BridgeCommand, BridgeEventKind, BridgeRequest, BridgeResponse,
    };
    use agi_computer_use::{
        AuditRecord, AuditResult, AuditSink, AuditToolMetadata, CuaErrorCode, DshCallIdentity,
        FileAuditSink, SidecarClient,
    };
    use serde_json::json;
    use tempfile::tempdir;
    use tokio::time::timeout;

    use crate::Core;

    struct TestSignedVerifier {
        executable: PathBuf,
    }

    impl SignedPeerVerifier for TestSignedVerifier {
        fn verify_signed_peer(
            &self,
            _accepted_socket: BorrowedFd<'_>,
        ) -> Result<VerifiedBridgePeer, CuaError> {
            Ok(VerifiedBridgePeer {
                executable: self.executable.clone(),
                team_id: "TESTTEAM".to_string(),
                signing_id: "com.test.bridge".to_string(),
                cdhash: "test-cdhash".to_string(),
                pid: 42,
                hardened_runtime: true,
            })
        }
    }

    struct TestBridgeVerifier;

    impl BridgePeerVerifier for TestBridgeVerifier {
        fn verify(
            &self,
            peer: &BridgePeer,
            _accepted_socket: BorrowedFd<'_>,
        ) -> Result<AuthorizedBridge, CuaError> {
            Ok(AuthorizedBridge {
                client_id: peer.claimed_client_id.clone(),
                session_id: peer.claimed_session_id.clone(),
                executable: PathBuf::from("/tmp/test-bridge"),
            })
        }
    }

    struct TestSidecar {
        stops: Arc<AtomicUsize>,
    }

    impl SidecarClient for TestSidecar {
        fn call_tool(
            &mut self,
            _tool: &str,
            _arguments: &serde_json::Value,
        ) -> Result<serde_json::Value, CuaError> {
            Ok(json!({}))
        }

        fn stop(&mut self) -> Result<(), CuaError> {
            self.stops.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }

    struct BlockingSidecar {
        started: Arc<AtomicBool>,
        cancelled: Arc<AtomicBool>,
    }

    impl SidecarClient for BlockingSidecar {
        fn call_tool(
            &mut self,
            _tool: &str,
            _arguments: &serde_json::Value,
        ) -> Result<serde_json::Value, CuaError> {
            Ok(json!({ "ok": true }))
        }

        fn call_tool_cancellable(
            &mut self,
            _tool: &str,
            _arguments: &serde_json::Value,
            cancel: &agi_computer_use::SidecarCancelToken,
        ) -> Result<serde_json::Value, CuaError> {
            self.started.store(true, Ordering::SeqCst);
            while !cancel.is_cancelled() {
                std::thread::sleep(Duration::from_millis(5));
            }
            self.cancelled.store(true, Ordering::SeqCst);
            Err(CuaError::state_required("cancelled by shutdown"))
        }

        fn cancellation_safe(&self) -> bool {
            true
        }
    }

    fn audit_record(timestamp_unix_ms: u64) -> AuditRecord {
        AuditRecord::tool(AuditToolMetadata {
            timestamp_unix_ms,
            client_id: "client".to_string(),
            session_id: "session".to_string(),
            app_bundle_id: Some("com.example.app".to_string()),
            window_id: Some("1".to_string()),
            tool: "list_apps".to_string(),
            result: AuditResult::Ok,
            error_code: None,
            action_digest: Some("digest".to_string()),
            protocol_fingerprint: required_protocol_fingerprint(),
        })
    }

    const TEST_PLUGIN_TOKEN: &str = "plugin-token-vector";
    const TEST_ISSUED_AT_UNIX_MS: i64 = 1_700_000_000_000;
    const TEST_RAW_TOOL: &str = "get_app_state";
    const TEST_MAC: &str = "64b38ad83f168df3dade17cdc6784fd578a514c13de5950e35b60d9c42b07b6d";

    fn test_dsh_call_proof() -> DshCallProof {
        DshCallProof {
            identity: DshCallIdentity {
                session_id: "session-vector".to_string(),
                turn: 7,
                call_id: "call-vector".to_string(),
                root_call_id: "root-vector".to_string(),
            },
            issued_at_unix_ms: TEST_ISSUED_AT_UNIX_MS,
            nonce: "nonce-vector".to_string(),
            mac: TEST_MAC.to_string(),
        }
    }

    fn peer(client_id: &str, session_id: &str) -> BridgePeer {
        BridgePeer {
            pid: Some(42),
            uid: 501,
            gid: 20,
            claimed_client_id: client_id.to_string(),
            claimed_session_id: session_id.to_string(),
            protocol_fingerprint: None,
            capabilities: Vec::new(),
        }
    }

    fn verify_enrollment(
        verifier: &AllowlistedPeerVerifier<TestSignedVerifier>,
        peer: &BridgePeer,
    ) -> Result<AuthorizedBridge, CuaError> {
        let (accepted, _bridge) = StdUnixStream::pair().unwrap();
        verifier.verify(peer, accepted.as_fd())
    }

    fn test_socket_path(label: &str) -> PathBuf {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = PathBuf::from(format!(
            "/tmp/agi-core-cu-{}-{sequence}-{label}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("broker.sock")
    }

    fn start_test_runtime(
        socket_path: PathBuf,
        stops: Arc<AtomicUsize>,
        audit_path: PathBuf,
    ) -> UnixBrokerRuntime {
        let actor = BrokerActor::new(ControlState::Ready, TestSidecar { stops })
            .with_audit_sink(FileAuditSink::new(audit_path));
        let config = UnixBrokerConfig::new(socket_path).with_verifier(TestBridgeVerifier);
        UnixBrokerRuntime::start(actor, config).unwrap()
    }

    #[tokio::test]
    async fn core_host_defaults_to_no_runtime_listener_or_snapshot() {
        let core = Core::new(Vec::new());
        let host = core.computer_use();
        assert!(!host.is_running());
        assert!(host.runtime_info().is_none());
        let status = host.status();
        assert!(!status.listener_running);
        assert!(!status.execution_available);
        assert_eq!(status.unavailable_reason, Some(BROKER_NOT_RUNNING));
        assert!(status.runtime.is_none());
        assert!(host.snapshot().await.unwrap().is_none());
        assert_eq!(
            host.clear_audit().await.unwrap_err().code,
            CuaErrorCode::SidecarUnavailable
        );
        assert_eq!(
            host.audit_tail(10).await.unwrap_err().code,
            CuaErrorCode::SidecarUnavailable
        );
        let subscribe_error = match host.subscribe() {
            Ok(_) => panic!("closed host must not provide an event subscription"),
            Err(error) => error,
        };
        assert_eq!(subscribe_error.code, CuaErrorCode::SidecarUnavailable);
        assert_eq!(
            host.pause(None).await.unwrap_err().code,
            CuaErrorCode::SidecarUnavailable
        );
    }

    #[tokio::test]
    async fn core_start_requires_the_toolbox_preference_before_binding() {
        let core = Core::new(Vec::new());
        assert_eq!(
            core.start_computer_use_host(StartOptions::default())
                .await
                .unwrap_err(),
            ComputerUseStartError::ToolDisabled
        );
        assert!(!core.computer_use().is_running());
        assert!(core.computer_use().runtime_info().is_none());
    }

    #[test]
    fn required_protocol_fingerprint_matches_generated_contract() {
        assert_eq!(
            required_protocol_fingerprint(),
            Some(agi_computer_use::contract::PROTOCOL_FINGERPRINT.to_string())
        );
    }

    #[test]
    fn tool_execution_proof_verifier_checks_the_cross_language_vector() {
        let mut proof = test_dsh_call_proof();
        let verifier = DshCallMac::new_from_slice(TEST_PLUGIN_TOKEN.as_bytes()).unwrap();
        let wrong_key = DshCallMac::new_from_slice(b"wrong-key").unwrap();

        assert!(verify_dsh_call_mac(&verifier, &proof, TEST_RAW_TOOL));
        assert!(!verify_dsh_call_mac(&verifier, &proof, "list_apps"));
        assert!(!verify_dsh_call_mac(&wrong_key, &proof, TEST_RAW_TOOL));
        proof.identity.call_id.push_str("-tampered");
        assert!(!verify_dsh_call_mac(&verifier, &proof, TEST_RAW_TOOL));

        for invalid_mac in [
            TEST_MAC.to_uppercase(),
            TEST_MAC[..63].into(),
            "z".repeat(64),
        ] {
            let mut proof = test_dsh_call_proof();
            proof.mac = invalid_mac;
            assert!(!verify_dsh_call_mac(&verifier, &proof, TEST_RAW_TOOL));
        }
    }

    #[tokio::test]
    async fn tool_execution_proof_verifier_host_is_fail_closed_and_replaceable() {
        let host = ComputerUseHost::new();
        assert_eq!(
            host.start(StartOptions::default()).await.unwrap_err(),
            ComputerUseStartError::ProofVerifierUnavailable
        );
        host.configure_dsh_tool_execution_proof_verifier(TEST_PLUGIN_TOKEN)
            .unwrap();
        assert!(host
            .configure_dsh_tool_execution_proof_verifier("")
            .is_err());

        let proof = test_dsh_call_proof();
        let verifies = || {
            let verifier = host.proof_verifier.lock().unwrap();
            verify_dsh_call_mac(verifier.as_ref().unwrap(), &proof, TEST_RAW_TOOL)
        };
        assert!(verifies());
        host.configure_dsh_tool_execution_proof_verifier("replacement-key")
            .unwrap();
        assert!(!verifies());
    }

    #[test]
    fn audit_path_is_the_private_application_support_location() {
        assert_eq!(
            audit_path_for_home(Path::new("/Users/example")),
            PathBuf::from(
                "/Users/example/Library/Application Support/AGI Mizar/computer-use/audit.jsonl"
            )
        );
    }

    #[test]
    fn startup_gate_requires_os_bundle_and_executable_resources_but_no_env_opt_in() {
        let ready = ResourceReadiness::ExecutableRegularFile;
        let adapter_ready = ResourceReadiness::RegularFile;
        // No environment variable at all: a machine that can run the tool is
        // allowed to start it; the toolbox preference is checked separately.
        assert_eq!(
            startup_gate(None, true, true, ready, ready, adapter_ready),
            Ok(())
        );
        assert_eq!(
            startup_gate(Some("0"), true, true, ready, ready, adapter_ready),
            Ok(())
        );
        // The rollback switch is the only value that still forces the gate shut.
        assert_eq!(
            startup_gate(Some("1"), true, true, ready, ready, adapter_ready),
            Err(ComputerUseStartError::FeatureDisabled)
        );
        assert_eq!(
            startup_gate(Some("1"), false, true, ready, ready, adapter_ready),
            Err(ComputerUseStartError::FeatureDisabled)
        );
        assert_eq!(
            startup_gate(None, false, true, ready, ready, adapter_ready),
            Err(ComputerUseStartError::PlatformUnavailable)
        );
        assert!(matches!(
            startup_gate(None, true, false, ready, ready, adapter_ready),
            Err(ComputerUseStartError::NotPackaged(_))
        ));
        assert_eq!(
            startup_gate(
                None,
                true,
                true,
                ResourceReadiness::Missing,
                ready,
                adapter_ready
            ),
            Err(ComputerUseStartError::ResourceUnavailable {
                resource: tools::CUA_MCP_RESOURCE,
                reason: "file is missing",
            })
        );
        assert_eq!(
            startup_gate(
                None,
                true,
                true,
                ready,
                ResourceReadiness::NotExecutable,
                adapter_ready
            ),
            Err(ComputerUseStartError::ResourceUnavailable {
                resource: tools::CUA_BRIDGE_RESOURCE,
                reason: "file is not executable",
            })
        );
        assert_eq!(
            startup_gate(None, true, true, ready, ready, ResourceReadiness::Missing),
            Err(ComputerUseStartError::ResourceUnavailable {
                resource: tools::DSH_COMPUTER_USE_ADAPTER_RESOURCE,
                reason: "file is missing",
            })
        );
    }

    #[test]
    fn resource_check_requires_an_executable_regular_non_symlink_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("tool");
        std::fs::write(&file, b"tool").unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            inspect_executable_regular_file(&file),
            ResourceReadiness::ExecutableRegularFile
        );

        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(inspect_regular_file(&file), ResourceReadiness::RegularFile);
        assert_eq!(
            inspect_executable_regular_file(&file),
            ResourceReadiness::NotExecutable
        );

        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&file, &link).unwrap();
        assert_eq!(
            inspect_executable_regular_file(&link),
            ResourceReadiness::Symlink
        );
        assert_eq!(
            inspect_executable_regular_file(&dir.path().join("missing")),
            ResourceReadiness::Missing
        );
        assert_eq!(
            inspect_executable_regular_file(dir.path()),
            ResourceReadiness::NotRegularFile
        );
    }

    #[test]
    fn enrollment_verifier_requires_signed_peer_and_exact_allowlist_match() {
        let signed = TestSignedVerifier {
            executable: PathBuf::from("/tmp/agi-cua-bridge"),
        };
        let empty = AllowlistedPeerVerifier::new(signed, HashSet::new());
        let error = verify_enrollment(&empty, &peer("enrollment-a", "session-a")).unwrap_err();
        assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
        assert!(error.message.contains("not enrolled"));

        let signed = TestSignedVerifier {
            executable: PathBuf::from("/tmp/agi-cua-bridge"),
        };
        let allowlisted =
            AllowlistedPeerVerifier::new(signed, HashSet::from(["enrollment-a".to_string()]));
        let error =
            verify_enrollment(&allowlisted, &peer("enrollment-b", "session-a")).unwrap_err();
        assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
        assert!(error.message.contains("not enrolled"));

        let authorized =
            verify_enrollment(&allowlisted, &peer("enrollment-a", "session-a")).unwrap();
        assert_eq!(authorized.client_id, "enrollment-a");
        assert_eq!(authorized.session_id, "session-a");
        assert_eq!(authorized.executable, PathBuf::from("/tmp/agi-cua-bridge"));

        let error = verify_enrollment(&allowlisted, &peer("enrollment-a", "   ")).unwrap_err();
        assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
        assert!(error.message.contains("sessionId is empty"));

        let error = verify_enrollment(&allowlisted, &peer("   ", "session-a")).unwrap_err();
        assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
        assert!(error.message.contains("clientId is empty"));
    }

    #[test]
    fn enrollment_allowlist_rejects_blank_entries_and_uses_exact_matches() {
        assert_eq!(
            enrollment_allowlist(&["enrollment-a".to_string(), "  ".to_string()]),
            Err(ComputerUseStartError::InvalidEnrollmentId)
        );
        let ids = enrollment_allowlist(&[" enrollment-a ".to_string()]).unwrap();
        assert!(ids.contains(" enrollment-a "));
        assert!(!ids.contains("enrollment-a"));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fake_runtime_lifecycle_exposes_snapshot_events_controls_and_shutdown() {
        let socket_path = test_socket_path("lifecycle");
        let _ = std::fs::remove_file(&socket_path);
        let audit_dir = tempdir().unwrap();
        let audit_path = audit_dir.path().join("audit.jsonl");
        let seed_sink = FileAuditSink::new(&audit_path);
        let now_unix_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis()
            .try_into()
            .unwrap_or(u64::MAX);
        seed_sink.append(&audit_record(now_unix_ms)).unwrap();
        let stops = Arc::new(AtomicUsize::new(0));
        let runtime =
            start_test_runtime(socket_path.clone(), Arc::clone(&stops), audit_path.clone());
        let host = ComputerUseHost::new();
        let info = host.attach_runtime_for_test(runtime, audit_path);
        assert_eq!(info.socket_path, socket_path);
        assert!(host.is_running());
        assert!(socket_path.exists());
        let status = host.status();
        assert!(status.listener_running);
        assert!(status.execution_available);
        assert_eq!(status.unavailable_reason, None);
        assert_eq!(status.runtime, Some(info));
        let audit = host.audit_tail(10).await.unwrap();
        assert!(audit.persistent);
        assert_eq!(audit.records.len(), 1);
        assert!(host.clear_audit().await.unwrap().cleared);
        assert!(host.audit_tail(10).await.unwrap().records.is_empty());

        let snapshot = host.snapshot().await.unwrap().unwrap();
        assert_eq!(snapshot.state, ControlState::Ready);
        assert_eq!(
            host.approve("missing").await.unwrap_err().code,
            CuaErrorCode::StateRequired
        );
        assert_eq!(
            host.deny("missing").await.unwrap_err().code,
            CuaErrorCode::StateRequired
        );

        let mut events = host.subscribe().unwrap();
        let paused = host.pause(Some("test pause".to_string())).await.unwrap();
        assert_eq!(paused.state, ControlState::Paused);
        let event = timeout(Duration::from_secs(5), events.recv())
            .await
            .expect("pause event timed out")
            .unwrap();
        match event.event {
            BridgeEventKind::StatusChanged { status } => {
                assert_eq!(status.state, ControlState::Paused);
            }
            other => panic!("unexpected event: {other:?}"),
        }

        assert_eq!(
            host.resume(Some("test resume".to_string()))
                .await
                .unwrap()
                .state,
            ControlState::Ready
        );
        assert_eq!(
            host.takeover(Some("test takeover".to_string()))
                .await
                .unwrap()
                .state,
            ControlState::Takeover
        );
        assert_eq!(
            host.stop(Some("test stop".to_string()))
                .await
                .unwrap()
                .state,
            ControlState::Stopped
        );

        host.shutdown().await.unwrap();
        assert!(!host.is_running());
        // Stopping the broker must flip the reported execution surface back to
        // unavailable, with a concrete reason instead of the old placeholder.
        let stopped = host.status();
        assert!(!stopped.listener_running);
        assert!(!stopped.execution_available);
        assert_eq!(stopped.unavailable_reason, Some(BROKER_NOT_RUNNING));
        assert!(stopped.runtime.is_none());
        assert!(host.snapshot().await.unwrap().is_none());
        assert!(!socket_path.exists());
        assert!(stops.load(Ordering::SeqCst) >= 1);
        let _ = std::fs::remove_dir_all(socket_path.parent().unwrap());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn toolbox_disable_revokes_the_attached_runtime_and_is_idempotent() {
        let socket_path = test_socket_path("toolbox-disable");
        let _ = std::fs::remove_file(&socket_path);
        let audit_dir = tempdir().unwrap();
        let stops = Arc::new(AtomicUsize::new(0));
        let runtime = start_test_runtime(
            socket_path.clone(),
            Arc::clone(&stops),
            audit_dir.path().join("audit.jsonl"),
        );
        let core = Core::new(Vec::new());
        core.computer_use()
            .attach_runtime_for_test(runtime, audit_dir.path().join("audit.jsonl"));
        assert!(core.computer_use().status().listener_running);
        assert!(socket_path.exists());

        let rows = crate::tools::set_enabled(&core, crate::tools::COMPUTER_USE, false)
            .await
            .unwrap();
        assert!(!core.preferences_tool_prefs().computer_use);
        assert!(!core.computer_use().status().listener_running);
        assert!(!socket_path.exists());
        assert!(stops.load(Ordering::SeqCst) >= 1);
        assert!(!rows
            .iter()
            .any(|row| row.id == crate::tools::COMPUTER_USE && row.enabled));

        let rows = crate::tools::set_enabled(&core, crate::tools::COMPUTER_USE, false)
            .await
            .unwrap();
        assert!(!core.preferences_tool_prefs().computer_use);
        assert!(!core.computer_use().is_running());
        assert!(!rows
            .iter()
            .any(|row| row.id == crate::tools::COMPUTER_USE && row.enabled));
        let _ = std::fs::remove_dir_all(socket_path.parent().unwrap());
    }

    async fn read_test_response(stream: &mut tokio::net::UnixStream) -> BridgeResponse {
        let body = timeout(Duration::from_secs(3), read_frame(stream))
            .await
            .expect("bridge response before timeout")
            .expect("read bridge response");
        decode_frame(&body).expect("decode bridge response")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "requires local Unix socket permission; Codex sandbox denies UDS bind"]
    async fn shutdown_cancels_active_work_and_removes_the_listener() {
        let socket_path = test_socket_path("active-shutdown");
        let _ = std::fs::remove_file(&socket_path);
        let audit_dir = tempdir().unwrap();
        let started = Arc::new(AtomicBool::new(false));
        let cancelled = Arc::new(AtomicBool::new(false));
        let actor = BrokerActor::new(
            ControlState::Ready,
            BlockingSidecar {
                started: Arc::clone(&started),
                cancelled: Arc::clone(&cancelled),
            },
        )
        .with_audit_sink(FileAuditSink::new(audit_dir.path().join("audit.jsonl")));
        let config = UnixBrokerConfig::new(socket_path.clone()).with_verifier(TestBridgeVerifier);
        let runtime = UnixBrokerRuntime::start(actor, config).unwrap();
        let host = ComputerUseHost::new();
        host.attach_runtime_for_test(runtime, audit_dir.path().join("audit.jsonl"));

        let mut stream = timeout(
            Duration::from_secs(3),
            tokio::net::UnixStream::connect(&socket_path),
        )
        .await
        .expect("connect before timeout")
        .expect("connect bridge");
        write_frame(
            &mut stream,
            &BridgeRequest::new(
                "initialize",
                BridgeCommand::InitializeClient {
                    client_id: "client".to_string(),
                    session_id: "session".to_string(),
                    protocol_fingerprint: required_protocol_fingerprint(),
                    capabilities: Vec::new(),
                },
            ),
        )
        .await
        .unwrap();
        assert!(read_test_response(&mut stream).await.error.is_none());

        write_frame(
            &mut stream,
            &BridgeRequest::new(
                "active-call",
                BridgeCommand::CallTool {
                    client_id: "client".to_string(),
                    session_id: "session".to_string(),
                    tool: "list_apps".to_string(),
                    arguments: json!({}),
                    dsh_call: None,
                    via_js: false,
                },
            ),
        )
        .await
        .unwrap();
        timeout(Duration::from_secs(3), async {
            while !started.load(Ordering::SeqCst) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("active sidecar call before timeout");

        host.shutdown().await.unwrap();
        assert!(cancelled.load(Ordering::SeqCst));
        assert!(!socket_path.exists());
        let _ = std::fs::remove_dir_all(socket_path.parent().unwrap());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_host_uses_runtime_drop_fallback_to_remove_socket() {
        let socket_path = test_socket_path("drop");
        let _ = std::fs::remove_file(&socket_path);
        let audit_dir = tempdir().unwrap();
        let stops = Arc::new(AtomicUsize::new(0));
        let runtime = start_test_runtime(
            socket_path.clone(),
            stops,
            audit_dir.path().join("audit.jsonl"),
        );
        let host = ComputerUseHost::new();
        host.attach_runtime_for_test(runtime, audit_dir.path().join("audit.jsonl"));
        assert!(socket_path.exists());

        drop(host);
        assert!(!socket_path.exists());
        let _ = std::fs::remove_dir_all(socket_path.parent().unwrap());
    }
}
