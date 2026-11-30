use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use agi_computer_use::sidecar::{SidecarEventHandle, SidecarEventHost, SidecarEventSocketConfig};
use agi_computer_use::sidecar_events::{
    bounded_channel, sidecar_event_socket_path, SidecarEventConfig, SidecarEventKind,
    SidecarEventOutcome, SidecarEventPeerVerifier, SidecarEventReceiver, SidecarEventRuntime,
};
use agi_computer_use::{CuaError, SidecarEventMailbox, SidecarEventMessage};
use tokio::runtime::Handle;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::computer_use_peer::ComputerUseSidecarEventVerifier;

pub(crate) const SIDECAR_EVENT_IDLE_TIMEOUT: Duration = Duration::from_secs(10 * 60);
const EVENT_CHANNEL_CAPACITY: usize = 64;

fn native_progress_request_id(event_id: &str) -> Option<u64> {
    let rest = event_id.strip_prefix("cua-progress:")?;
    let (rest, sequence) = rest.rsplit_once(':')?;
    if sequence.parse::<u64>().is_err() {
        return None;
    }
    let (request_id, phase) = rest.rsplit_once(':')?;
    if !matches!(phase, "begin" | "end") || !request_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    request_id.parse().ok()
}

fn native_frame_request_id(event_id: &str) -> Option<u64> {
    let rest = event_id.strip_prefix("cua-frame:")?;
    let (request_id, sequence) = rest.rsplit_once(':')?;
    if sequence.parse::<u64>().is_err() {
        return None;
    }
    if !request_id.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    request_id.parse().ok()
}

#[derive(Default)]
struct EventBindings {
    by_native_request: HashMap<u64, String>,
}

impl EventBindings {
    fn bind(&mut self, stdio_request_id: u64, bridge_request_id: &str) {
        self.by_native_request
            .insert(stdio_request_id, bridge_request_id.to_string());
    }

    fn clear(&mut self, stdio_request_id: u64) {
        self.by_native_request.remove(&stdio_request_id);
    }

    fn bridge_request_for_event(&self, event_id: &str) -> Option<String> {
        let native_request_id =
            native_progress_request_id(event_id).or_else(|| native_frame_request_id(event_id))?;
        self.by_native_request.get(&native_request_id).cloned()
    }
}

pub(crate) struct ComputerUseEventHost {
    tokio: Handle,
    verifier: Arc<dyn SidecarEventPeerVerifier>,
    expected_executable: PathBuf,
    mailbox: OnceLock<SidecarEventMailbox>,
}

impl ComputerUseEventHost {
    pub(crate) fn new(expected_cua_mcp: impl Into<PathBuf>) -> Result<Self, String> {
        let tokio = Handle::try_current().map_err(|error| error.to_string())?;
        let verifier = ComputerUseSidecarEventVerifier::new(expected_cua_mcp.into())
            .map_err(|error| error.to_string())?;
        let expected_executable = verifier.expected_executable().to_path_buf();
        Ok(Self {
            tokio,
            verifier: Arc::new(verifier),
            expected_executable,
            mailbox: OnceLock::new(),
        })
    }

    pub(crate) fn install_mailbox(&self, mailbox: SidecarEventMailbox) -> Result<(), String> {
        self.mailbox
            .set(mailbox)
            .map_err(|_| "computer use event mailbox is already installed".to_string())
    }

    pub(crate) fn socket_config(
        host: Arc<Self>,
        instance_id: String,
        socket_path: PathBuf,
    ) -> SidecarEventSocketConfig {
        SidecarEventSocketConfig {
            socket_path,
            instance_id,
            host,
        }
    }

    #[cfg(test)]
    fn new_for_test(tokio: Handle, verifier: Arc<dyn SidecarEventPeerVerifier>) -> Self {
        Self {
            tokio,
            verifier,
            expected_executable: PathBuf::from("/tmp/test-cua-mcp"),
            mailbox: OnceLock::new(),
        }
    }
}

