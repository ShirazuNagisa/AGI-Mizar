use std::collections::HashSet;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::broker::{ActionTarget, SidecarCancelToken, SidecarClient};
use crate::error::{CuaError, CuaErrorCode};
use crate::tools::ACTION_TOOL_NAMES;

pub const MCP_PROTOCOL_VERSION: &str = "2025-03-26";
pub const SIDECAR_SERVER_NAME: &str = "cua-kernel";
/// Additive capability the kernel advertises only when broker-mode
/// `get_app_state` can return pixels bound to the approved window. It is not
/// part of the frozen required capability set; absence keeps screenshot
/// requests fail-closed in the broker.
pub const SCREENSHOT_EVIDENCE_CAPABILITY: &str = "screenshot-evidence";
pub const MAX_STDOUT_LINE_BYTES: usize = 4 * 1024 * 1024;
/// Maximum newline-delimited JSON-RPC message size, including the newline.
pub const MAX_MCP_MESSAGE_BYTES: usize = 4 * 1024 * 1024;
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
pub const DEFAULT_CLEANUP_TIMEOUT: Duration = Duration::from_secs(2);

const STDOUT_QUEUE_DEPTH: usize = 8;
const CANCEL_POLL_INTERVAL: Duration = Duration::from_millis(25);
const MAX_BUNDLE_ID_BYTES: usize = 255;
const MAX_SNAPSHOT_ID_BYTES: usize = 256;
/// Keep the last chunk of the sidecar's stderr in memory so a failed
/// initialization can explain itself. Never written to disk or stdout.
const STDERR_TAIL_BYTES: usize = 8 * 1024;
/// Upper bound on what we read from stderr before the drain thread is up.
const STDERR_BURST_BYTES: usize = 64 * 1024;

/// Bounded in-memory tail of the sidecar's stderr.
#[derive(Clone, Default)]
struct StderrTail {
    shared: Arc<Mutex<Vec<u8>>>,
}

impl StderrTail {
    fn push(&self, chunk: &[u8]) {
        let Ok(mut buffer) = self.shared.lock() else {
            return;
        };
        buffer.extend_from_slice(chunk);
        let excess = buffer.len().saturating_sub(2 * STDERR_TAIL_BYTES);
        if excess > 0 {
            buffer.drain(..excess);
        }
    }

    fn snapshot(&self) -> String {
        let Ok(buffer) = self.shared.lock() else {
            return String::new();
        };
        let start = buffer.len().saturating_sub(STDERR_TAIL_BYTES);
        String::from_utf8_lossy(&buffer[start..]).trim().to_string()
    }
}

