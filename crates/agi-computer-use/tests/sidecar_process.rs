#![cfg(unix)]

use std::fs;
use std::os::fd::BorrowedFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// 本文件里的用例会真起子进程并掐时间。并行跑时 fork/exec 的抖动会让"取消要多快"
/// 这类断言假阳性（实测同一份代码单线程 3/3 绿、8 线程约 1/3 红），所以整文件串行化。
static SPAWN_GATE: Mutex<()> = Mutex::new(());

fn gate() -> std::sync::MutexGuard<'static, ()> {
    SPAWN_GATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

use agi_computer_use::contract::{PROTOCOL_FINGERPRINT, SIDECAR_CAPABILITIES};
use agi_computer_use::frame::{decode_frame, read_frame, write_frame};
use agi_computer_use::protocol::{BridgeCommand, BridgeRequest, BridgeResponse};
use agi_computer_use::sidecar::{
    SidecarEventHandle, SidecarEventHost, SidecarEventSocketConfig, StdioSidecar,
    MAX_STDOUT_LINE_BYTES,
};
use agi_computer_use::unix_broker::{
    AuthorizedBridge, BridgePeer, BridgePeerVerifier, UnixBrokerConfig, UnixBrokerRuntime,
};
use agi_computer_use::{
    ActionTarget, BrokerActor, ControlState, CuaError, CuaErrorCode, SidecarClient,
};
use serde_json::{json, Value};
use tokio::net::UnixStream;

static NEXT_TEST_ID: AtomicU64 = AtomicU64::new(1);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(_label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("system time")
            .as_nanos();
        let id = NEXT_TEST_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("agi-cua-{id}-{nanos}"));
        fs::create_dir_all(&path).expect("create test dir");
        Self { path }
    }

    fn join(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn spawn_log(&self) -> PathBuf {
        self.join("spawn.log")
    }

    fn request_log(&self) -> PathBuf {
        self.join("requests.log")
    }

    fn pid_file(&self) -> PathBuf {
        self.join("pid")
    }

    fn args_log(&self) -> PathBuf {
        self.join("args.log")
    }

    fn signal_log(&self) -> PathBuf {
        self.join("signals.log")
    }

    fn block_fifo(&self) -> PathBuf {
        self.join("block.fifo")
    }

    fn overlong_stdout(&self) -> PathBuf {
        self.join("overlong.stdout")
    }

    fn spawn_count(&self) -> usize {
        read_optional(&self.spawn_log())
            .lines()
            .filter(|line| !line.is_empty())
            .count()
    }

    fn requests(&self) -> String {
        read_optional(&self.request_log())
    }

    fn args(&self) -> String {
        read_optional(&self.args_log())
    }

    fn signal_count(&self) -> usize {
        read_optional(&self.signal_log())
            .lines()
            .filter(|line| !line.is_empty())
            .count()
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

#[derive(Clone, Copy)]
struct FakeResponses<'a> {
    startup: &'a str,
    initialize: &'a str,
    capabilities: &'a [&'a str],
    tools: &'a str,
    after_tools: &'a str,
    call: &'a str,
    stop: &'a str,
}

impl Default for FakeResponses<'_> {
    fn default() -> Self {
        Self {
            startup: "",
            capabilities: SIDECAR_CAPABILITIES,
            initialize: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"cua-kernel"},"_meta":__SIDECAR_META__}}\n' "$id""#,
            tools: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"list_apps"},{"name":"get_app_state"},{"name":"click"},{"name":"perform_secondary_action"},{"name":"set_value"},{"name":"select_text"},{"name":"scroll"},{"name":"drag"},{"name":"press_key"},{"name":"type_text"},{"name":"paste"},{"name":"start_audio_recording"},{"name":"stop_audio_recording"},{"name":"cua_stop"},{"name":"cua_extension"}]}}\n' "$id""#,
            after_tools: "",
            call: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok"}],"structuredContent":{"app":{"bundleId":"com.apple.Notes"},"window":{"id":42},"stateEpoch":1,"snapshotId":"snap-1"}}}\n' "$id""#,
            stop: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[],"structuredContent":{"stopped":true}}}\n' "$id""#,
        }
    }
}

fn write_fake_sidecar(dir: &TestDir, responses: FakeResponses<'_>) -> PathBuf {
    let script = dir.join("fake-sidecar.sh");
    let template = r#"#!/bin/sh
set -eu
SPAWN_LOG=__SPAWN_LOG__
REQUEST_LOG=__REQUEST_LOG__
PID_FILE=__PID_FILE__
ARGS_LOG=__ARGS_LOG__
SIGNAL_LOG=__SIGNAL_LOG__
BLOCK_FIFO=__BLOCK_FIFO__
OVERLONG_STDOUT=__OVERLONG_STDOUT__

printf 'spawn\n' >> "$SPAWN_LOG"
printf '%s\n' "$$" > "$PID_FILE"
printf '%s\n' "$*" >> "$ARGS_LOG"
if [ "${1:-}" != "--broker" ]; then
  exit 64
fi

__STARTUP__

respond_initialize() {
__INITIALIZE__
}

respond_tools() {
__TOOLS__
}

respond_call() {
__CALL__
}

respond_stop() {
__STOP__
}

cancel_handler() {
  printf 'SIGUSR1\n' >> "$SIGNAL_LOG"
  if [ "${cancel_response_sent:-0}" -eq 0 ] && [ -n "${current_id:-}" ]; then
    cancel_response_sent=1
    printf '{"jsonrpc":"2.0","id":%s,"result":{"isError":true,"structuredContent":{"code":"CANCELLED"}}}\n' "$current_id"
  fi
  cancellation_observed=1
}

while IFS= read -r line; do
  printf '%s\n' "$line" >> "$REQUEST_LOG"
  id=$(printf '%s\n' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      respond_initialize "$id"
      ;;
    *'"method":"tools/list"'*)
      respond_tools "$id"
__AFTER_TOOLS__
      ;;
    *'"method":"tools/call"'*)
      case "$line" in
        *'"name":"cua_stop"'*)
          respond_stop "$id"
          ;;
        *)
          respond_call "$id"
          ;;
      esac
      ;;
  esac