impl SidecarEventHost for ComputerUseEventHost {
    fn start(
        &self,
        pid: u32,
        socket_path: &Path,
        instance_id: &str,
    ) -> Result<Box<dyn SidecarEventHandle>, CuaError> {
        let mailbox = self.mailbox.get().cloned().ok_or_else(|| {
            CuaError::sidecar_unavailable("computer use event mailbox is not installed")
        })?;
        let run_dir = socket_path.parent().ok_or_else(|| {
            CuaError::sidecar_unavailable("computer use event socket has no parent")
        })?;
        let expected_socket = sidecar_event_socket_path(run_dir, instance_id).map_err(|error| {
            CuaError::sidecar_unavailable(format!("invalid sidecar event socket: {error}"))
        })?;
        if expected_socket != socket_path {
            return Err(CuaError::protocol_mismatch(
                "sidecar event socket path does not match its run directory",
            ));
        }

        let (sink, receiver) = bounded_channel(EVENT_CHANNEL_CAPACITY).map_err(|error| {
            CuaError::sidecar_unavailable(format!("cannot create sidecar event channel: {error}"))
        })?;
        let mut config = SidecarEventConfig::new(run_dir, instance_id, pid);
        config.verifier = self.verifier.clone();
        config.idle_timeout = SIDECAR_EVENT_IDLE_TIMEOUT;
        let runtime = self
            .tokio
            .block_on(SidecarEventRuntime::start(config, sink))
            .map_err(|error| {
                CuaError::sidecar_unavailable(format!(
                    "cannot start computer use event socket for {}: {error}",
                    self.expected_executable.display()
                ))
            })?;

        let bindings = Arc::new(Mutex::new(EventBindings::default()));
        let failure = Arc::new(Mutex::new(None));
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let runtime_task = self.tokio.spawn(wait_for_event_runtime(
            runtime,
            failure.clone(),
            shutdown_rx.clone(),
        ));
        let forwarding_task = self.tokio.spawn(forward_events(
            receiver,
            mailbox,
            bindings.clone(),
            failure.clone(),
            shutdown_rx,
        ));

        Ok(Box::new(ComputerUseEventHandle {
            bindings,
            failure,
            shutdown_tx,
            runtime_task: Some(runtime_task),
            forwarding_task: Some(forwarding_task),
        }))
    }
}

async fn wait_for_event_runtime(
    runtime: SidecarEventRuntime,
    failure: Arc<Mutex<Option<CuaError>>>,
    mut shutdown: watch::Receiver<bool>,
) {
    tokio::select! {
        _ = shutdown.changed() => {}
        result = runtime.wait() => {
            match result {
                Ok(SidecarEventOutcome::Shutdown) => {}
                Ok(outcome) => set_event_failure(
                    &failure,
                    CuaError::sidecar_unavailable(format!(
                        "sidecar event runtime stopped: {outcome:?}"
                    )),
                ),
                Err(error) => set_event_failure(
                    &failure,
                    CuaError::sidecar_unavailable(format!(
                        "sidecar event runtime failed: {error}"
                    )),
                ),
            }
        }
    }
}

async fn forward_events(
    mut receiver: SidecarEventReceiver,
    mailbox: SidecarEventMailbox,
    bindings: Arc<Mutex<EventBindings>>,
    failure: Arc<Mutex<Option<CuaError>>>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        let event = tokio::select! {
            _ = shutdown.changed() => return,
            event = receiver.recv() => event,
        };
        let Some(event) = event else {
            set_event_failure(
                &failure,
                CuaError::sidecar_unavailable("sidecar event channel closed"),
            );
            return;
        };
        if !matches!(
            event.event,
            SidecarEventKind::ToolProgress { .. } | SidecarEventKind::Frame { .. }
        ) {
            continue;
        }
        let bridge_request_id = bindings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bridge_request_for_event(&event.event_id);
        let Some(request_id) = bridge_request_id else {
            continue;
        };
        if let Err(error) = mailbox
            .send(SidecarEventMessage { request_id, event })
            .await
        {
            set_event_failure(&failure, error);
            return;
        }
    }
}

fn set_event_failure(failure: &Mutex<Option<CuaError>>, error: CuaError) {
    let mut failure = failure
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if failure.is_none() {
        *failure = Some(error);
    }
}

struct ComputerUseEventHandle {
    bindings: Arc<Mutex<EventBindings>>,
    failure: Arc<Mutex<Option<CuaError>>>,
    shutdown_tx: watch::Sender<bool>,
    runtime_task: Option<JoinHandle<()>>,
    forwarding_task: Option<JoinHandle<()>>,
}

impl SidecarEventHandle for ComputerUseEventHandle {
    fn bind_request(
        &mut self,
        stdio_request_id: u64,
        bridge_request_id: &str,
    ) -> Result<(), CuaError> {
        if bridge_request_id.trim().is_empty() {
            return Err(CuaError::protocol_mismatch(
                "bridge request id must not be empty",
            ));
        }
        self.bindings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .bind(stdio_request_id, bridge_request_id);
        Ok(())
    }

    fn clear_request(&mut self, stdio_request_id: u64) {
        self.bindings
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear(stdio_request_id);
    }