/// Read whatever the child already wrote to stderr without blocking forever.
fn drain_child_stderr_tail(mut stderr: ChildStderr) -> StderrTail {
    let tail = StderrTail::default();
    let mut buffer = vec![0u8; 4096];
    let mut total = 0usize;
    while total < STDERR_BURST_BYTES {
        match stderr.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => {
                total += read;
                tail.push(&buffer[..read]);
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    tail
}

pub trait SidecarEventHost: Send + Sync {
    fn start(
        &self,
        pid: u32,
        socket_path: &Path,
        instance_id: &str,
    ) -> Result<Box<dyn SidecarEventHandle>, CuaError>;
}

pub trait SidecarEventHandle: Send {
    fn bind_request(
        &mut self,
        stdio_request_id: u64,
        event_correlation_id: &str,
    ) -> Result<(), CuaError>;
    fn clear_request(&mut self, stdio_request_id: u64);
    fn poll_failure(&mut self) -> Result<(), CuaError>;
    fn shutdown(&mut self);
}

#[derive(Clone)]
pub struct SidecarEventSocketConfig {
    pub socket_path: PathBuf,
    pub instance_id: String,
    pub host: Arc<dyn SidecarEventHost>,
}

pub struct StdioSidecar {
    path: PathBuf,
    session: Option<Session>,
    request_timeout: Duration,
    cleanup_timeout: Duration,
    cancellation_enabled: bool,
    event_socket: Option<SidecarEventSocketConfig>,
}

impl StdioSidecar {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_timeouts_and_cancellation(
            path,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_CLEANUP_TIMEOUT,
            true,
        )
    }

    /// Opt in to the SIGUSR1 cancellation contract and `cua_stop` ack.
    pub fn new_cancellable(path: impl Into<PathBuf>) -> Self {
        Self::with_timeouts_and_cancellation(
            path,
            DEFAULT_REQUEST_TIMEOUT,
            DEFAULT_CLEANUP_TIMEOUT,
            true,
        )
    }

    pub fn with_timeouts(
        path: impl Into<PathBuf>,
        request_timeout: Duration,
        cleanup_timeout: Duration,
    ) -> Self {
        Self::with_timeouts_and_cancellation(path, request_timeout, cleanup_timeout, true)
    }

    pub fn with_timeouts_cancellable(
        path: impl Into<PathBuf>,
        request_timeout: Duration,
        cleanup_timeout: Duration,
    ) -> Self {
        Self::with_timeouts_and_cancellation(path, request_timeout, cleanup_timeout, true)
    }

    fn with_timeouts_and_cancellation(
        path: impl Into<PathBuf>,
        request_timeout: Duration,
        cleanup_timeout: Duration,
        cancellation_enabled: bool,
    ) -> Self {
        Self {
            path: path.into(),
            session: None,
            request_timeout,
            cleanup_timeout,
            cancellation_enabled,
            event_socket: None,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn with_event_socket(mut self, config: SidecarEventSocketConfig) -> Self {
        self.event_socket = Some(config);
        self
    }

    /// Invoke a tool with an explicit request correlation value for its stream.
    pub fn call_tool_for_request(
        &mut self,
        request_id: &str,
        tool: &str,
        arguments: &Value,
    ) -> Result<Value, CuaError> {
        validate_bridge_request_id(request_id)?;
        self.activate()?;
        self.ensure_event_healthy()?;
        let result = self
            .session
            .as_mut()
            .expect("activated session")
            .call_tool_for_request(request_id, tool, arguments, self.request_timeout);
        self.finish_attempt(result)
    }

    /// Explicit cancellation-aware request correlation API.
    pub fn call_tool_cancellable_for_request(
        &mut self,
        event_correlation_id: &str,
        tool: &str,
        arguments: &Value,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, CuaError> {
        if !self.cancellation_enabled {
            return Err(CuaError::sidecar_unavailable(
                "sidecar adapter does not support bounded cancellation",
            ));
        }
        validate_bridge_request_id(event_correlation_id)?;
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        self.activate()?;
        self.ensure_event_healthy()?;
        let result = self
            .session
            .as_mut()
            .expect("activated session")
            .call_tool_cancellable_for_request(
                event_correlation_id,
                tool,
                arguments,
                self.request_timeout,
                self.cleanup_timeout,
                cancel,
            );
        self.finish_attempt(result)
    }

    fn activate(&mut self) -> Result<(), CuaError> {
        if self.session.is_some() {
            return Ok(());
        }

        let session = Session::spawn_initialized(
            &self.path,
            self.request_timeout,
            self.event_socket.as_ref(),
        )
        .map_err(|error| error.error)?;
        self.session = Some(session);
        Ok(())
    }

    fn ensure_event_healthy(&mut self) -> Result<(), CuaError> {
        let failure = self
            .session
            .as_mut()
            .and_then(|session| session.poll_event_failure().err());
        if let Some(error) = failure {
            self.clear_session();
            return Err(CuaError::new(
                CuaErrorCode::SidecarUnavailable,
                format!(
                    "Computer Use event socket is unavailable: {}",
                    error.message
                ),
            ));
        }
        Ok(())
    }

    fn call_tool_inner(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
        self.activate()?;
        self.ensure_event_healthy()?;
        let result = self.session.as_mut().expect("activated session").call_tool(
            tool,
            arguments,
            self.request_timeout,
            None,
        );

        self.finish_attempt(result)
    }

    fn call_tool_cancellable_inner(
        &mut self,
        tool: &str,
        arguments: &Value,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, CuaError> {
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }
        self.activate()?;
        self.ensure_event_healthy()?;
        if cancel.is_cancelled() {
            return Err(cancelled_error());
        }

        let result = self
            .session
            .as_mut()
            .expect("activated session")
            .call_tool_cancellable(
                tool,
                arguments,
                self.request_timeout,
                self.cleanup_timeout,
                cancel,
            );

        self.finish_attempt(result)
    }

    fn finish_attempt(&mut self, result: Result<Value, AttemptError>) -> Result<Value, CuaError> {
        self.ensure_event_healthy()?;
        match result {
            Ok(result) => Ok(result),
            Err(error) => {
                let error = match self.session.as_ref() {
                    Some(session) => session.annotate(error),
                    None => error,
                };
                if error.clear_session {
                    self.clear_session();
                }
                Err(error.error)
            }
        }
    }

    fn clear_session(&mut self) {
        if let Some(session) = self.session.take() {
            session.terminate();
        }
    }
}

impl SidecarClient for StdioSidecar {
    fn call_tool(&mut self, tool: &str, arguments: &Value) -> Result<Value, CuaError> {
        self.call_tool_inner(tool, arguments)
    }

    fn call_tool_cancellable(
        &mut self,
        tool: &str,
        arguments: &Value,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, CuaError> {
        if !self.cancellation_enabled {
            return Err(CuaError::new(
                CuaErrorCode::SidecarUnavailable,
                "sidecar adapter does not support bounded cancellation",
            ));
        }
        if self.event_socket.is_some() {
            return self.call_tool_cancellable_for_request(
                cancel.event_correlation_id(),
                tool,
                arguments,
                cancel,
            );
        }
        self.call_tool_cancellable_inner(tool, arguments, cancel)
    }

    fn cancellation_safe(&self) -> bool {
        self.cancellation_enabled
    }

    fn supports_screenshot_evidence(&mut self) -> bool {
        // Capability negotiation happens in the guarded `initialize` handshake.
        // The broker asks before dispatching a screenshot request, so bring the
        // sidecar up lazily here; any activation failure stays fail-closed.
        if self.session.is_none() && self.activate().is_err() {
            return false;
        }
        self.session
            .as_ref()
            .is_some_and(|session| session.screenshot_evidence)
    }

    fn release_control(&mut self) -> Result<(), CuaError> {
        self.ensure_event_healthy()?;
        let Some(session) = self.session.as_mut() else {
            return Ok(());
        };
        session.release_retained_event_request();
        if session.control_released {
            return Ok(());
        }

        let result = session.call_tool("cua_stop", &json!({}), self.cleanup_timeout, None);
        self.ensure_event_healthy()?;
        match result {
            Ok(_) => Ok(()),
            Err(error) => {
                if error.clear_session {
                    self.clear_session();
                }
                Err(error.error)
            }
        }
    }

    fn stop(&mut self) -> Result<(), CuaError> {
        if let Some(mut session) = self.session.take() {
            let released = session.poll_event_failure().and_then(|()| {
                if session.control_released {
                    return Ok(());
                }
                session
                    .call_tool("cua_stop", &json!({}), self.cleanup_timeout, None)
                    .map(|_| ())
                    .map_err(|error| error.error)
            });
            let event_status = session.poll_event_failure();
            session.terminate();
            released.and(event_status)?;
        }
        Ok(())
    }

    fn validate_target(&mut self, target: &ActionTarget) -> Result<(), CuaError> {
        validate_target_shape(target)
    }
}

impl Drop for StdioSidecar {
    fn drop(&mut self) {
        self.clear_session();
    }
}

struct Session {
    child: Child,
    writer_tx: SyncSender<WriterCommand>,
    writer_thread: Option<JoinHandle<()>>,
    stdout_rx: Receiver<StdoutEvent>,
    stdout_thread: Option<JoinHandle<()>>,
    stderr_thread: Option<JoinHandle<()>>,
    stderr_tail: StderrTail,
    next_request_id: u64,
    control_released: bool,
    retained_event_request: Option<u64>,
    /// Negotiated during `initialize`; false unless the kernel explicitly
    /// advertised `screenshot-evidence`.
    screenshot_evidence: bool,
    event_handle: Option<Box<dyn SidecarEventHandle>>,
}

impl Session {
    fn spawn_initialized(
        path: &Path,
        timeout: Duration,
        event_socket: Option<&SidecarEventSocketConfig>,
    ) -> Result<Self, AttemptError> {
        let mut session = Self::spawn(path, event_socket)?;
        match session.handshake(timeout) {
            Ok(screenshot_evidence) => {
                session.screenshot_evidence = screenshot_evidence;
                Ok(session)
            }
            Err(error) => {
                session.terminate();
                Err(error)
            }
        }
    }

    fn spawn(
        path: &Path,
        event_socket: Option<&SidecarEventSocketConfig>,
    ) -> Result<Self, AttemptError> {
        let mut command = Command::new(path);
        command.arg("--broker");
        if let Some(config) = event_socket {
            command
                .arg("--event-socket")
                .arg(&config.socket_path)
                .arg("--event-instance")
                .arg(&config.instance_id);
        }
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| {
                AttemptError::unavailable_with_reason(format!("cannot spawn sidecar: {error}"))
            })?;

        let Some(stdin) = child.stdin.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AttemptError::unavailable_with_reason(
                "sidecar stdin is not piped",
            ));
        };
        let Some(stdout) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AttemptError::unavailable_with_reason(
                "sidecar stdout is not piped",
            ));
        };
        let Some(stderr) = child.stderr.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(AttemptError::unavailable_with_reason(
                "sidecar stderr is not piped",
            ));
        };

        let mut event_handle = if let Some(config) = event_socket {
            match config
                .host
                .start(child.id(), &config.socket_path, &config.instance_id)
            {
                Ok(handle) => Some(handle),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    // The child never reached its drain thread, so read the
                    // remaining stderr here and fold it into the report.
                    let tail = drain_child_stderr_tail(stderr);
                    return Err(AttemptError::unavailable_with_parts(
                        format!(
                            "event socket {} failed to start: {}",
                            config.socket_path.display(),
                            error.message
                        ),
                        tail.snapshot(),
                    ));
                }
            }
        } else {
            None
        };

        let (writer_tx, writer_rx) = mpsc::sync_channel(1);
        let writer_thread = match thread::Builder::new()
            .name("cua-sidecar-stdin".to_string())
            .spawn(move || stdin_writer_loop(stdin, writer_rx))
        {
            Ok(handle) => handle,
            Err(error) => {
                shutdown_event_handle(&mut event_handle);
                let _ = child.kill();
                let _ = child.wait();
                let tail = drain_child_stderr_tail(stderr);
                return Err(AttemptError::unavailable_with_parts(
                    format!("cannot start the sidecar stdin thread: {error}"),
                    tail.snapshot(),
                ));
            }
        };
        let (stdout_tx, stdout_rx) = mpsc::sync_channel(STDOUT_QUEUE_DEPTH);
        let stdout_thread = match thread::Builder::new()
            .name("cua-sidecar-stdout".to_string())
            .spawn(move || stdout_reader_loop(stdout, stdout_tx))
        {
            Ok(handle) => handle,
            Err(error) => {
                shutdown_event_handle(&mut event_handle);
                let _ = child.kill();
                let _ = child.wait();
                drop(writer_tx);
                let _ = writer_thread.join();
                let tail = drain_child_stderr_tail(stderr);
                return Err(AttemptError::unavailable_with_parts(
                    format!("cannot start the sidecar stdout thread: {error}"),
                    tail.snapshot(),
                ));
            }
        };
        let stderr_tail = StderrTail::default();
        let drain_tail = stderr_tail.clone();
        let stderr_thread = match thread::Builder::new()
            .name("cua-sidecar-stderr".to_string())
            .spawn(move || stderr_drain_loop(stderr, drain_tail))
        {
            Ok(handle) => handle,
            Err(error) => {
                drop(stdout_rx);
                shutdown_event_handle(&mut event_handle);
                let _ = child.kill();
                let _ = child.wait();
                drop(writer_tx);
                let _ = writer_thread.join();
                let _ = stdout_thread.join();
                return Err(AttemptError::unavailable_with_reason(format!(
                    "cannot start the sidecar stderr thread: {error}"
                )));
            }
        };

        Ok(Self {
            child,
            writer_tx,
            writer_thread: Some(writer_thread),
            stdout_rx,
            stdout_thread: Some(stdout_thread),
            stderr_thread: Some(stderr_thread),
            stderr_tail,
            next_request_id: 1,
            control_released: false,
            retained_event_request: None,
            screenshot_evidence: false,
            event_handle,
        })
    }

    /// Attach the retained stderr tail to a generic availability failure.
    fn annotate(&self, error: AttemptError) -> AttemptError {
        if error.error.code != CuaErrorCode::SidecarUnavailable
            || error.error.message.contains("sidecar stderr:")
        {
            return error;
        }
        let tail = self.stderr_tail.snapshot();
        if tail.is_empty() {
            return error;
        }
        AttemptError {
            error: CuaError::new(
                error.error.code,
                format!("{} (sidecar stderr: {tail})", error.error.message),
            ),
            clear_session: error.clear_session,
        }
    }

    fn handshake(&mut self, timeout: Duration) -> Result<bool, AttemptError> {
        let params = json!({
            "protocolVersion": MCP_PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {
                "name": "agi-computer-use",
                "version": env!("CARGO_PKG_VERSION")
            },
            "_meta": {
                "protocolFingerprint": crate::contract::PROTOCOL_FINGERPRINT,
                "capabilities": crate::contract::SIDECAR_CAPABILITIES
            }
        });
        let initialize = self.request("initialize", params, timeout, None)?;
        let screenshot_evidence = validate_initialize_result(&initialize)?;

        self.notification("notifications/initialized", timeout, None)?;
        let tools = self.request("tools/list", json!({}), timeout, None)?;
        validate_tools_list_result(&tools)?;
        Ok(screenshot_evidence)
    }

    fn call_tool(
        &mut self,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
        cancel: Option<&SidecarCancelToken>,
    ) -> Result<Value, AttemptError> {
        let id = self.allocate_request_id();
        self.call_tool_with_id(id, tool, arguments, timeout, cancel)
    }

    fn call_tool_with_id(
        &mut self,
        id: u64,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
        cancel: Option<&SidecarCancelToken>,
    ) -> Result<Value, AttemptError> {
        if tool != "cua_stop" {
            self.control_released = false;
        }
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments
            }
        });
        self.write_message(&request, timeout, cancel)?;
        let result = self.wait_for_result(id, timeout, cancel)?;
        let result = interpret_tool_result(result)?;
        if tool == "cua_stop" {
            self.control_released = true;
        }
        Ok(result)
    }

    fn call_tool_for_request(
        &mut self,
        bridge_request_id: &str,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<Value, AttemptError> {
        let id = self.allocate_request_id();
        let bound = self
            .bind_event_request(id, bridge_request_id)
            .map_err(|error| {
                AttemptError::unavailable_with_reason(format!(
                    "cannot bind the sidecar event request: {}",
                    error.message
                ))
            })?;
        let result = self.call_tool_with_id(id, tool, arguments, timeout, None);
        if bound {
            self.retain_event_request(id);
        }
        result
    }

    fn call_tool_cancellable_for_request(
        &mut self,
        event_correlation_id: &str,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
        cleanup_timeout: Duration,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, AttemptError> {
        if cancel.is_cancelled() {
            return Err(AttemptError::cancelled_keep_session());
        }
        let id = self.allocate_request_id();
        let bound = self
            .bind_event_request(id, event_correlation_id)
            .map_err(|error| {
                AttemptError::unavailable_with_reason(format!(
                    "cannot bind the sidecar event request: {}",
                    error.message
                ))
            })?;
        let result = self.call_tool_cancellable_with_id(
            id,
            tool,
            arguments,
            timeout,
            cleanup_timeout,
            cancel,
        );
        if bound {
            self.retain_event_request(id);
        }
        result
    }

    fn call_tool_cancellable(
        &mut self,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
        cleanup_timeout: Duration,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, AttemptError> {
        if cancel.is_cancelled() {
            return Err(AttemptError::cancelled_keep_session());
        }

        let id = self.allocate_request_id();
        self.call_tool_cancellable_with_id(id, tool, arguments, timeout, cleanup_timeout, cancel)
    }

    fn call_tool_cancellable_with_id(
        &mut self,
        id: u64,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
        cleanup_timeout: Duration,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, AttemptError> {
        if cancel.is_cancelled() {
            return Err(AttemptError::cancelled_keep_session());
        }
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": arguments
            }
        });
        self.control_released = false;
        self.write_message(&request, timeout, None)?;
        let result = match self.wait_for_cancellable_tool_result(id, timeout, cancel) {
            Ok(result) => result,
            Err(_) if cancel.is_cancelled() => {
                return Err(self.stop_after_cancellation(cleanup_timeout));
            }
            Err(error) => return Err(error),
        };

        if cancel.is_cancelled() {
            return Err(self.stop_after_cancellation(cleanup_timeout));
        }

        interpret_tool_result(result)
    }

    fn stop_after_cancellation(&mut self, cleanup_timeout: Duration) -> AttemptError {
        match self.call_tool("cua_stop", &json!({}), cleanup_timeout, None) {
            Ok(_) => AttemptError::cancelled_released(),
            Err(error) => error.into_cancellation_cleanup_failure(),
        }
    }

    fn allocate_request_id(&mut self) -> u64 {
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        id
    }

    fn bind_event_request(
        &mut self,
        stdio_request_id: u64,
        event_correlation_id: &str,
    ) -> Result<bool, CuaError> {
        if let Some(handle) = self.event_handle.as_mut() {
            handle.bind_request(stdio_request_id, event_correlation_id)?;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    fn clear_event_request(&mut self, stdio_request_id: u64) {
        if let Some(handle) = self.event_handle.as_mut() {
            handle.clear_request(stdio_request_id);
        }
    }

    fn retain_event_request(&mut self, stdio_request_id: u64) {
        if let Some(previous) = self.retained_event_request {
            if previous != stdio_request_id {
                self.clear_event_request(previous);
            }
        }
        self.retained_event_request = Some(stdio_request_id);
    }

    fn release_retained_event_request(&mut self) {
        if let Some(stdio_request_id) = self.retained_event_request.take() {
            self.clear_event_request(stdio_request_id);
        }
    }

    fn wait_for_cancellable_tool_result(
        &mut self,
        expected_id: u64,
        timeout: Duration,
        cancel: &SidecarCancelToken,
    ) -> Result<Value, AttemptError> {
        let deadline = Instant::now() + timeout;
        let mut signalled = false;
        loop {
            if cancel.is_cancelled() && !signalled {
                self.signal_cancellation()?;
                signalled = true;
            }

            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(AttemptError::unavailable());
            };
            let wait = remaining.min(CANCEL_POLL_INTERVAL);

            match self.stdout_rx.recv_timeout(wait) {
                Ok(StdoutEvent::Line(line)) => {
                    if let Some(result) = response_for_id(&line, expected_id)? {
                        if cancel.is_cancelled() && !signalled {
                            self.signal_cancellation()?;
                        }
                        return Ok(result);
                    }
                }
                Ok(StdoutEvent::TooLong) => {
                    return Err(AttemptError::protocol_detail(
                        "Computer Use sidecar response exceeded the 4 MiB stdout line limit",
                    ));
                }
                Ok(StdoutEvent::PartialLine) => {
                    return Err(AttemptError::protocol_detail(
                        "Computer Use sidecar response ended without a newline",
                    ));
                }
                Ok(StdoutEvent::Eof | StdoutEvent::Io) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(AttemptError::unavailable());
                }
                Err(RecvTimeoutError::Timeout) => continue,
            }
        }
    }

    fn signal_cancellation(&self) -> Result<(), AttemptError> {
        #[cfg(unix)]
        {
            let pid = self.child.id() as libc::pid_t;
            let result = unsafe { libc::kill(pid, libc::SIGUSR1) };
            if result == 0 {
                return Ok(());
            }
        }
        Err(AttemptError::unavailable())
    }

    fn poll_event_failure(&mut self) -> Result<(), CuaError> {
        if let Some(handle) = self.event_handle.as_mut() {
            handle.poll_failure()?;
        }
        Ok(())
    }

    fn request(
        &mut self,
        method: &str,
        params: Value,
        timeout: Duration,
        cancel: Option<&SidecarCancelToken>,
    ) -> Result<Value, AttemptError> {
        if cancel.is_some_and(SidecarCancelToken::is_cancelled) {
            return Err(AttemptError::cancelled());
        }
        let id = self.next_request_id;
        self.next_request_id = self.next_request_id.wrapping_add(1);
        let request = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params
        });
        if cancel.is_some_and(SidecarCancelToken::is_cancelled) {
            return Err(AttemptError::cancelled());
        }
        self.write_message(&request, timeout, cancel)?;
        self.wait_for_result(id, timeout, cancel)
    }

    fn notification(
        &mut self,
        method: &str,
        timeout: Duration,
        cancel: Option<&SidecarCancelToken>,
    ) -> Result<(), AttemptError> {
        let notification = json!({
            "jsonrpc": "2.0",
            "method": method
        });
        self.write_message(&notification, timeout, cancel)
    }

    fn write_message(
        &mut self,
        message: &Value,
        timeout: Duration,
        cancel: Option<&SidecarCancelToken>,
    ) -> Result<(), AttemptError> {
        let mut bytes =
            serde_json::to_vec(message).map_err(|_| AttemptError::message_too_large())?;
        bytes.push(b'\n');
        if bytes.len() > MAX_MCP_MESSAGE_BYTES {
            return Err(AttemptError::message_too_large());
        }
        if cancel.is_some_and(SidecarCancelToken::is_cancelled) {
            return Err(AttemptError::cancelled());
        }

        let (ack_tx, ack_rx) = mpsc::sync_channel(1);
        self.writer_tx
            .try_send(WriterCommand { bytes, ack: ack_tx })
            .map_err(|_| AttemptError::unavailable())?;
        wait_for_write_ack(ack_rx, timeout, cancel)
    }

    fn wait_for_result(
        &mut self,
        expected_id: u64,
        timeout: Duration,
        cancel: Option<&SidecarCancelToken>,
    ) -> Result<Value, AttemptError> {
        let deadline = Instant::now() + timeout;
        loop {
            if cancel.is_some_and(SidecarCancelToken::is_cancelled) {
                return Err(AttemptError::cancelled());
            }

            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return Err(AttemptError::unavailable());
            };
            let wait = if cancel.is_some() {
                remaining.min(CANCEL_POLL_INTERVAL)
            } else {
                remaining
            };

            match self.stdout_rx.recv_timeout(wait) {
                Ok(StdoutEvent::Line(line)) => {
                    if let Some(result) = response_for_id(&line, expected_id)? {
                        if cancel.is_some_and(SidecarCancelToken::is_cancelled) {
                            return Err(AttemptError::cancelled());
                        }
                        return Ok(result);
                    }
                }
                Ok(StdoutEvent::TooLong) => {
                    return Err(AttemptError::protocol_detail(
                        "Computer Use sidecar response exceeded the 4 MiB stdout line limit",
                    ));
                }
                Ok(StdoutEvent::PartialLine) => {
                    return Err(AttemptError::protocol_detail(
                        "Computer Use sidecar response ended without a newline",
                    ));
                }
                Ok(StdoutEvent::Eof | StdoutEvent::Io) | Err(RecvTimeoutError::Disconnected) => {
                    return Err(AttemptError::unavailable());
                }
                Err(RecvTimeoutError::Timeout) => {
                    continue;
                }
            }
        }
    }

    fn terminate(mut self) {
        shutdown_event_handle(&mut self.event_handle);
        drop(self.writer_tx);
        let _ = self.child.kill();
        let _ = self.child.wait();
        drop(self.stdout_rx);
        if let Some(handle) = self.writer_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stdout_thread.take() {
            let _ = handle.join();
        }
        if let Some(handle) = self.stderr_thread.take() {
            let _ = handle.join();
        }
    }
}