done
"#;

    let sidecar_meta = json!({
        "protocolFingerprint": PROTOCOL_FINGERPRINT,
        "capabilities": responses.capabilities
    })
    .to_string();
    let sidecar_fingerprint =
        serde_json::to_string(PROTOCOL_FINGERPRINT).expect("serialize contract fingerprint");
    let sidecar_capabilities =
        serde_json::to_string(responses.capabilities).expect("serialize sidecar capabilities");
    let contents = template
        .replace("__SPAWN_LOG__", &shell_quote(&dir.spawn_log()))
        .replace("__REQUEST_LOG__", &shell_quote(&dir.request_log()))
        .replace("__PID_FILE__", &shell_quote(&dir.pid_file()))
        .replace("__ARGS_LOG__", &shell_quote(&dir.args_log()))
        .replace("__SIGNAL_LOG__", &shell_quote(&dir.signal_log()))
        .replace("__BLOCK_FIFO__", &shell_quote(&dir.block_fifo()))
        .replace("__OVERLONG_STDOUT__", &shell_quote(&dir.overlong_stdout()))
        .replace("__STARTUP__", responses.startup)
        .replace("__INITIALIZE__", responses.initialize)
        .replace("__SIDECAR_META__", &sidecar_meta)
        .replace("__SIDECAR_FP__", &sidecar_fingerprint)
        .replace("__SIDECAR_CAPS__", &sidecar_capabilities)
        .replace("__TOOLS__", responses.tools)
        .replace("__AFTER_TOOLS__", responses.after_tools)
        .replace("__CALL__", responses.call)
        .replace("__STOP__", responses.stop);

    fs::write(&script, contents).expect("write fake sidecar");
    let mut permissions = fs::metadata(&script)
        .expect("script metadata")
        .permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&script, permissions).expect("make fake sidecar executable");
    script
}

fn shell_quote(path: &Path) -> String {
    format!("'{}'", path.display().to_string().replace('\'', "'\\''"))
}

fn read_optional(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn request_line_count(requests: &str, needle: &str) -> usize {
    requests
        .lines()
        .filter(|line| line.contains(needle))
        .count()
}

fn tool_call_request_ids(requests: &str) -> Vec<u64> {
    requests
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|value| value.get("method").and_then(Value::as_str) == Some("tools/call"))
        .filter_map(|value| value.get("id").and_then(Value::as_u64))
        .collect()
}

fn process_exists(pid: u32) -> bool {
    Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stderr(Stdio::null())
        .status()
        .map(|status| status.success())
        .unwrap_or(false)
}

