use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{mpsc, watch};
use tokio::task::{JoinHandle, JoinSet};

use crate::error::FrameError;
use crate::frame::{decode_frame, read_frame};
use crate::protocol::{FrameEvent, ToolProgressEvent};

pub const SIDECAR_EVENT_PROTOCOL_FINGERPRINT: &str = crate::contract::PROTOCOL_FINGERPRINT;

const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum SidecarEventError {
    #[error("sidecar event configuration error: {0}")]
    Config(String),
    #[error("sidecar event socket is already active: {0}")]
    ActiveSocket(PathBuf),
    #[error("sidecar event handshake timed out")]
    HandshakeTimeout,
    #[error("sidecar event sink is closed")]
    SinkClosed,
    #[error("sidecar event peer verification failed: {0}")]
    PeerVerification(String),
    #[error("sidecar event task stopped unexpectedly")]
    TaskStopped,
    #[error("sidecar event task failed: {0}")]
    TaskJoin(#[from] tokio::task::JoinError),
    #[error("sidecar event frame error: {0}")]
    Frame(#[from] FrameError),
    #[error("sidecar event I/O error: {0}")]
    Io(#[from] io::Error),
}

#[derive(Clone)]
pub struct SidecarEventConfig {
    pub run_dir: PathBuf,
    pub instance_id: String,
    pub expected_pid: u32,
    pub verifier: Arc<dyn SidecarEventPeerVerifier>,
    pub handshake_timeout: Duration,
    pub idle_timeout: Duration,
}

impl SidecarEventConfig {
    pub fn new(
        run_dir: impl Into<PathBuf>,
        instance_id: impl Into<String>,
        expected_pid: u32,
    ) -> Self {
        Self {
            run_dir: run_dir.into(),
            instance_id: instance_id.into(),
            expected_pid,
            verifier: Arc::new(FailClosedSidecarEventPeerVerifier),
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            idle_timeout: DEFAULT_IDLE_TIMEOUT,
        }
    }

    pub fn with_verifier(mut self, verifier: impl SidecarEventPeerVerifier) -> SidecarEventConfig {
        self.verifier = Arc::new(verifier);
        self
    }
}

pub struct SidecarEventPeer<'a> {
    pub accepted_socket: BorrowedFd<'a>,
    pub instance_id: &'a str,
    pub expected_pid: u32,
    pub claimed_pid: u32,
}

pub trait SidecarEventPeerVerifier: Send + Sync + 'static {
    fn verify(&self, peer: &SidecarEventPeer<'_>) -> Result<(), SidecarEventError>;
}

#[derive(Debug, Default, Clone, Copy)]
pub struct FailClosedSidecarEventPeerVerifier;

impl SidecarEventPeerVerifier for FailClosedSidecarEventPeerVerifier {
    fn verify(&self, _peer: &SidecarEventPeer<'_>) -> Result<(), SidecarEventError> {
        Err(SidecarEventError::PeerVerification(
            "sidecar event peer verifier is not configured".to_string(),
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SidecarEvent {
    #[serde(deserialize_with = "non_empty_event_id")]
    pub event_id: String,
    pub event: SidecarEventKind,
}

impl SidecarEvent {
    pub fn tool_progress(event_id: impl Into<String>, progress: ToolProgressEvent) -> Self {
        Self {
            event_id: event_id.into(),
            event: SidecarEventKind::ToolProgress { progress },
        }
    }

    pub fn frame(event_id: impl Into<String>, frame: FrameEvent) -> Self {
        Self {
            event_id: event_id.into(),
            event: SidecarEventKind::Frame { frame },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum SidecarEventKind {
    ToolProgress { progress: ToolProgressEvent },
    Frame { frame: FrameEvent },
}

fn non_empty_event_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if value.trim().is_empty() {
        return Err(D::Error::custom("eventId must not be empty"));
    }
    Ok(value)
}

#[derive(Debug)]
pub struct SidecarEventSink {
    sender: mpsc::Sender<SidecarEvent>,
}

impl Clone for SidecarEventSink {
    fn clone(&self) -> Self {
        Self {
            sender: self.sender.clone(),
        }
    }
}

impl SidecarEventSink {
    pub async fn send(&self, event: SidecarEvent) -> Result<(), SidecarEventError> {
        self.sender
            .send(event)
            .await
            .map_err(|_| SidecarEventError::SinkClosed)
    }

    async fn reserve(&self) -> Result<mpsc::Permit<'_, SidecarEvent>, SidecarEventError> {
        self.sender
            .reserve()
            .await
            .map_err(|_| SidecarEventError::SinkClosed)
    }

    async fn closed(&self) {
        self.sender.closed().await;
    }

    fn is_closed(&self) -> bool {
        self.sender.is_closed()
    }
}

#[derive(Debug)]
pub struct SidecarEventReceiver {
    receiver: mpsc::Receiver<SidecarEvent>,
}

impl SidecarEventReceiver {
    pub async fn recv(&mut self) -> Option<SidecarEvent> {
        self.receiver.recv().await
    }

    pub fn try_recv(&mut self) -> Result<SidecarEvent, mpsc::error::TryRecvError> {
        self.receiver.try_recv()
    }
}

pub fn bounded_channel(
    capacity: usize,
) -> Result<(SidecarEventSink, SidecarEventReceiver), SidecarEventError> {
    if capacity == 0 {
        return Err(SidecarEventError::Config(
            "sidecar event channel capacity must be greater than zero".to_string(),
        ));
    }
    let (sender, receiver) = mpsc::channel(capacity);
    Ok((
        SidecarEventSink { sender },
        SidecarEventReceiver { receiver },
    ))
}

/// macOS rejects `bind` with `AF_UNIX path too long` once the path reaches 104
/// bytes, so 103 is the hard ceiling for any socket we create.
pub const MAX_UNIX_SOCKET_PATH_BYTES: usize = 103;
/// Hard limit for the event socket path. Checked while the path is built so a
/// too-long path reports a readable error instead of a bare `bind` failure.
pub const SIDECAR_EVENT_SOCKET_PATH_LIMIT: usize = 100;
/// Preferred upper bound: keep at least 20 bytes of slack below the `AF_UNIX`
/// ceiling so a later path tweak cannot silently reintroduce the overflow.
pub const SIDECAR_EVENT_SOCKET_PATH_AIM: usize = 83;

const SIDECAR_EVENT_SOCKET_PREFIX: &str = "cu-";
const SIDECAR_EVENT_SOCKET_SUFFIX: &str = ".sock";
/// 40 bits of a stable instance hash, rendered as hex. Long enough that two
/// concurrently running sessions practically never collide, short enough to
/// leave the socket path far below the `AF_UNIX` limit.
const SIDECAR_EVENT_TAG_HEX: usize = 10;
const SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES: usize =
    SIDECAR_EVENT_SOCKET_PREFIX.len() + SIDECAR_EVENT_TAG_HEX + SIDECAR_EVENT_SOCKET_SUFFIX.len();

/// Short, user-private run directory for sidecar event sockets.
///
/// The path used to live under `~/Library/Application Support/AGI Mizar/...`,
/// which is 120 bytes on a normal macOS account and therefore always exceeds
/// the 103-byte `AF_UNIX` limit. The directory is now derived from a short
/// base (the per-user temp dir, `~/Library/Caches`, or `/tmp`) and is chosen by
/// measured length so a long `HOME` cannot break it.
pub fn default_sidecar_event_run_dir() -> Result<PathBuf, SidecarEventError> {
    let temp_dir = std::env::temp_dir();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    default_sidecar_event_run_dir_for(current_euid(), Some(&temp_dir), home.as_deref())
}

/// Environment-injected variant of [`default_sidecar_event_run_dir`], kept
/// separate so tests can prove a pathologically long `HOME` or `TMPDIR` still
/// yields a short socket path without mutating process-wide state.
fn default_sidecar_event_run_dir_for(
    euid: u32,
    temp_dir: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, SidecarEventError> {
    select_short_run_dir(&sidecar_event_run_dir_candidates(euid, temp_dir, home)).ok_or_else(|| {
        SidecarEventError::Config(format!(
            "no sidecar event run directory can hold a {SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES}-byte UDS name within {SIDECAR_EVENT_SOCKET_PATH_LIMIT} bytes"
        ))
    })
}

fn sidecar_event_run_dir_candidates(
    euid: u32,
    temp_dir: Option<&Path>,
    home: Option<&Path>,
) -> Vec<PathBuf> {
    let dir_name = format!("cu{euid}");
    let mut candidates = Vec::new();
    if let Some(temp_dir) = temp_dir {
        candidates.push(canonical_base(temp_dir).join(&dir_name));
    }
    if let Some(home) = home {
        candidates.push(
            canonical_base(&home.join("Library").join("Caches").join("agi-mizar")).join(&dir_name),
        );
    }
    candidates.push(canonical_base(Path::new("/tmp")).join(&dir_name));
    candidates.dedup();
    candidates
}

fn canonical_base(path: &Path) -> PathBuf {
    // `/tmp` and the macOS per-user temp dir are symlinked (`/private/...`).
    // Resolve them now so the length check sees the path `bind` will use.
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn select_short_run_dir(candidates: &[PathBuf]) -> Option<PathBuf> {
    let fits = |run_dir: &PathBuf, limit: usize| {
        path_bytes(run_dir) + 1 + SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES <= limit
    };
    candidates
        .iter()
        .find(|run_dir| fits(run_dir, SIDECAR_EVENT_SOCKET_PATH_AIM))
        .or_else(|| {
            candidates
                .iter()
                .find(|run_dir| fits(run_dir, SIDECAR_EVENT_SOCKET_PATH_LIMIT))
        })
        .cloned()
}

fn path_bytes(path: &Path) -> usize {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().len()
}

fn current_euid() -> u32 {
    // `libc::geteuid` cannot fail.
    unsafe { libc::geteuid() }
}

pub fn sidecar_event_socket_path(
    run_dir: impl AsRef<Path>,
    instance_id: &str,
) -> Result<PathBuf, SidecarEventError> {
    let file_name = sidecar_event_socket_file_name(instance_id)?;
    let path = run_dir.as_ref().join(file_name);
    let length = path_bytes(&path);
    if length > SIDECAR_EVENT_SOCKET_PATH_LIMIT {
        return Err(SidecarEventError::Config(format!(
            "sidecar event UDS path is {length} bytes but may be at most {SIDECAR_EVENT_SOCKET_PATH_LIMIT} (macOS AF_UNIX allows {MAX_UNIX_SOCKET_PATH_BYTES}): {}",
            path.display()
        )));
    }
    Ok(path)
}

/// Deterministic, filesystem-safe socket file name for one instance.
pub fn sidecar_event_socket_file_name(instance_id: &str) -> Result<String, SidecarEventError> {
    validate_instance_id(instance_id)?;
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in instance_id.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let tag = hash & 0x00ff_ffff_ffff; // 40 bits
    let name = format!("{SIDECAR_EVENT_SOCKET_PREFIX}{tag:010x}{SIDECAR_EVENT_SOCKET_SUFFIX}");
    debug_assert_eq!(name.len(), SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES);
    Ok(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SidecarEventOutcome {
    Disconnected,
    IdleTimeout,
    Shutdown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SocketIdentity {
    device: u64,
    inode: u64,
}

type EventTask = JoinHandle<Result<SidecarEventOutcome, SidecarEventError>>;

pub struct SidecarEventRuntime {
    socket_path: PathBuf,
    socket_identity: SocketIdentity,
    shutdown_tx: watch::Sender<bool>,
    task: Option<EventTask>,
}

impl SidecarEventRuntime {
    pub async fn start(
        config: SidecarEventConfig,
        sink: SidecarEventSink,
    ) -> Result<Self, SidecarEventError> {
        validate_config(&config)?;
        let (socket_path, socket_identity, listener) = bind_event_socket(&config)?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(run_event_channel(listener, config, sink, shutdown_rx));

        Ok(Self {
            socket_path,
            socket_identity,
            shutdown_tx,
            task: Some(task),
        })
    }

    pub fn socket_path(&self) -> &Path {
        &self.socket_path
    }

    pub async fn wait(mut self) -> Result<SidecarEventOutcome, SidecarEventError> {
        let result = join_event_task(self.task.take()).await;
        remove_owned_socket(&self.socket_path, self.socket_identity);
        result
    }

    pub async fn shutdown(mut self) -> Result<SidecarEventOutcome, SidecarEventError> {
        let _ = self.shutdown_tx.send(true);
        let result = match join_event_task(self.task.take()).await {
            Ok(_) => Ok(SidecarEventOutcome::Shutdown),
            Err(error) => Err(error),
        };
        remove_owned_socket(&self.socket_path, self.socket_identity);
        result
    }
}

impl Drop for SidecarEventRuntime {
    fn drop(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.task.take() {
            task.abort();
        }
        remove_owned_socket(&self.socket_path, self.socket_identity);
    }
}

fn validate_config(config: &SidecarEventConfig) -> Result<(), SidecarEventError> {
    validate_instance_id(&config.instance_id)?;
    if config.expected_pid == 0 {
        return Err(SidecarEventError::Config(
            "expected sidecar PID must be non-zero".to_string(),
        ));
    }
    if config.handshake_timeout.is_zero() {
        return Err(SidecarEventError::Config(
            "sidecar event handshake timeout must be greater than zero".to_string(),
        ));
    }
    if config.idle_timeout.is_zero() {
        return Err(SidecarEventError::Config(
            "sidecar event idle timeout must be greater than zero".to_string(),
        ));
    }
    if config.run_dir.as_os_str().is_empty() {
        return Err(SidecarEventError::Config(
            "sidecar event run directory must not be empty".to_string(),
        ));
    }
    Ok(())
}

fn validate_instance_id(instance_id: &str) -> Result<(), SidecarEventError> {
    if instance_id.is_empty() {
        return Err(SidecarEventError::Config(
            "sidecar event instance ID must not be empty".to_string(),
        ));
    }
    if instance_id.len() > 128 {
        return Err(SidecarEventError::Config(
            "sidecar event instance ID is too long".to_string(),
        ));
    }
    if instance_id == "."
        || instance_id == ".."
        || instance_id.contains("..")
        || !instance_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(SidecarEventError::Config(
            "sidecar event instance ID contains an unsafe character or path sequence".to_string(),
        ));
    }
    Ok(())
}

fn bind_event_socket(
    config: &SidecarEventConfig,
) -> Result<(PathBuf, SocketIdentity, UnixListener), SidecarEventError> {
    let run_dir = prepare_run_dir(&config.run_dir)?;
    let socket_path = match sidecar_event_socket_path(&run_dir, &config.instance_id) {
        Ok(socket_path) => socket_path,
        Err(error) => {
            remove_empty_owned_run_dir(Some(&run_dir));
            return Err(error);
        }
    };
    if let Err(error) = prepare_socket_path(&socket_path, &run_dir) {
        remove_empty_owned_run_dir(Some(&run_dir));
        return Err(error);
    }

    let listener = UnixListener::bind(&socket_path).map_err(|error| {
        remove_empty_owned_run_dir(Some(&run_dir));
        SidecarEventError::Config(format!(
            "cannot bind sidecar event UDS {}: {error}",
            socket_path.display()
        ))
    })?;
    if let Err(error) = set_socket_mode(&socket_path) {
        let _ = std::fs::remove_file(&socket_path);
        remove_empty_owned_run_dir(Some(&run_dir));
        return Err(error);
    }
    let metadata = std::fs::symlink_metadata(&socket_path)?;
    let socket_identity = socket_identity(&metadata)?;

    Ok((socket_path, socket_identity, listener))
}

fn prepare_run_dir(path: &Path) -> Result<PathBuf, SidecarEventError> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => ensure_plain_directory(path, &metadata)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Create the directory private from the very first instant instead
            // of widening to 0755 until `set_directory_mode` runs.
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(path).map_err(|error| {
                SidecarEventError::Config(format!(
                    "cannot create sidecar event run directory {}: {error}",
                    path.display()
                ))
            })?;
        }
        Err(error) => {
            return Err(SidecarEventError::Config(format!(
                "cannot inspect sidecar event run directory {}: {error}",
                path.display()
            )));
        }
    }

    let metadata = std::fs::symlink_metadata(path)?;
    ensure_plain_directory(path, &metadata)?;
    set_directory_mode(path)?;

    let canonical = std::fs::canonicalize(path).map_err(|error| {
        SidecarEventError::Config(format!(
            "cannot canonicalize sidecar event run directory {}: {error}",
            path.display()
        ))
    })?;
    let canonical_metadata = std::fs::symlink_metadata(&canonical)?;
    ensure_plain_directory(&canonical, &canonical_metadata)?;
    set_directory_mode(&canonical)?;
    Ok(canonical)
}

fn ensure_plain_directory(
    path: &Path,
    metadata: &std::fs::Metadata,
) -> Result<(), SidecarEventError> {
    if metadata.file_type().is_symlink() || !metadata.is_dir() {
        return Err(SidecarEventError::Config(format!(
            "sidecar event run directory must be a non-symlink directory: {}",
            path.display()
        )));
    }
    Ok(())
}

fn set_directory_mode(path: &Path) -> Result<(), SidecarEventError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).map_err(|error| {
        SidecarEventError::Config(format!(
            "cannot set sidecar event run directory mode: {error}"
        ))
    })
}

fn prepare_socket_path(socket_path: &Path, run_dir: &Path) -> Result<(), SidecarEventError> {
    let run_dir_metadata = std::fs::symlink_metadata(run_dir)?;
    let expected_uid = unix_uid(&run_dir_metadata);

    match std::fs::symlink_metadata(socket_path) {
        Ok(metadata) => {
            use std::os::unix::fs::FileTypeExt;
            if !metadata.file_type().is_socket() || unix_uid(&metadata) != expected_uid {
                return Err(SidecarEventError::Config(format!(
                    "refusing to remove a non-owned or non-socket entry at {}",
                    socket_path.display()
                )));
            }
            match std::os::unix::net::UnixStream::connect(socket_path) {
                Ok(_) => {
                    return Err(SidecarEventError::ActiveSocket(socket_path.to_path_buf()));
                }
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                    ) =>
                {
                    std::fs::remove_file(socket_path).map_err(|error| {
                        SidecarEventError::Config(format!(
                            "cannot remove stale sidecar event UDS {}: {error}",
                            socket_path.display()
                        ))
                    })?;
                }
                Err(error) => {
                    return Err(SidecarEventError::Config(format!(
                        "cannot determine whether sidecar event UDS is active at {}: {error}",
                        socket_path.display()
                    )));
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => {
            return Err(SidecarEventError::Config(format!(
                "cannot inspect sidecar event UDS {}: {error}",
                socket_path.display()
            )));
        }
    }
    Ok(())
}

fn unix_uid(metadata: &std::fs::Metadata) -> u32 {
    use std::os::unix::fs::MetadataExt;
    metadata.uid()
}

fn set_socket_mode(path: &Path) -> Result<(), SidecarEventError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(|error| {
        SidecarEventError::Config(format!("cannot set sidecar event UDS mode: {error}"))
    })
}

fn socket_identity(metadata: &std::fs::Metadata) -> Result<SocketIdentity, SidecarEventError> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    if !metadata.file_type().is_socket() || metadata.file_type().is_symlink() {
        return Err(SidecarEventError::Config(
            "sidecar event path is not a plain socket".to_string(),
        ));
    }
    Ok(SocketIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

fn remove_owned_socket(path: &Path, identity: SocketIdentity) {
    let Some(file_name) = path.file_name().and_then(|name| name.to_str()) else {
        return;
    };
    if !file_name.starts_with(SIDECAR_EVENT_SOCKET_PREFIX)
        || !file_name.ends_with(SIDECAR_EVENT_SOCKET_SUFFIX)
    {
        return;
    }
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if unix_uid(&metadata) != current_euid() {
        return;
    }
    if socket_identity(&metadata).is_ok_and(|current| current == identity) {
        let _ = std::fs::remove_file(path);
    }
    remove_empty_owned_run_dir(path.parent());
}

/// Remove the short run directory when it is ours and empty.
///
/// The directory is shared by every session of this user, so the removal is
/// deliberately conservative: only the exact `cu<euid>` name, only when it is
/// a plain directory owned by this process, and only when it is empty. Another
/// live session keeps its socket there, which makes `remove_dir` fail safely.
fn remove_empty_owned_run_dir(run_dir: Option<&Path>) {
    let Some(run_dir) = run_dir else {
        return;
    };
    let expected = format!("cu{}", current_euid());
    if run_dir.file_name().and_then(|name| name.to_str()) != Some(expected.as_str()) {
        return;
    }
    let Ok(metadata) = std::fs::symlink_metadata(run_dir) else {
        return;
    };
    if metadata.file_type().is_symlink()
        || !metadata.is_dir()
        || unix_uid(&metadata) != current_euid()
    {
        return;
    }
    let _ = std::fs::remove_dir(run_dir);
}

async fn join_event_task(
    task: Option<EventTask>,
) -> Result<SidecarEventOutcome, SidecarEventError> {
    let task = task.ok_or(SidecarEventError::TaskStopped)?;
    task.await?
}

async fn run_event_channel(
    listener: UnixListener,
    config: SidecarEventConfig,
    sink: SidecarEventSink,
    shutdown: watch::Receiver<bool>,
) -> Result<SidecarEventOutcome, SidecarEventError> {
    let mut shutdown = shutdown;
    let stream = match accept_verified_sidecar(listener, &config, &mut shutdown).await? {
        HandshakeResult::Connected(stream) => stream,
        HandshakeResult::Shutdown => return Ok(SidecarEventOutcome::Shutdown),
    };
    receive_events(stream, sink, config.idle_timeout, shutdown).await
}

enum HandshakeResult {
    Connected(UnixStream),
    Shutdown,
}

async fn accept_verified_sidecar(
    listener: UnixListener,
    config: &SidecarEventConfig,
    shutdown: &mut watch::Receiver<bool>,
) -> Result<HandshakeResult, SidecarEventError> {
    let deadline = tokio::time::Instant::now() + config.handshake_timeout;
    let mut pending = JoinSet::new();

    loop {
        tokio::select! {
            _ = wait_for_shutdown(shutdown) => {
                pending.abort_all();
                return Ok(HandshakeResult::Shutdown);
            }
            _ = tokio::time::sleep_until(deadline) => {
                pending.abort_all();
                return Err(SidecarEventError::HandshakeTimeout);
            }
            accepted = listener.accept() => {
                let (stream, _) = accepted?;
                let config = config.clone();
                pending.spawn(async move { handshake_sidecar(stream, config).await });
            }
            completed = pending.join_next(), if !pending.is_empty() => {
                if let Some(Ok(Ok(stream))) = completed {
                    pending.abort_all();
                    return Ok(HandshakeResult::Connected(stream));
                }
            }
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SidecarEventHello {
    instance_id: String,
    pid: u32,
    protocol_fingerprint: String,
}

async fn handshake_sidecar(
    mut stream: UnixStream,
    config: SidecarEventConfig,
) -> Result<UnixStream, SidecarEventError> {
    let body = read_frame(&mut stream).await?;
    let hello: SidecarEventHello = decode_frame(&body)?;

    if hello.instance_id != config.instance_id
        || hello.pid != config.expected_pid
        || hello.protocol_fingerprint != SIDECAR_EVENT_PROTOCOL_FINGERPRINT
    {
        return Err(SidecarEventError::PeerVerification(
            "sidecar event hello does not match the configured peer".to_string(),
        ));
    }

    let peer_cred = stream.peer_cred()?;
    let peer_pid = peer_cred
        .pid()
        .and_then(|pid| u32::try_from(pid).ok())
        .ok_or_else(|| {
            SidecarEventError::PeerVerification(
                "cannot read sidecar event peer PID from the accepted socket".to_string(),
            )
        })?;
    if peer_pid != hello.pid {
        return Err(SidecarEventError::PeerVerification(
            "sidecar event hello PID does not match the accepted socket peer".to_string(),
        ));
    }

    config.verifier.verify(&SidecarEventPeer {
        accepted_socket: stream.as_fd(),
        instance_id: &config.instance_id,
        expected_pid: config.expected_pid,
        claimed_pid: hello.pid,
    })?;
    Ok(stream)
}

async fn receive_events(
    mut stream: UnixStream,
    sink: SidecarEventSink,
    idle_timeout: Duration,
    mut shutdown: watch::Receiver<bool>,
) -> Result<SidecarEventOutcome, SidecarEventError> {
    loop {
        let permit = tokio::select! {
            _ = wait_for_shutdown(&mut shutdown) => {
                return Ok(SidecarEventOutcome::Shutdown);
            }
            permit = sink.reserve() => permit?,
        };

        let frame = tokio::select! {
            _ = wait_for_shutdown(&mut shutdown) => {
                return Ok(SidecarEventOutcome::Shutdown);
            }
            _ = sink.closed() => {
                return Err(SidecarEventError::SinkClosed);
            }
            frame = tokio::time::timeout(idle_timeout, read_frame(&mut stream)) => frame,
        };

        let body = match frame {
            Ok(Ok(body)) => body,
            Ok(Err(error)) if is_disconnect(&error) => {
                return Ok(SidecarEventOutcome::Disconnected);
            }
            Ok(Err(error)) => return Err(SidecarEventError::Frame(error)),
            Err(_) => return Ok(SidecarEventOutcome::IdleTimeout),
        };
        let event: SidecarEvent = decode_frame(&body)?;
        if sink.is_closed() {
            return Err(SidecarEventError::SinkClosed);
        }
        permit.send(event);
    }
}

fn is_disconnect(error: &FrameError) -> bool {
    match error {
        FrameError::Eof => true,
        FrameError::Io(error) => matches!(
            error.kind(),
            io::ErrorKind::UnexpectedEof
                | io::ErrorKind::ConnectionAborted
                | io::ErrorKind::ConnectionReset
                | io::ErrorKind::BrokenPipe
        ),
        _ => false,
    }
}

async fn wait_for_shutdown(shutdown: &mut watch::Receiver<bool>) {
    match shutdown.changed().await {
        Ok(()) if !*shutdown.borrow() => {
            std::future::pending::<()>().await;
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    const LONG_HOME: usize = 120;

    fn long_path(prefix: &str, total: usize) -> PathBuf {
        let mut path = String::from(prefix);
        while path.len() < total {
            path.push('h');
        }
        PathBuf::from(path)
    }

    fn socket_len(run_dir: &Path, instance_id: &str) -> usize {
        path_bytes(&sidecar_event_socket_path(run_dir, instance_id).unwrap())
    }

    #[test]
    fn default_run_dir_keeps_the_socket_short_with_a_very_long_home() {
        let home = long_path("/Users/long-home-user", LONG_HOME);
        assert_eq!(path_bytes(&home), LONG_HOME);
        let run_dir =
            default_sidecar_event_run_dir_for(501, Some(Path::new("/private/tmp")), Some(&home))
                .expect("short run directory");
        let length = socket_len(&run_dir, "0123456789abcdef0123456789abcdef");
        assert!(
            length <= SIDECAR_EVENT_SOCKET_PATH_LIMIT,
            "socket path is {length} bytes: {}",
            run_dir.display()
        );
        assert!(
            length <= SIDECAR_EVENT_SOCKET_PATH_AIM,
            "socket path {length} bytes lost its 20-byte headroom"
        );
    }

    #[test]
    fn real_environment_socket_path_fits_the_af_unix_limit() {
        let run_dir = default_sidecar_event_run_dir().expect("run directory");
        let instance = uuid_like_instance();
        let path = sidecar_event_socket_path(&run_dir, &instance).expect("socket path");
        let length = path_bytes(&path);
        println!(
            "sidecar event socket path ({length} bytes): {}",
            path.display()
        );
        assert!(
            length <= SIDECAR_EVENT_SOCKET_PATH_LIMIT,
            "socket path is {length} bytes: {}",
            path.display()
        );
        assert!(
            length < MAX_UNIX_SOCKET_PATH_BYTES,
            "socket path is {length} bytes: {}",
            path.display()
        );
        assert_eq!(
            run_dir.file_name().and_then(|name| name.to_str()),
            Some(format!("cu{}", current_euid()).as_str())
        );
    }

    fn uuid_like_instance() -> String {
        "9f1c2b3a4d5e6f708192a3b4c5d6e7f8".to_string()
    }

    #[test]
    fn long_temp_dir_falls_back_to_a_short_base() {
        let temp_dir = long_path("/private/var/folders/xx", 120);
        let home = long_path("/Users/long-home-user", LONG_HOME);
        let run_dir = default_sidecar_event_run_dir_for(501, Some(&temp_dir), Some(&home))
            .expect("run directory");
        let length = socket_len(&run_dir, "0123456789abcdef0123456789abcdef");
        assert!(
            length <= SIDECAR_EVENT_SOCKET_PATH_AIM,
            "fallback socket path is {length} bytes: {}",
            run_dir.display()
        );
    }

    #[test]
    fn unusable_candidates_are_reported_instead_of_silently_overflowing() {
        let temp_dir = long_path("/private/var/folders/xx", 120);
        let home = long_path("/Users/long-home-user", LONG_HOME);
        let candidates = sidecar_event_run_dir_candidates(501, Some(&temp_dir), Some(&home));
        // `/tmp` is always present, so a sane environment still finds a base.
        assert!(
            select_short_run_dir(&candidates).is_some(),
            "the /tmp fallback must keep a short base available"
        );

        // Without any short base the selector must refuse, so the caller turns
        // it into the readable "no run directory fits" error.
        let too_long = vec![
            long_path("/private/var/folders/xx", 120).join("cu501"),
            long_path("/Users/long-home-user", LONG_HOME).join("cu501"),
        ];
        assert!(select_short_run_dir(&too_long).is_none());
    }

    #[test]
    fn oversized_run_dir_is_rejected_before_bind() {
        let run_dir = long_path("/tmp", 200);
        let error = sidecar_event_socket_path(&run_dir, "instance")
            .expect_err("an over-long run directory must be rejected");
        let message = error.to_string();
        assert!(
            message.contains("may be at most 100"),
            "message must explain the limit: {message}"
        );
        assert!(
            message.contains(&run_dir.display().to_string()),
            "message must name the offending path: {message}"
        );
    }

    #[tokio::test]
    async fn default_run_dir_binds_cleans_up_the_socket_and_the_empty_directory() {
        let run_dir = default_sidecar_event_run_dir().expect("run directory");
        let instance = "cleanup-check-0123456789abcdef";
        let mut config = SidecarEventConfig::new(run_dir.clone(), instance, std::process::id());
        config.handshake_timeout = Duration::from_millis(200);
        let socket_path = sidecar_event_socket_path(&run_dir, instance).expect("socket path");
        let (sink, _receiver) = bounded_channel(4).expect("channel");
        let runtime = SidecarEventRuntime::start(config, sink)
            .await
            .expect("bind the default run directory");
        assert_eq!(runtime.socket_path(), socket_path.as_path());
        assert!(socket_path.exists(), "the event socket must be bound");
        assert_eq!(
            std::fs::metadata(&run_dir)
                .expect("run dir metadata")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            runtime.shutdown().await.expect("shutdown"),
            SidecarEventOutcome::Shutdown
        );
        assert!(!socket_path.exists(), "the owned socket must be removed");
        // The run directory is shared by every sidecar of this user, so it may
        // legitimately still hold another session's socket. What this test owns
        // is its own socket name: that one must be gone, and the directory must
        // only disappear when it was left empty.
        let dir_still_has_entries = std::fs::read_dir(&run_dir)
            .map(|mut entries| entries.next().is_some())
            .unwrap_or(false);
        assert!(
            !run_dir.exists() || dir_still_has_entries,
            "a shared run directory must never be removed while it still holds sockets: {}",
            run_dir.display()
        );
    }

    #[test]
    fn socket_file_name_is_short_stable_and_hex() {
        let first = sidecar_event_socket_file_name("abcdef0123456789abcdef0123456789").unwrap();
        let second = sidecar_event_socket_file_name("abcdef0123456789abcdef0123456789").unwrap();
        assert_eq!(first, second, "socket names must be deterministic");
        assert_eq!(first.len(), SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES);
        assert!(first.starts_with("cu-") && first.ends_with(".sock"));
        let tag = &first[3..first.len() - 5];
        assert_eq!(tag.len(), SIDECAR_EVENT_TAG_HEX);
        assert!(tag.bytes().all(|byte| byte.is_ascii_hexdigit()));

        let other = sidecar_event_socket_file_name("other-instance").unwrap();
        assert_ne!(first, other);
        assert_eq!(other.len(), SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES);
    }

    #[test]
    fn instance_validation_still_rejects_unsafe_ids() {
        for instance in ["", ".", "..", "../escape", "a/b", "a\\b", "a..b"] {
            assert!(
                sidecar_event_socket_path("/tmp", instance).is_err(),
                "{instance:?} must be rejected"
            );
        }
    }

    /// A bind-level failure must keep its underlying cause in the error text.
    #[test]
    fn bind_failure_keeps_the_underlying_reason() {
        let run_dir = std::env::temp_dir().join(format!(
            "cua-bind-failure-{}-{}",
            std::process::id(),
            SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES
        ));
        let _ = std::fs::remove_dir_all(&run_dir);
        std::fs::create_dir_all(&run_dir).expect("create run dir");
        let socket_path = sidecar_event_socket_path(&run_dir, "bind-failure").unwrap();
        // Occupy the socket path with a plain directory: the pre-bind check
        // refuses it and must say why, naming the path.
        std::fs::create_dir(&socket_path).expect("occupy socket path");
        let error =
            prepare_socket_path(&socket_path, &run_dir).expect_err("a directory must be refused");
        let message = error.to_string();
        assert!(
            message.contains("refusing to remove"),
            "message must carry the underlying reason: {message}"
        );
        assert!(
            message.contains(&socket_path.display().to_string()),
            "message must name the socket path: {message}"
        );
        assert!(
            !message.contains("Computer Use sidecar is unavailable"),
            "the low-level error must not be flattened: {message}"
        );
        let _ = std::fs::remove_dir_all(&run_dir);
    }

    #[test]
    fn owned_socket_cleanup_only_touches_our_short_directory() {
        let run_dir = std::env::temp_dir().join(format!(
            "cua-cleanup-{}-{}",
            std::process::id(),
            SIDECAR_EVENT_SOCKET_FILE_NAME_BYTES
        ));
        let _ = std::fs::remove_dir_all(&run_dir);
        std::fs::create_dir_all(&run_dir).expect("create run dir");
        std::fs::write(run_dir.join("keep-me"), b"x").expect("write sentinel");
        remove_empty_owned_run_dir(Some(&run_dir));
        assert!(
            run_dir.exists(),
            "a directory that is not ours must never be removed"
        );
        let _ = std::fs::remove_dir_all(&run_dir);
    }
}