struct AttemptError {
    error: CuaError,
    clear_session: bool,
}

impl AttemptError {
    fn unavailable() -> Self {
        Self {
            error: CuaError::new(
                CuaErrorCode::SidecarUnavailable,
                "Computer Use sidecar is unavailable",
            ),
            clear_session: true,
        }
    }

    /// Keep the stable `SIDECAR_UNAVAILABLE` code while carrying the real
    /// reason (socket path length, bind error, spawn error, ...).
    fn unavailable_with_reason(reason: impl AsRef<str>) -> Self {
        Self::unavailable_with_parts(reason, "")
    }

    fn unavailable_with_parts(reason: impl AsRef<str>, stderr_tail: impl AsRef<str>) -> Self {
        let reason = reason.as_ref().trim();
        let stderr_tail = stderr_tail.as_ref().trim();
        let message = match (reason.is_empty(), stderr_tail.is_empty()) {
            (true, true) => "Computer Use sidecar is unavailable".to_string(),
            (false, true) => format!("Computer Use sidecar is unavailable: {reason}"),
            (true, false) => {
                format!("Computer Use sidecar is unavailable (sidecar stderr: {stderr_tail})")
            }
            (false, false) => format!(
                "Computer Use sidecar is unavailable: {reason} (sidecar stderr: {stderr_tail})"
            ),
        };
        Self {
            error: CuaError::new(CuaErrorCode::SidecarUnavailable, message),
            clear_session: true,
        }
    }