fn wait_for_pid_file(dir: &TestDir, timeout: Duration) -> u32 {
    let deadline = Instant::now() + timeout;
    loop {
        let contents = read_optional(&dir.pid_file());
        if let Ok(pid) = contents.trim().parse::<u32>() {
            return pid;
        }
        assert!(
            Instant::now() < deadline,
            "fake sidecar PID file was not ready; last contents: {contents:?}"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

struct AllowTestBridge;

impl BridgePeerVerifier for AllowTestBridge {
    fn verify(
        &self,
        peer: &BridgePeer,
        _accepted_socket: BorrowedFd<'_>,
    ) -> Result<AuthorizedBridge, CuaError> {
        Ok(AuthorizedBridge {
            client_id: peer.claimed_client_id.clone(),
            session_id: peer.claimed_session_id.clone(),
            executable: PathBuf::from("/tmp/agi-cua-bridge-test"),
        })
    }
}

fn start_test_runtime(dir: &TestDir, sidecar: StdioSidecar) -> UnixBrokerRuntime {
    let config = UnixBrokerConfig::new(dir.join("s")).with_verifier(AllowTestBridge);
    UnixBrokerRuntime::start(BrokerActor::new(ControlState::Ready, sidecar), config)
        .expect("start broker runtime")
}

async fn connect_initialized_bridge(runtime: &UnixBrokerRuntime) -> UnixStream {
    let mut stream = tokio::time::timeout(
        Duration::from_secs(2),
        UnixStream::connect(runtime.socket_path()),
    )
    .await
    .expect("connect bridge before timeout")
    .expect("connect bridge");
    let initialize = BridgeRequest::new(
        "initialize-1",
        BridgeCommand::InitializeClient {
            client_id: "test-client".to_string(),
            session_id: "test-session".to_string(),
            protocol_fingerprint: None,
            capabilities: Vec::new(),
        },
    );
    write_frame(&mut stream, &initialize)
        .await
        .expect("write bridge initialize");
    let response = read_bridge_response(&mut stream).await;
    assert!(
        response.error.is_none(),
        "initialize failed: {:?}",
        response.error
    );
    stream
}

async fn read_bridge_response(stream: &mut UnixStream) -> BridgeResponse {
    let body = tokio::time::timeout(Duration::from_secs(3), read_frame(stream))
        .await
        .expect("bridge response before timeout")
        .expect("read bridge response frame");
    decode_frame(&body).expect("decode bridge response")
}

fn list_apps_request(request_id: &str) -> BridgeRequest {
    BridgeRequest::new(
        request_id,
        BridgeCommand::CallTool {
            client_id: "test-client".to_string(),
            session_id: "test-session".to_string(),
            tool: "list_apps".to_string(),
            arguments: json!({}),
            dsh_call: None,
            via_js: false,
        },
    )
}

async fn wait_for_request_log(dir: &TestDir, needle: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        if dir.requests().contains(needle) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "fake sidecar did not receive {needle}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[derive(Default)]
struct FakeEventState {
    starts: Vec<(u32, PathBuf, String)>,
    bindings: Vec<(u64, String)>,
    clears: Vec<u64>,
    bind_attempts: usize,
    polls: usize,
    shutdowns: usize,
}

#[derive(Clone)]
struct FakeEventHost {
    state: Arc<Mutex<FakeEventState>>,
    fail_start: bool,
    fail_bind_on: Option<usize>,
    fail_on_poll: Option<usize>,
}

impl FakeEventHost {
    fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FakeEventState::default())),
            fail_start: false,
            fail_bind_on: None,
            fail_on_poll: None,
        }
    }

    fn failing_start() -> Self {
        Self {
            fail_start: true,
            ..Self::new()
        }
    }

    fn failing_on_poll(fail_on_poll: usize) -> Self {
        Self {
            fail_on_poll: Some(fail_on_poll),
            ..Self::new()
        }
    }

    fn failing_on_bind(fail_bind_on: usize) -> Self {
        Self {
            fail_bind_on: Some(fail_bind_on),
            ..Self::new()
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, FakeEventState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

impl SidecarEventHost for FakeEventHost {
    fn start(
        &self,
        pid: u32,
        socket_path: &Path,
        instance_id: &str,
    ) -> Result<Box<dyn SidecarEventHandle>, CuaError> {
        self.state()
            .starts
            .push((pid, socket_path.to_path_buf(), instance_id.to_string()));
        if self.fail_start {
            return Err(CuaError::sidecar_unavailable("fake event host failed"));
        }
        Ok(Box::new(FakeEventHandle {
            state: self.state.clone(),
            fail_bind_on: self.fail_bind_on,
            fail_on_poll: self.fail_on_poll,
        }))
    }
}

struct FakeEventHandle {
    state: Arc<Mutex<FakeEventState>>,
    fail_bind_on: Option<usize>,
    fail_on_poll: Option<usize>,
}

impl SidecarEventHandle for FakeEventHandle {
    fn bind_request(
        &mut self,
        stdio_request_id: u64,
        bridge_request_id: &str,
    ) -> Result<(), CuaError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.bind_attempts += 1;
        if self.fail_bind_on == Some(state.bind_attempts) {
            return Err(CuaError::sidecar_unavailable("fake event bind failed"));
        }
        state
            .bindings
            .push((stdio_request_id, bridge_request_id.to_string()));
        Ok(())
    }

    fn clear_request(&mut self, stdio_request_id: u64) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .clears
            .push(stdio_request_id);
    }

    fn poll_failure(&mut self) -> Result<(), CuaError> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        state.polls += 1;
        if self.fail_on_poll == Some(state.polls) {
            return Err(CuaError::sidecar_unavailable("fake event handle failed"));
        }
        Ok(())
    }

    fn shutdown(&mut self) {
        self.state
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .shutdowns += 1;
    }
}