    fn poll_failure(&mut self) -> Result<(), CuaError> {
        let error = self
            .failure
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match error {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn shutdown(&mut self) {
        let _ = self.shutdown_tx.send(true);
        if let Some(task) = self.runtime_task.take() {
            task.abort();
        }
        if let Some(task) = self.forwarding_task.take() {
            task.abort();
        }
    }
}

impl Drop for ComputerUseEventHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agi_computer_use::sidecar_events::{SidecarEventPeer, SidecarEventPeerVerifier};
    use agi_computer_use::{BrokerActor, BrokerRuntime, ControlState, FakeSidecarClient};
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::time::timeout;

    struct AllowAnyEventPeer;

    impl SidecarEventPeerVerifier for AllowAnyEventPeer {
        fn verify(
            &self,
            _peer: &SidecarEventPeer<'_>,
        ) -> Result<(), agi_computer_use::sidecar_events::SidecarEventError> {
            Ok(())
        }
    }

    fn event_test_dir() -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!(
            "/tmp/agi-core-event-{}-{sequence}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn native_progress_request_id_uses_the_exact_swift_encoding() {
        assert_eq!(
            native_progress_request_id("cua-progress:42:begin:0"),
            Some(42)
        );
        assert_eq!(
            native_progress_request_id("cua-progress:42:end:7"),
            Some(42)
        );
        assert_eq!(
            native_progress_request_id("cua-progress:\"42\":begin:0"),
            None
        );
        assert_eq!(native_progress_request_id("progress:42:begin:0"), None);
        assert_eq!(native_progress_request_id("cua-progress:42:other:0"), None);
        assert_eq!(native_progress_request_id("cua-progress:42:begin"), None);
    }

    #[test]
    fn cleared_or_unbound_request_ids_cannot_forward_later_events() {
        let mut bindings = EventBindings::default();
        bindings.bind(7, "bridge-request-7");
        assert_eq!(
            bindings
                .bridge_request_for_event("cua-progress:7:begin:0")
                .as_deref(),
            Some("bridge-request-7")
        );
        assert_eq!(
            bindings.bridge_request_for_event("cua-progress:8:begin:0"),
            None
        );
        bindings.clear(7);
        assert_eq!(
            bindings.bridge_request_for_event("cua-progress:7:end:1"),
            None
        );
    }

    #[test]
    fn frame_event_ids_use_the_same_bound_stdio_request() {
        let mut bindings = EventBindings::default();
        bindings.bind(7, "bridge-request-7");
        assert_eq!(
            bindings
                .bridge_request_for_event("cua-frame:7:3")
                .as_deref(),
            Some("bridge-request-7")
        );
        assert_eq!(bindings.bridge_request_for_event("cua-frame:8:0"), None);
    }

    #[test]
    fn idle_timeout_does_not_expire_before_the_broker() {
        assert!(SIDECAR_EVENT_IDLE_TIMEOUT >= Duration::from_secs(10 * 60));
    }

    #[tokio::test]
    async fn event_host_refuses_to_start_without_the_broker_mailbox() {
        let host =
            ComputerUseEventHost::new_for_test(Handle::current(), Arc::new(AllowAnyEventPeer));
        let instance_id = "uninstalled-mailbox".to_string();
        let run_dir = event_test_dir();
        let socket_path = sidecar_event_socket_path(&run_dir, &instance_id).unwrap();
        let error = match host.start(std::process::id(), &socket_path, &instance_id) {
            Ok(_) => panic!("event host started without a broker mailbox"),
            Err(error) => error,
        };
        assert_eq!(
            error.code,
            agi_computer_use::CuaErrorCode::SidecarUnavailable
        );
        assert!(!socket_path.exists());
        let _ = std::fs::remove_dir_all(run_dir);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[ignore = "requires local Unix socket permission; Codex sandbox denies UDS bind"]
    async fn event_host_starts_binds_revokes_and_clears_the_socket() {
        let broker = BrokerRuntime::start(BrokerActor::new(
            ControlState::Ready,
            FakeSidecarClient::default(),
        ));
        let host = Arc::new(ComputerUseEventHost::new_for_test(
            Handle::current(),
            Arc::new(AllowAnyEventPeer),
        ));
        host.install_mailbox(broker.handle().sidecar_event_mailbox())
            .unwrap();
        let instance_id = "synthetic-events".to_string();
        let run_dir = event_test_dir();
        let socket_path = sidecar_event_socket_path(&run_dir, &instance_id).unwrap();
        let start_host = Arc::clone(&host);
        let start_socket = socket_path.clone();
        let start_instance = instance_id.clone();
        let pid = std::process::id();
        let mut handle = tokio::task::spawn_blocking(move || {
            start_host.start(pid, &start_socket, &start_instance)
        })
        .await
        .unwrap()
        .unwrap();
        assert!(socket_path.exists());
        handle.bind_request(1, "bridge-request").unwrap();
        handle.clear_request(1);
        handle.poll_failure().unwrap();

        handle.shutdown();
        timeout(Duration::from_secs(2), async {
            while socket_path.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("event socket cleanup timed out");
        broker.shutdown().await.unwrap();
        let _ = std::fs::remove_dir_all(run_dir);
    }
}