    /// The sidecar answered with its own JSON-RPC error.
    ///
    /// It used to be folded into [`Self::protocol`], which turned every real
    /// refusal (`WINDOW_GONE`, a capture failure, a rejected argument) into
    /// "sidecar protocol mismatch" and cost more time than the bug it reported.
    fn rejected(error: &Value) -> Self {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .filter(|text| !text.trim().is_empty())
            .unwrap_or("sidecar rejected the call");
        let code = error
            .get("data")
            .and_then(|data| data.get("code"))
            .and_then(Value::as_str)
            .and_then(|code| {
                serde_json::from_value::<CuaErrorCode>(Value::String(code.to_string())).ok()
            })
            .unwrap_or(CuaErrorCode::ProtocolMismatch);
        Self {
            error: CuaError::new(code, message.to_string()),
            clear_session: true,
        }
    }

    fn protocol() -> Self {
        Self::protocol_detail("Computer Use sidecar protocol mismatch")
    }

    /// 同样归到 PROTOCOL_MISMATCH，但把**具体**原因写进消息：把"响应超长/半行/形状不对"
    /// 全都折叠成一句话时，排查要花掉几个小时。
    fn protocol_detail(detail: &str) -> Self {
        Self {
            error: CuaError::new(CuaErrorCode::ProtocolMismatch, detail),
            clear_session: true,
        }
    }