#[test]
fn lazily_spawns_once_and_preserves_full_tool_result() {
    let _gate = gate();
    let dir = TestDir::new("lazy");
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script);

    sidecar.release_control().expect("release without spawn");
    sidecar.stop().expect("stop without spawn");
    assert_eq!(dir.spawn_count(), 0);

    let result = sidecar
        .call_tool("list_apps", &json!({}))
        .expect("tool result");
    assert_eq!(
        result,
        json!({
            "content": [{"type": "text", "text": "ok"}],
            "structuredContent": {
                "app": {"bundleId": "com.apple.Notes"},
                "window": {"id": 42},
                "stateEpoch": 1,
                "snapshotId": "snap-1"
            }
        })
    );
    assert_eq!(dir.spawn_count(), 1);
    assert_eq!(dir.args().trim(), "--broker");

    let requests = dir.requests();
    assert!(requests.contains(r#""method":"initialize""#));
    assert!(requests.contains(r#""method":"notifications/initialized""#));
    assert!(requests.contains(r#""method":"tools/list""#));
    assert!(requests.contains(r#""method":"tools/call""#));
    assert!(requests.contains(r#""name":"list_apps""#));
}

#[test]
fn screenshot_evidence_capability_is_negotiated_from_handshake() {
    let _gate = gate();
    let declared = [
        "approved-window-binding",
        "stdio-mcp",
        "screenshot-evidence",
    ];
    let dir = TestDir::new("capability-declared");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            capabilities: &declared,
            ..FakeResponses::default()
        },
    );
    let mut sidecar = StdioSidecar::new(&script);
    assert!(sidecar.supports_screenshot_evidence());
    assert_eq!(dir.spawn_count(), 1);
    assert!(dir.requests().contains(r#""method":"initialize""#));

    let dir = TestDir::new("capability-absent");
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script);
    assert!(!sidecar.supports_screenshot_evidence());
    assert_eq!(dir.spawn_count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn broker_admits_default_screenshot_when_handshake_declares_capability() {
    let declared = [
        "approved-window-binding",
        "stdio-mcp",
        "screenshot-evidence",
    ];
    let dir = TestDir::new("broker-screenshot-capability");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            capabilities: &declared,
            call: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"ok"}],"structuredContent":{"app":{"bundleId":"com.apple.Notes"},"window":{"id":42,"scale":2.0},"stateEpoch":1,"snapshotId":"snap-1","screenshot":{"present":true,"width":800,"height":600,"scale":2.0}},"isError":false}}\n' "$id""#,
            ..FakeResponses::default()
        },
    );
    let runtime = start_test_runtime(&dir, StdioSidecar::new(&script));
    let mut stream = connect_initialized_bridge(&runtime).await;

    // Default Agent arguments: includeScreenshot is absent (true).
    let request = BridgeRequest::new(
        "call-state-with-screenshot",
        BridgeCommand::CallTool {
            client_id: "test-client".to_string(),
            session_id: "test-session".to_string(),
            tool: "get_app_state".to_string(),
            arguments: json!({
                "appBundleId": "com.apple.Notes",
                "windowId": 42
            }),
            dsh_call: None,
            via_js: false,
        },
    );
    write_frame(&mut stream, &request)
        .await
        .expect("write get_app_state");

    let approval_id = {
        let handle = runtime.handle();
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let snapshot = handle.snapshot().await.unwrap();
            if let Some(approval) = snapshot.approvals.first() {
                break approval.approval_id.clone();
            }
            assert!(
                Instant::now() < deadline,
                "screenshot request never reached approval"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    };
    runtime.handle().approve(&approval_id).await.unwrap();
    let response = read_bridge_response(&mut stream).await;
    assert!(
        response.error.is_none(),
        "screenshot request must be admitted: {:?}",
        response.error
    );
    match response.result.expect("tool result") {
        agi_computer_use::protocol::BridgeResult::ToolResult { content } => {
            let screenshot = &content["structuredContent"]["screenshot"];
            assert_eq!(screenshot["present"], json!(true));
            assert_eq!(screenshot["width"], json!(800));
            assert_eq!(screenshot["height"], json!(600));
        }
        other => panic!("unexpected tool result: {other:?}"),
    }
    assert!(dir.requests().contains(r#""name":"get_app_state""#));
    runtime.shutdown().await.unwrap();
}

#[test]
fn validate_target_checks_shape_without_spawning() {
    let _gate = gate();
    let dir = TestDir::new("validate-target");
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script);
    let valid = ActionTarget {
        app_bundle_id: "com.apple.Notes".to_string(),
        window_id: "42".to_string(),
        snapshot_id: Some("snap-1".to_string()),
    };
    sidecar.validate_target(&valid).expect("valid target");

    for bundle_id in ["", "com/example/App", "com..Notes", "com.apple Notes"] {
        let target = ActionTarget {
            app_bundle_id: bundle_id.to_string(),
            window_id: "42".to_string(),
            snapshot_id: None,
        };
        assert_eq!(
            sidecar
                .validate_target(&target)
                .expect_err("invalid bundle")
                .code,
            CuaErrorCode::ProtocolMismatch
        );
    }

    for window_id in ["0", "01", "4294967296", "+1", " 1"] {
        let target = ActionTarget {
            app_bundle_id: "com.apple.Notes".to_string(),
            window_id: window_id.to_string(),
            snapshot_id: None,
        };
        assert_eq!(
            sidecar
                .validate_target(&target)
                .expect_err("invalid window")
                .code,
            CuaErrorCode::ProtocolMismatch
        );
    }

    for snapshot_id in ["", "bad snapshot", "bad/snapshot"] {
        let target = ActionTarget {
            app_bundle_id: "com.apple.Notes".to_string(),
            window_id: "42".to_string(),
            snapshot_id: Some(snapshot_id.to_string()),
        };
        assert_eq!(
            sidecar
                .validate_target(&target)
                .expect_err("invalid snapshot")
                .code,
            CuaErrorCode::StaleElement
        );
    }
    assert_eq!(dir.spawn_count(), 0);
}

#[test]
fn no_event_socket_config_keeps_broker_only_args() {
    let _gate = gate();
    let dir = TestDir::new("no-event-config");
    let host = FakeEventHost::new();
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script);
    sidecar
        .call_tool("list_apps", &json!({}))
        .expect("activate without event socket");

    assert!(host.state().starts.is_empty());
    assert_eq!(dir.args().trim(), "--broker");
}

#[test]
fn event_socket_config_passes_actual_pid_and_exact_args() {
    let _gate = gate();
    let dir = TestDir::new("event-config");
    let host = FakeEventHost::new();
    let socket_path = dir.join("events.sock");
    let instance_id = "instance-test-1".to_string();
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: socket_path.clone(),
        instance_id: instance_id.clone(),
        host: Arc::new(host.clone()),
    });

    sidecar
        .call_tool("list_apps", &json!({}))
        .expect("activate with event socket");
    let pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("fake sidecar pid");
    let state = host.state();
    assert_eq!(
        state.starts,
        vec![(pid, socket_path.clone(), instance_id.clone())]
    );
    let args = dir.args();
    assert!(args.contains("--broker"));
    assert!(args.contains("--event-socket"));
    assert!(args.contains(&socket_path.display().to_string()));
    assert!(args.contains("--event-instance"));
    assert!(args.contains(&instance_id));
}

#[test]
fn event_host_start_failure_reaps_child_without_initialize() {
    let _gate = gate();
    let dir = TestDir::new("event-start-fail");
    let host = FakeEventHost::failing_start();
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: dir.join("events.sock"),
        instance_id: "instance-start-fail".to_string(),
        host: Arc::new(host.clone()),
    });

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("event host start failure");
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    assert!(
        error.message.contains("fake event host failed"),
        "the underlying event host error must survive: {}",
        error.message
    );
    assert!(
        error.message.contains("events.sock"),
        "the failing socket path must be reported: {}",
        error.message
    );
    let pid = host.state().starts[0].0;
    assert!(!process_exists(pid));
    assert!(dir.requests().is_empty());
}

#[test]
fn event_handle_failure_terminates_session_without_replay() {
    let _gate = gate();
    let dir = TestDir::new("event-handle-fail");
    let host = FakeEventHost::failing_on_poll(2);
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: dir.join("events.sock"),
        instance_id: "instance-handle-fail".to_string(),
        host: Arc::new(host.clone()),
    });

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("event handle failure");
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    assert!(
        error.message.contains("fake event handle failed"),
        "the underlying event handle error must survive: {}",
        error.message
    );
    let pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("fake sidecar pid");
    assert!(!process_exists(pid));
    assert_eq!(host.state().shutdowns, 1);
    assert_eq!(dir.spawn_count(), 1);
    assert_eq!(
        request_line_count(&dir.requests(), r#""name":"list_apps""#),
        1
    );
}