    fn cancelled() -> Self {
        Self {
            error: cancelled_error(),
            clear_session: true,
        }
    }

    fn cancelled_keep_session() -> Self {
        Self {
            error: cancelled_error(),
            clear_session: false,
        }
    }

    fn cancelled_released() -> Self {
        Self {
            error: cancelled_error(),
            clear_session: false,
        }
    }

    fn into_cancellation_cleanup_failure(self) -> Self {
        if self.error.code == CuaErrorCode::ProtocolMismatch {
            Self::protocol()
        } else {
            Self::unavailable()
        }
    }

    fn message_too_large() -> Self {
        Self {
            error: CuaError::new(
                CuaErrorCode::ProtocolMismatch,
                "Computer Use sidecar message exceeds size limit",
            ),
            clear_session: false,
        }
    }

    fn tool(error: CuaError) -> Self {
        Self {
            error,
            clear_session: false,
        }
    }
}

fn cancelled_error() -> CuaError {
    CuaError::new(
        CuaErrorCode::StateRequired,
        "computer use call was cancelled",
    )
}

fn shutdown_event_handle(handle: &mut Option<Box<dyn SidecarEventHandle>>) {
    if let Some(mut handle) = handle.take() {
        handle.shutdown();
    }
}

fn validate_bridge_request_id(bridge_request_id: &str) -> Result<(), CuaError> {
    if bridge_request_id.trim().is_empty() {
        return Err(CuaError::protocol_mismatch(
            "bridge request id must not be empty",
        ));
    }
    Ok(())
}

fn validate_target_shape(target: &ActionTarget) -> Result<(), CuaError> {
    validate_bundle_id(&target.app_bundle_id)?;
    validate_window_id(&target.window_id)?;
    if let Some(snapshot_id) = &target.snapshot_id {
        validate_snapshot_id(snapshot_id)?;
    }
    Ok(())
}

fn validate_bundle_id(bundle_id: &str) -> Result<(), CuaError> {
    if bundle_id.is_empty() || bundle_id.len() > MAX_BUNDLE_ID_BYTES {
        return Err(CuaError::protocol_mismatch(
            "appBundleId has invalid length",
        ));
    }
    if bundle_id
        .bytes()
        .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-')))
    {
        return Err(CuaError::protocol_mismatch(
            "appBundleId contains invalid characters",
        ));
    }
    if bundle_id.split('.').any(str::is_empty) {
        return Err(CuaError::protocol_mismatch(
            "appBundleId contains an empty component",
        ));
    }
    Ok(())
}

fn validate_window_id(window_id: &str) -> Result<(), CuaError> {
    if window_id.is_empty()
        || window_id.starts_with('0')
        || !window_id.bytes().all(|byte| byte.is_ascii_digit())
    {
        return Err(CuaError::protocol_mismatch(
            "windowId must be a canonical positive integer",
        ));
    }
    match window_id.parse::<u32>() {
        Ok(0) | Err(_) => Err(CuaError::protocol_mismatch(
            "windowId must be a canonical positive integer",
        )),
        Ok(_) => Ok(()),
    }
}

fn validate_snapshot_id(snapshot_id: &str) -> Result<(), CuaError> {
    if snapshot_id.is_empty() || snapshot_id.len() > MAX_SNAPSHOT_ID_BYTES {
        return Err(CuaError::stale_element("snapshotId has invalid length"));
    }
    if snapshot_id
        .bytes()
        .any(|byte| !(byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b':' | b'-')))
    {
        return Err(CuaError::stale_element(
            "snapshotId contains invalid characters",
        ));
    }
    Ok(())
}

struct WriterCommand {
    bytes: Vec<u8>,
    ack: SyncSender<Result<(), ()>>,
}

enum StdoutEvent {
    Line(Vec<u8>),
    TooLong,
    PartialLine,
    Eof,
    Io,
}

enum BoundedLine {
    Line(Vec<u8>),
    TooLong,
    PartialLine,
    Eof,
}

fn stdin_writer_loop(mut stdin: ChildStdin, rx: Receiver<WriterCommand>) {
    while let Ok(command) = rx.recv() {
        let result = stdin
            .write_all(&command.bytes)
            .and_then(|()| stdin.flush())
            .map_err(|_| ());
        if command.ack.send(result).is_err() {
            return;
        }
    }
}

fn wait_for_write_ack(
    ack_rx: Receiver<Result<(), ()>>,
    timeout: Duration,
    cancel: Option<&SidecarCancelToken>,
) -> Result<(), AttemptError> {
    let deadline = Instant::now() + timeout;
    loop {
        if cancel.is_some_and(SidecarCancelToken::is_cancelled) {
            return Err(AttemptError::cancelled());
        }

        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            return Err(AttemptError::unavailable());
        };
        let wait = if cancel.is_some() {
            remaining.min(CANCEL_POLL_INTERVAL)
        } else {
            remaining
        };

        match ack_rx.recv_timeout(wait) {
            Ok(Ok(())) => {
                if cancel.is_some_and(SidecarCancelToken::is_cancelled) {
                    return Err(AttemptError::cancelled());
                }
                return Ok(());
            }
            Ok(Err(())) | Err(RecvTimeoutError::Disconnected) => {
                return Err(AttemptError::unavailable());
            }
            Err(RecvTimeoutError::Timeout) => continue,
        }
    }
}