#[test]
fn event_handle_shuts_down_on_stop_and_drop() {
    let _gate = gate();
    let stop_dir = TestDir::new("event-stop");
    let stop_host = FakeEventHost::new();
    let stop_script = write_fake_sidecar(&stop_dir, FakeResponses::default());
    let mut stop_sidecar =
        StdioSidecar::new(&stop_script).with_event_socket(SidecarEventSocketConfig {
            socket_path: stop_dir.join("events.sock"),
            instance_id: "instance-stop".to_string(),
            host: Arc::new(stop_host.clone()),
        });
    stop_sidecar
        .call_tool("list_apps", &json!({}))
        .expect("activate before stop");
    stop_sidecar.stop().expect("stop with event handle");
    assert_eq!(stop_host.state().shutdowns, 1);

    let drop_dir = TestDir::new("event-drop");
    let drop_host = FakeEventHost::new();
    let drop_script = write_fake_sidecar(&drop_dir, FakeResponses::default());
    let mut drop_sidecar =
        StdioSidecar::new(&drop_script).with_event_socket(SidecarEventSocketConfig {
            socket_path: drop_dir.join("events.sock"),
            instance_id: "instance-drop".to_string(),
            host: Arc::new(drop_host.clone()),
        });
    drop_sidecar
        .call_tool("list_apps", &json!({}))
        .expect("activate before drop");
    drop(drop_sidecar);
    assert_eq!(drop_host.state().shutdowns, 1);
}

#[test]
fn request_scoped_api_binds_real_mcp_id_and_retains_until_release() {
    let _gate = gate();
    let dir = TestDir::new("event-bind");
    let host = FakeEventHost::new();
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: dir.join("events.sock"),
        instance_id: "instance-bind".to_string(),
        host: Arc::new(host.clone()),
    });

    let invalid = sidecar
        .call_tool_for_request("", "list_apps", &json!({}))
        .expect_err("empty bridge request id");
    assert_eq!(invalid.code, CuaErrorCode::ProtocolMismatch);
    assert_eq!(dir.spawn_count(), 0);

    sidecar
        .call_tool_for_request("bridge-request-1", "list_apps", &json!({}))
        .expect("request-scoped call");
    let request_ids = tool_call_request_ids(&dir.requests());
    assert_eq!(request_ids.len(), 1);
    {
        let state = host.state();
        assert_eq!(
            state.bindings,
            vec![(request_ids[0], "bridge-request-1".to_string())]
        );
        assert_eq!(
            state.clears,
            Vec::<u64>::new(),
            "the request binding must survive the tool result"
        );
    }

    sidecar.release_control().expect("release retained binding");
    let state = host.state();
    assert_eq!(
        state.clears,
        vec![request_ids[0]],
        "release must clear the retained binding"
    );
}

#[test]
fn consecutive_request_scoped_calls_use_distinct_mcp_ids_and_bindings() {
    let _gate = gate();
    let dir = TestDir::new("event-bind-repeat");
    let host = FakeEventHost::new();
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: dir.join("events.sock"),
        instance_id: "instance-bind-repeat".to_string(),
        host: Arc::new(host.clone()),
    });

    sidecar
        .call_tool_for_request("bridge-request-a", "list_apps", &json!({}))
        .expect("first request-scoped call");
    sidecar
        .call_tool_for_request("bridge-request-b", "list_apps", &json!({}))
        .expect("second request-scoped call");
    let request_ids = tool_call_request_ids(&dir.requests());
    assert_eq!(request_ids.len(), 2);
    assert_ne!(request_ids[0], request_ids[1]);
    let state = host.state();
    assert_eq!(
        state.bindings,
        vec![
            (request_ids[0], "bridge-request-a".to_string()),
            (request_ids[1], "bridge-request-b".to_string())
        ]
    );
    assert_eq!(
        state.clears,
        vec![request_ids[0]],
        "binding the second request must clear the first"
    );
}