fn stdout_reader_loop(stdout: ChildStdout, tx: SyncSender<StdoutEvent>) {
    let mut stdout = BufReader::new(stdout);
    loop {
        let event = match read_bounded_line(&mut stdout, MAX_STDOUT_LINE_BYTES) {
            Ok(BoundedLine::Line(line)) => StdoutEvent::Line(line),
            Ok(BoundedLine::TooLong) => {
                let _ = tx.send(StdoutEvent::TooLong);
                return;
            }
            Ok(BoundedLine::PartialLine) => {
                let _ = tx.send(StdoutEvent::PartialLine);
                return;
            }
            Ok(BoundedLine::Eof) => {
                let _ = tx.send(StdoutEvent::Eof);
                return;
            }
            Err(_) => {
                let _ = tx.send(StdoutEvent::Io);
                return;
            }
        };

        if tx.send(event).is_err() {
            return;
        }
    }
}

fn stderr_drain_loop(mut stderr: impl io::Read, tail: StderrTail) {
    let mut buffer = vec![0u8; 4096];
    loop {
        match stderr.read(&mut buffer) {
            Ok(0) => return,
            Ok(read) => tail.push(&buffer[..read]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return,
        }
    }
}

fn read_bounded_line(reader: &mut impl BufRead, max: usize) -> io::Result<BoundedLine> {
    let mut line = Vec::new();
    let mut too_long = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if too_long {
                return Ok(BoundedLine::TooLong);
            }
            if line.is_empty() {
                return Ok(BoundedLine::Eof);
            }
            return Ok(BoundedLine::PartialLine);
        }

        if let Some(newline) = available.iter().position(|byte| *byte == b'\n') {
            let chunk = &available[..newline];
            if !too_long {
                if line.len().saturating_add(chunk.len()) > max {
                    too_long = true;
                    line.clear();
                } else {
                    line.extend_from_slice(chunk);
                }
            }
            reader.consume(newline + 1);
            if too_long {
                return Ok(BoundedLine::TooLong);
            }
            return Ok(BoundedLine::Line(line));
        }

        let chunk_len = available.len();
        if !too_long {
            if line.len().saturating_add(chunk_len) > max {
                return Ok(BoundedLine::TooLong);
            } else {
                line.extend_from_slice(available);
            }
        }
        reader.consume(chunk_len);
    }
}

/// 只取开头一小段并转义，避免把整行（可能几 MB）塞进错误消息。
fn preview_line(line: &[u8]) -> String {
    const MAX: usize = 240;
    let head = &line[..line.len().min(MAX)];
    let mut text = String::from_utf8_lossy(head).replace('\n', "\\n");
    if line.len() > MAX {
        text.push_str(&format!("…(+{} bytes)", line.len() - MAX));
    }
    text
}

fn response_for_id(line: &[u8], expected_id: u64) -> Result<Option<Value>, AttemptError> {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let value: Value = serde_json::from_slice(line).map_err(|_| {
        // 把这一行的开头带出来：只说"协议不匹配"等于把真因藏起来。
        AttemptError::protocol_detail(&format!(
            "Computer Use sidecar emitted a non-JSON line: {}",
            preview_line(line)
        ))
    })?;
    let object = value.as_object().ok_or_else(|| {
        AttemptError::protocol_detail(&format!(
            "Computer Use sidecar sent a non-object response: {}",
            preview_line(line)
        ))
    })?;

    if object.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err(AttemptError::protocol_detail(&format!(
            "Computer Use sidecar response is not JSON-RPC 2.0: {}",
            preview_line(line)
        )));
    }

    if !object.contains_key("id") {
        if object.get("method").and_then(Value::as_str).is_some() {
            return Ok(None);
        }
        return Err(AttemptError::protocol_detail(&format!(
            "Computer Use sidecar response has neither id nor method: {}",
            preview_line(line)
        )));
    }

    if object.get("id").and_then(Value::as_u64) != Some(expected_id) {
        return Ok(None);
    }
    if let Some(error) = object.get("error") {
        return Err(AttemptError::rejected(error));
    }

    object.get("result").cloned().map(Some).ok_or_else(|| {
        AttemptError::protocol_detail(&format!(
            "Computer Use sidecar response has neither result nor error: {}",
            preview_line(line)
        ))
    })
}

fn validate_initialize_result(result: &Value) -> Result<bool, AttemptError> {
    let object = result.as_object().ok_or_else(AttemptError::protocol)?;
    if object.get("protocolVersion").and_then(Value::as_str) != Some(MCP_PROTOCOL_VERSION) {
        return Err(AttemptError::protocol());
    }

    let capabilities = object
        .get("capabilities")
        .and_then(Value::as_object)
        .ok_or_else(AttemptError::protocol)?;
    let tools = capabilities
        .get("tools")
        .and_then(Value::as_object)
        .ok_or_else(AttemptError::protocol)?;
    if tools.get("listChanged").and_then(Value::as_bool) != Some(false) {
        return Err(AttemptError::protocol());
    }

    let server_info = object
        .get("serverInfo")
        .and_then(Value::as_object)
        .ok_or_else(AttemptError::protocol)?;
    if server_info.get("name").and_then(Value::as_str) != Some(SIDECAR_SERVER_NAME) {
        return Err(AttemptError::protocol());
    }

    let meta = object
        .get("_meta")
        .and_then(Value::as_object)
        .ok_or_else(AttemptError::protocol)?;
    let fingerprint = meta.get("protocolFingerprint").and_then(Value::as_str);
    let capabilities = meta
        .get("capabilities")
        .and_then(Value::as_array)
        .ok_or_else(AttemptError::protocol)?;
    let mut capability_names = Vec::with_capacity(capabilities.len());
    for capability in capabilities {
        capability_names.push(
            capability
                .as_str()
                .ok_or_else(AttemptError::protocol)?
                .to_string(),
        );
    }
    crate::contract::validate_sidecar_peer(fingerprint, &capability_names)
        .map_err(|_| AttemptError::protocol())?;

    Ok(capability_names.iter().any(|capability| {
        capability
            .trim()
            .eq_ignore_ascii_case(SCREENSHOT_EVIDENCE_CAPABILITY)
    }))
}