#[test]
fn retained_event_binding_is_bounded_to_the_latest_request() {
    let _gate = gate();
    let dir = TestDir::new("event-bind-bounded");
    let host = FakeEventHost::new();
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: dir.join("events.sock"),
        instance_id: "instance-bind-bounded".to_string(),
        host: Arc::new(host.clone()),
    });

    sidecar
        .call_tool_for_request("bridge-request-first", "list_apps", &json!({}))
        .expect("first request-scoped call");
    sidecar
        .call_tool_for_request("bridge-request-second", "list_apps", &json!({}))
        .expect("second request-scoped call");
    let request_ids = tool_call_request_ids(&dir.requests());
    assert_eq!(request_ids.len(), 2);
    assert_ne!(request_ids[0], request_ids[1]);
    {
        let state = host.state();
        assert_eq!(
            state.bindings,
            vec![
                (request_ids[0], "bridge-request-first".to_string()),
                (request_ids[1], "bridge-request-second".to_string())
            ]
        );
        assert_eq!(
            state.clears,
            vec![request_ids[0]],
            "binding the second request must clear the first"
        );
    }

    sidecar.release_control().expect("release retained binding");
    let state = host.state();
    assert_eq!(
        state.clears, request_ids,
        "release must clear the second (latest) binding and nothing else"
    );
}

#[test]
fn event_bind_failure_terminates_without_writing_tools_call() {
    let _gate = gate();
    let dir = TestDir::new("event-bind-fail");
    let host = FakeEventHost::failing_on_bind(1);
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: dir.join("events.sock"),
        instance_id: "instance-bind-fail".to_string(),
        host: Arc::new(host.clone()),
    });

    let error = sidecar
        .call_tool_for_request("bridge-bind-fail", "list_apps", &json!({}))
        .expect_err("bind failure");
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    assert!(
        error.message.contains("fake event bind failed"),
        "the underlying bind error must survive: {}",
        error.message
    );
    let pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("fake sidecar pid");
    assert!(!process_exists(pid));
    assert_eq!(dir.spawn_count(), 1);
    assert_eq!(
        request_line_count(&dir.requests(), r#""method":"tools/call""#),
        0
    );
    let state = host.state();
    assert_eq!(state.bind_attempts, 1);
    assert!(state.bindings.is_empty());
    assert!(state.clears.is_empty());
    assert_eq!(state.shutdowns, 1);
}

#[tokio::test]
async fn broker_trait_cancellable_call_binds_an_opaque_event_correlation() {
    let dir = TestDir::new("event-trait-bound");
    let host = FakeEventHost::new();
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let sidecar = StdioSidecar::new(&script).with_event_socket(SidecarEventSocketConfig {
        socket_path: dir.join("events.sock"),
        instance_id: "instance-trait-bound".to_string(),
        host: Arc::new(host.clone()),
    });
    let runtime = start_test_runtime(&dir, sidecar);
    let mut stream = connect_initialized_bridge(&runtime).await;

    write_frame(&mut stream, &list_apps_request("bridge-request-bound"))
        .await
        .expect("write bridge call");
    let response = read_bridge_response(&mut stream).await;
    assert!(response.error.is_none());
    let stdio_id = {
        let state = host.state();
        assert_eq!(state.bindings.len(), 1);
        let (stdio_id, event_correlation_id) = &state.bindings[0];
        assert_ne!(event_correlation_id, "bridge-request-bound");
        assert!(event_correlation_id.starts_with("event-"));
        assert_eq!(
            state.clears,
            Vec::<u64>::new(),
            "the request binding must survive the tool result"
        );
        *stdio_id
    };
    runtime
        .handle()
        .pause(None)
        .await
        .expect("pause releases the retained binding");
    {
        let state = host.state();
        assert_eq!(state.clears.as_slice(), &[stdio_id]);
    }
    drop(stream);
    runtime.shutdown().await.expect("shutdown runtime");
}

#[test]
fn release_control_sends_cua_stop_without_spawning_again() {
    let _gate = gate();
    let dir = TestDir::new("release");
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script);

    sidecar
        .call_tool("list_apps", &json!({}))
        .expect("activate sidecar");
    sidecar.release_control().expect("release control");

    assert_eq!(dir.spawn_count(), 1);
    assert_eq!(
        request_line_count(&dir.requests(), r#""name":"cua_stop""#),
        1
    );
}

#[test]
fn stop_is_idempotent_and_reaps_the_child() {
    let _gate = gate();
    let dir = TestDir::new("stop");
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let mut sidecar = StdioSidecar::new(&script);

    sidecar
        .call_tool("list_apps", &json!({}))
        .expect("activate sidecar");
    let pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("fake sidecar pid");
    assert!(process_exists(pid));

    sidecar.stop().expect("stop sidecar");
    sidecar.stop().expect("stop sidecar again");

    assert!(!process_exists(pid));
    assert_eq!(dir.spawn_count(), 1);
    assert_eq!(
        request_line_count(&dir.requests(), r#""name":"cua_stop""#),
        1
    );
}

#[test]
fn rejects_bad_initialize_and_terminates_the_child() {
    let _gate = gate();
    let dir = TestDir::new("bad-init");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            initialize: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2024-11-05","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"cua-kernel"}}}\n' "$id""#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar = StdioSidecar::new(&script);

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("bad initialize must fail");
    assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);

    let pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("fake sidecar pid");
    assert!(!process_exists(pid));
}

#[test]
fn rejects_initialize_contract_fingerprint_mismatch() {
    let _gate = gate();
    let dir = TestDir::new("bad-fingerprint");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            initialize: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"cua-kernel"},"_meta":{"protocolFingerprint":"sha256:wrong","capabilities":__SIDECAR_CAPS__}}}}\n' "$id""#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar = StdioSidecar::new(&script);

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("fingerprint mismatch must fail");
    assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
}

#[test]
fn rejects_initialize_contract_missing_capability() {
    let _gate = gate();
    let dir = TestDir::new("missing-capability");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            initialize: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-03-26","capabilities":{"tools":{"listChanged":false}},"serverInfo":{"name":"cua-kernel"},"_meta":{"protocolFingerprint":__SIDECAR_FP__,"capabilities":["stdio-mcp"]}}}}\n' "$id""#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar = StdioSidecar::new(&script);

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("missing capability must fail");
    assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
}

#[test]
fn rejects_missing_required_tool() {
    let _gate = gate();
    let dir = TestDir::new("missing-tool");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            tools: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"list_apps"},{"name":"get_app_state"},{"name":"click"},{"name":"perform_secondary_action"},{"name":"set_value"},{"name":"select_text"},{"name":"scroll"},{"name":"drag"},{"name":"press_key"},{"name":"type_text"},{"name":"cua_stop"}]}}\n' "$id""#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar = StdioSidecar::new(&script);

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("missing tool must fail");
    assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
}

#[test]
fn maps_structured_tool_error_code() {
    let _gate = gate();
    let dir = TestDir::new("tool-error");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            call: r#"printf '{"jsonrpc":"2.0","id":%s,"result":{"isError":true,"content":[{"type":"text","text":"denied"}],"structuredContent":{"code":"APP_DENIED","message":"window belongs to another app"}}}\n' "$id""#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar = StdioSidecar::new(&script);

    let error = sidecar
        .call_tool("click", &json!({"elementIndex": 1}))
        .expect_err("tool error");
    assert_eq!(error.code, CuaErrorCode::AppDenied);
    assert!(
        error.message.contains("window belongs to another app"),
        "the sidecar's reason must survive: {}",
        error.message
    );
}