fn validate_tools_list_result(result: &Value) -> Result<(), AttemptError> {
    let object = result.as_object().ok_or_else(AttemptError::protocol)?;
    let tools = object
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(AttemptError::protocol)?;

    let mut names = HashSet::with_capacity(tools.len());
    for tool in tools {
        let name = tool
            .as_object()
            .and_then(|object| object.get("name"))
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
            .ok_or_else(AttemptError::protocol)?;
        if !names.insert(name) {
            return Err(AttemptError::protocol());
        }
    }

    for required in ACTION_TOOL_NAMES
        .iter()
        .copied()
        .chain(std::iter::once("cua_stop"))
    {
        if !names.contains(required) {
            return Err(AttemptError::protocol());
        }
    }

    Ok(())
}

fn interpret_tool_result(result: Value) -> Result<Value, AttemptError> {
    let code = tool_error_code(&result)?;
    let Some(code) = code else {
        return Ok(result);
    };
    if code == "CANCELLED" {
        return Err(AttemptError::protocol());
    }
    let code: CuaErrorCode = serde_json::from_value(Value::String(code.to_string()))
        .map_err(|_| AttemptError::protocol())?;
    // The sidecar knows which check failed; keep that detail so a broker-side
    // denial can be told apart from a missing window or a stale target. The
    // code is still the authoritative signal, the text is only a hint.
    let detail = tool_error_message(&result);
    let message = match detail {
        Some(detail) if !detail.trim().is_empty() => {
            format!("Computer Use sidecar returned an error: {detail}")
        }
        _ => "Computer Use sidecar returned an error".to_string(),
    };
    Err(AttemptError::tool(CuaError::new(code, message)))
}

fn tool_error_message(result: &Value) -> Option<&str> {
    result
        .get("structuredContent")
        .and_then(Value::as_object)
        .and_then(|structured| structured.get("message"))
        .and_then(Value::as_str)
}

fn tool_error_code(result: &Value) -> Result<Option<&str>, AttemptError> {
    let object = result.as_object().ok_or_else(AttemptError::protocol)?;
    let is_error = match object.get("isError") {
        Some(value) => value.as_bool().ok_or_else(AttemptError::protocol)?,
        None => false,
    };

    if !is_error {
        return Ok(None);
    }

    object
        .get("structuredContent")
        .and_then(Value::as_object)
        .and_then(|structured| structured.get("code"))
        .and_then(Value::as_str)
        .ok_or_else(AttemptError::protocol)
        .map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_keeps_the_stable_code_and_the_underlying_reason() {
        let error = AttemptError::unavailable_with_parts(
            "event socket /tmp/cu501/cu-0000000000.sock failed to start: \
             sidecar event configuration error: cannot bind sidecar event UDS",
            "boom: AF_UNIX path too long",
        );
        assert_eq!(error.error.code, CuaErrorCode::SidecarUnavailable);
        assert_eq!(
            error.error.code.as_str(),
            "SIDECAR_UNAVAILABLE",
            "the Agent-facing error code must not change"
        );
        assert!(
            error
                .error
                .message
                .contains("cannot bind sidecar event UDS"),
            "message must carry the event host reason: {}",
            error.error.message
        );
        assert!(
            error.error.message.contains("AF_UNIX path too long"),
            "message must carry the sidecar stderr tail: {}",
            error.error.message
        );
        assert!(
            error
                .error
                .message
                .contains("Computer Use sidecar is unavailable"),
            "the stable prefix must stay: {}",
            error.error.message
        );
        assert!(error.clear_session);
    }

    #[test]
    fn unavailable_without_details_still_reads_like_before() {
        let error = AttemptError::unavailable();
        assert_eq!(error.error.message, "Computer Use sidecar is unavailable");
        assert_eq!(error.error.code, CuaErrorCode::SidecarUnavailable);
    }

    /// A JSON-RPC error from the sidecar is an answer, not a broken wire:
    /// folding it into `protocol()` hid `WINDOW_GONE` and capture failures
    /// behind "sidecar protocol mismatch" for hours.
    #[test]
    fn a_sidecar_rejection_keeps_its_code_and_message() {
        let line: &[u8] =
            br#"{"jsonrpc":"2.0","id":7,"error":{"code":-32010,"message":"window gone","data":{"code":"WINDOW_GONE"}}}"#;
        let error = response_for_id(line, 7).expect_err("a rejection is not a result");
        assert_eq!(error.error.code, CuaErrorCode::WindowGone);
        assert_eq!(error.error.message, "window gone");
    }

    /// An unknown code keeps the message but falls back to the stable
    /// `PROTOCOL_MISMATCH`, so a newer sidecar cannot invent a code the Broker
    /// does not know.
    #[test]
    fn an_unknown_sidecar_code_falls_back_to_protocol_mismatch() {
        let line = br#"{"jsonrpc":"2.0","id":7,"error":{"code":-32010,"message":"boom","data":{"code":"SOMETHING_NEW"}}}"#;
        let error = response_for_id(line, 7).expect_err("a rejection is not a result");
        assert_eq!(error.error.code, CuaErrorCode::ProtocolMismatch);
        assert_eq!(error.error.message, "boom");
    }

    #[test]
    fn stderr_tail_keeps_only_the_last_kilobytes() {
        let tail = StderrTail::default();
        tail.push(&vec![b'a'; STDERR_TAIL_BYTES]);
        tail.push(b"underlying cause");
        let snapshot = tail.snapshot();
        assert!(
            snapshot.ends_with("underlying cause"),
            "the newest bytes must survive: {}",
            &snapshot[snapshot.len().saturating_sub(40)..]
        );
        assert!(
            snapshot.len() <= STDERR_TAIL_BYTES,
            "the retained tail must stay bounded, got {} bytes",
            snapshot.len()
        );
        assert!(!snapshot.contains('a') || snapshot.len() == STDERR_TAIL_BYTES);
    }

    #[test]
    fn stderr_tail_bounds_growth_across_many_writes() {
        let tail = StderrTail::default();
        for _ in 0..64 {
            tail.push(&vec![b'x'; 1024]);
        }
        let retained = tail.shared.lock().expect("tail lock").len();
        assert!(
            retained <= 2 * STDERR_TAIL_BYTES,
            "buffer grew to {retained} bytes"
        );
    }
}