#[test]
fn timeout_is_bounded_and_next_call_restarts_without_replaying() {
    let _gate = gate();
    let dir = TestDir::new("timeout");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            startup: r#"while IFS= read -r line; do printf '%s\n' "$line" >> "$REQUEST_LOG"; done
exit 0"#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar =
        StdioSidecar::with_timeouts(&script, Duration::from_secs(1), Duration::from_millis(100));

    let started = Instant::now();
    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("timeout");
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    // 同上：给忙碌机器留余量，但仍远小于真实超时。
    assert!(started.elapsed() < Duration::from_secs(5));
    let first_pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("first fake sidecar pid");

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("second timeout");
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    let second_pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("second fake sidecar pid");
    assert_ne!(
        first_pid, second_pid,
        "second call should start a new process"
    );
    assert_eq!(
        dir.spawn_count(),
        2,
        "spawn log: {:?}; requests: {:?}",
        read_optional(&dir.spawn_log()),
        dir.requests()
    );
    assert_eq!(
        request_line_count(&dir.requests(), r#""method":"tools/call""#),
        0
    );
}

#[test]
fn blocking_stdin_write_is_bounded_and_terminates_child() {
    let _gate = gate();
    let dir = TestDir::new("blocked-write");
    let fifo = dir.block_fifo();
    let fifo_status = Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .expect("run mkfifo");
    assert!(fifo_status.success(), "mkfifo failed");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            after_tools: r#"read -r _ < "$BLOCK_FIFO""#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar =
        StdioSidecar::with_timeouts(&script, Duration::from_secs(2), Duration::from_millis(100));
    let large_text = "x".repeat(1024 * 1024);

    let started = Instant::now();
    let error = sidecar
        .call_tool("type_text", &json!({"text": large_text}))
        .expect_err("blocked stdin write must time out");
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    assert!(started.elapsed() < Duration::from_secs(4));
    let pid = wait_for_pid_file(&dir, Duration::from_secs(2));
    assert!(!process_exists(pid));
    assert_eq!(dir.spawn_count(), 1);
    let requests = dir.requests();
    assert!(requests.contains(r#""method":"initialize""#));
    assert!(requests.contains(r#""method":"notifications/initialized""#));
    assert!(requests.contains(r#""method":"tools/list""#));
    assert_eq!(request_line_count(&requests, r#""method":"tools/call""#), 0);
    fs::remove_file(fifo).expect("remove blocked-write fifo");
}

#[test]
fn rejects_overlong_stdout_line_without_unbounded_wait() {
    let _gate = gate();
    let dir = TestDir::new("overlong");
    let mut overlong = vec![b'x'; MAX_STDOUT_LINE_BYTES + 1];
    overlong.push(b'\n');
    fs::write(dir.overlong_stdout(), overlong).expect("write overlong stdout fixture");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            startup: r#"cat "$OVERLONG_STDOUT"
exit 0"#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar =
        StdioSidecar::with_timeouts(&script, Duration::from_secs(2), Duration::from_millis(100));

    let started = Instant::now();
    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("overlong line");
    assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
    // 同上：给忙碌机器留余量，但仍远小于真实超时。
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[test]
fn child_eof_restart_does_not_replay_failed_call() {
    let _gate = gate();
    let dir = TestDir::new("restart");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            startup: r#"count=$(wc -l < "$SPAWN_LOG" | tr -d ' ')
if [ "$count" -eq 1 ]; then
  exit 0
fi"#,
            ..FakeResponses::default()
        },
    );
    let mut sidecar = StdioSidecar::new(&script);

    let error = sidecar
        .call_tool("list_apps", &json!({}))
        .expect_err("first process exits");
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);

    let result: Value = sidecar
        .call_tool("list_apps", &json!({}))
        .expect("second process succeeds");
    assert_eq!(result["structuredContent"]["snapshotId"], "snap-1");
    assert_eq!(dir.spawn_count(), 2);
    assert_eq!(
        request_line_count(&dir.requests(), r#""method":"tools/call""#),
        1
    );
}

#[test]
fn production_constructor_is_cooperatively_cancellable_without_spawning() {
    let _gate = gate();
    let dir = TestDir::new("production-cancel");
    let script = write_fake_sidecar(&dir, FakeResponses::default());
    let sidecar = StdioSidecar::new(&script);
    assert!(sidecar.cancellation_safe());
    assert_eq!(dir.spawn_count(), 0);
}

#[tokio::test]
async fn takeover_cooperatively_cancels_bridge_call_and_keeps_sidecar_alive() {
    let dir = TestDir::new("cancel");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            startup: "trap cancel_handler USR1",
            call: r#"current_id="$id"
cancel_response_sent=0
cancellation_observed=0
while [ "$cancellation_observed" -eq 0 ]; do sleep 0.01; done"#,
            ..FakeResponses::default()
        },
    );
    let sidecar = StdioSidecar::with_timeouts_cancellable(
        &script,
        Duration::from_secs(2),
        Duration::from_millis(100),
    );
    assert!(sidecar.cancellation_safe());
    let runtime = start_test_runtime(&dir, sidecar);
    let handle = runtime.handle();
    let mut stream = connect_initialized_bridge(&runtime).await;

    write_frame(&mut stream, &list_apps_request("call-cancel"))
        .await
        .expect("write bridge call");
    wait_for_request_log(&dir, r#""name":"list_apps""#, Duration::from_secs(2)).await;
    let pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("fake sidecar pid");
    let started = Instant::now();
    handle
        .takeover(Some("test takeover".to_string()))
        .await
        .expect("takeover");
    let response = read_bridge_response(&mut stream).await;
    assert_eq!(
        response.error.expect("cancelled call").code,
        CuaErrorCode::StateRequired
    );
    // 5 秒仍然远小于任何真实超时（30s/120s），所以它证明的是"协作取消立刻生效"，
    // 而不是"等到超时"。2 秒在编译/并行测试时会假阳性。
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "takeover took {:?}; signals={} requests={}",
        started.elapsed(),
        dir.signal_count(),
        dir.requests()
    );
    assert!(process_exists(pid));
    assert_eq!(dir.signal_count(), 1);
    assert_eq!(dir.spawn_count(), 1);
    assert_eq!(
        request_line_count(&dir.requests(), r#""name":"list_apps""#),
        1
    );
    assert_eq!(
        request_line_count(&dir.requests(), r#""name":"cua_stop""#),
        1,
        "signals={} requests={}",
        dir.signal_count(),
        dir.requests()
    );
    drop(stream);
    runtime.shutdown().await.expect("shutdown runtime");
}

#[tokio::test]
async fn cancellation_terminates_sidecar_when_cua_stop_is_not_acked() {
    let dir = TestDir::new("cancel-no-ack");
    let script = write_fake_sidecar(
        &dir,
        FakeResponses {
            startup: "trap cancel_handler USR1",
            call: r#"current_id="$id"
cancel_response_sent=0
cancellation_observed=0
while [ "$cancellation_observed" -eq 0 ]; do sleep 0.01; done"#,
            stop: "while :; do sleep 0.01; done",
            ..FakeResponses::default()
        },
    );
    let sidecar = StdioSidecar::with_timeouts_cancellable(
        &script,
        Duration::from_secs(2),
        Duration::from_millis(100),
    );
    let runtime = start_test_runtime(&dir, sidecar);
    let handle = runtime.handle();
    let mut stream = connect_initialized_bridge(&runtime).await;

    write_frame(&mut stream, &list_apps_request("call-cancel-no-ack"))
        .await
        .expect("write bridge call");
    wait_for_request_log(&dir, r#""name":"list_apps""#, Duration::from_secs(2)).await;
    let pid = read_optional(&dir.pid_file())
        .trim()
        .parse::<u32>()
        .expect("fake sidecar pid");
    handle
        .takeover(Some("test takeover".to_string()))
        .await
        .expect("takeover");
    let response = read_bridge_response(&mut stream).await;
    assert!(response.error.is_some());
    assert!(!process_exists(pid));
    assert_eq!(dir.signal_count(), 1);
    assert_eq!(dir.spawn_count(), 1);
    assert_eq!(
        request_line_count(&dir.requests(), r#""name":"list_apps""#),
        1
    );
    assert_eq!(
        request_line_count(&dir.requests(), r#""name":"cua_stop""#),
        1,
        "signals={} requests={}",
        dir.signal_count(),
        dir.requests()
    );
    drop(stream);
    runtime.shutdown().await.expect("shutdown runtime");
}
