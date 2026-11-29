#![cfg(unix)]

use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use agi_computer_use::frame::{write_frame, MAX_FRAME_BYTES};
use agi_computer_use::protocol::{FrameEvent, ToolProgressEvent};
use agi_computer_use::sidecar_events::{
    bounded_channel, sidecar_event_socket_path, SidecarEvent, SidecarEventConfig,
    SidecarEventError, SidecarEventOutcome, SidecarEventPeer, SidecarEventPeerVerifier,
    SidecarEventReceiver, SidecarEventRuntime, SIDECAR_EVENT_PROTOCOL_FINGERPRINT,
};
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::UnixStream;

const INSTANCE_ID: &str = "test-instance";
static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Default)]
struct TestVerifier {
    calls: Arc<AtomicUsize>,
}

impl SidecarEventPeerVerifier for TestVerifier {
    fn verify(&self, peer: &SidecarEventPeer<'_>) -> Result<(), SidecarEventError> {
        if peer.accepted_socket.as_raw_fd() < 0 {
            return Err(SidecarEventError::PeerVerification(
                "accepted socket fd must be valid".to_string(),
            ));
        }
        if peer.instance_id != INSTANCE_ID {
            return Err(SidecarEventError::PeerVerification(
                "unexpected instance".to_string(),
            ));
        }
        if peer.expected_pid != current_pid() || peer.claimed_pid != peer.expected_pid {
            return Err(SidecarEventError::PeerVerification(
                "unexpected sidecar PID".to_string(),
            ));
        }
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

fn current_pid() -> u32 {
    std::process::id()
}

fn temp_run_dir(name: &str) -> PathBuf {
    let counter = NEXT_TEMP.fetch_add(1, Ordering::SeqCst);
    let short_name: String = name
        .chars()
        .filter(|character| character.is_ascii_alphanumeric())
        .take(8)
        .collect();
    PathBuf::from("/private/tmp").join(format!(
        "cua-ev-{}-{counter}-{short_name}",
        std::process::id()
    ))
}

fn base_config(name: &str, instance_id: &str, expected_pid: u32) -> (PathBuf, SidecarEventConfig) {
    let run_dir = temp_run_dir(name);
    let mut config = SidecarEventConfig::new(run_dir.clone(), instance_id, expected_pid);
    config.handshake_timeout = Duration::from_millis(500);
    config.idle_timeout = Duration::from_secs(2);
    (run_dir, config)
}

fn accepting_config(name: &str) -> (PathBuf, SidecarEventConfig, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let (run_dir, mut config) = base_config(name, INSTANCE_ID, current_pid());
    config.verifier = Arc::new(TestVerifier {
        calls: calls.clone(),
    });
    (run_dir, config, calls)
}

async fn start_config(
    config: SidecarEventConfig,
    capacity: usize,
) -> (SidecarEventRuntime, SidecarEventReceiver) {
    let (sink, receiver) = bounded_channel(capacity).expect("bounded channel");
    let runtime = SidecarEventRuntime::start(config, sink)
        .await
        .expect("start sidecar event runtime");
    (runtime, receiver)
}

async fn connect_hello(
    socket_path: &Path,
    instance_id: &str,
    pid: u32,
    fingerprint: &str,
) -> UnixStream {
    let mut stream = UnixStream::connect(socket_path)
        .await
        .expect("connect sidecar event socket");
    write_frame(
        &mut stream,
        &json!({
            "instanceId": instance_id,
            "pid": pid,
            "protocolFingerprint": fingerprint,
        }),
    )
    .await
    .expect("write sidecar event hello");
    stream
}

async fn connect_valid_hello(socket_path: &Path) -> UnixStream {
    connect_hello(
        socket_path,
        INSTANCE_ID,
        current_pid(),
        SIDECAR_EVENT_PROTOCOL_FINGERPRINT,
    )
    .await
}

fn raw_frame(body: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(4 + body.len());
    bytes.extend_from_slice(&(body.len() as u32).to_be_bytes());
    bytes.extend_from_slice(body);
    bytes
}

fn raw_json_frame(value: Value) -> Vec<u8> {
    raw_frame(&serde_json::to_vec(&value).expect("serialize test JSON"))
}

fn zero_length_frame() -> Vec<u8> {
    0u32.to_be_bytes().to_vec()
}

fn oversized_frame_header() -> Vec<u8> {
    ((MAX_FRAME_BYTES + 1) as u32).to_be_bytes().to_vec()
}

async fn write_raw(stream: &mut UnixStream, bytes: &[u8]) {
    stream.write_all(bytes).await.expect("write raw bytes");
    stream.flush().await.expect("flush raw bytes");
}

fn cleanup(run_dir: &Path) {
    let _ = std::fs::remove_dir_all(run_dir);
}

#[tokio::test]
async fn secure_directory_and_socket_modes_are_enforced() {
    let (run_dir, config, _) = accepting_config("modes");
    let (runtime, _receiver) = start_config(config, 4).await;

    let socket_path = runtime.socket_path().to_path_buf();
    let runtime_dir = socket_path.parent().expect("runtime directory");
    assert_eq!(
        std::fs::metadata(runtime_dir)
            .expect("runtime dir metadata")
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    assert_eq!(
        std::fs::metadata(&socket_path)
            .expect("socket metadata")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    assert_eq!(
        sidecar_event_socket_path(&run_dir, INSTANCE_ID).unwrap(),
        socket_path
    );

    assert_eq!(
        runtime.shutdown().await.expect("shutdown runtime"),
        SidecarEventOutcome::Shutdown
    );
    assert!(!socket_path.exists());
    cleanup(&run_dir);
}

#[tokio::test]
async fn valid_hello_progress_and_frame_reach_the_bounded_receiver() {
    let (run_dir, config, verifier_calls) = accepting_config("valid");
    let (runtime, mut receiver) = start_config(config, 8).await;
    let socket_path = runtime.socket_path().to_path_buf();

    let attacker = connect_hello(
        &socket_path,
        "wrong-instance",
        current_pid(),
        SIDECAR_EVENT_PROTOCOL_FINGERPRINT,
    )
    .await;
    drop(attacker);

    let mut stream = connect_valid_hello(&socket_path).await;
    let progress = SidecarEvent::tool_progress(
        "progress-1",
        ToolProgressEvent {
            tool: "click".to_string(),
            message: "working".to_string(),
            percent: Some(50.0),
        },
    );
    let frame = SidecarEvent::frame(
        "frame-1",
        FrameEvent {
            window_id: "1".to_string(),
            width: 640,
            height: 480,
            scale: 2.0,
            encoding: "rgba8".to_string(),
            data: vec![1, 2, 3, 4],
        },
    );
    write_frame(&mut stream, &progress)
        .await
        .expect("write progress");
    write_frame(&mut stream, &frame).await.expect("write frame");

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), receiver.recv())
            .await
            .expect("progress receive timeout"),
        Some(progress)
    );
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), receiver.recv())
            .await
            .expect("frame receive timeout"),
        Some(frame)
    );
    assert_eq!(verifier_calls.load(Ordering::SeqCst), 1);

    drop(stream);
    assert_eq!(
        runtime.wait().await.expect("wait for EOF"),
        SidecarEventOutcome::Disconnected
    );
    cleanup(&run_dir);
}

#[tokio::test]
async fn mismatched_hello_and_default_verifier_fail_closed_until_handshake_timeout() {
    let cases = [
        (
            "wrong-instance",
            INSTANCE_ID,
            current_pid(),
            current_pid(),
            "wrong-instance",
            SIDECAR_EVENT_PROTOCOL_FINGERPRINT,
            false,
        ),
        (
            "wrong-pid",
            INSTANCE_ID,
            current_pid() + 1,
            current_pid(),
            INSTANCE_ID,
            SIDECAR_EVENT_PROTOCOL_FINGERPRINT,
            false,
        ),
        (
            "wrong-fingerprint",
            INSTANCE_ID,
            current_pid(),
            current_pid(),
            INSTANCE_ID,
            "agi-cua-events/other",
            false,
        ),
        (
            "default-verifier",
            INSTANCE_ID,
            current_pid(),
            current_pid(),
            INSTANCE_ID,
            SIDECAR_EVENT_PROTOCOL_FINGERPRINT,
            true,
        ),
    ];

    for (
        name,
        configured_instance,
        expected_pid,
        claimed_pid,
        claimed_instance,
        claimed_fingerprint,
        use_default_verifier,
    ) in cases
    {
        let (run_dir, mut config) = base_config(name, configured_instance, expected_pid);
        if !use_default_verifier {
            config.verifier = Arc::new(TestVerifier::default());
        }
        let (runtime, mut receiver) = start_config(config, 4).await;
        connect_hello(
            runtime.socket_path(),
            claimed_instance,
            claimed_pid,
            claimed_fingerprint,
        )
        .await;

        let error = tokio::time::timeout(Duration::from_secs(2), runtime.wait())
            .await
            .expect("handshake timeout test deadline")
            .expect_err("handshake must fail");
        assert!(
            matches!(error, SidecarEventError::HandshakeTimeout),
            "{name}: {error:?}"
        );
        assert!(receiver.try_recv().is_err());
        cleanup(&run_dir);
    }
}

#[tokio::test]
async fn forbidden_event_schemas_and_malformed_frames_never_reach_the_receiver() {
    let progress = json!({
        "tool": "click",
        "message": "working",
        "percent": 10.0
    });
    let cases = vec![
        (
            "approval",
            raw_json_frame(json!({
                "eventId": "bad-approval",
                "event": {
                    "type": "approvalRequested",
                    "approval": {
                        "approvalId": "a1"
                    }
                }
            })),
        ),
        (
            "tool-call",
            raw_json_frame(json!({
                "eventId": "bad-tool-call",
                "event": {
                    "type": "toolCall",
                    "tool": "click"
                }
            })),
        ),
        (
            "control",
            raw_json_frame(json!({
                "eventId": "bad-control",
                "event": {
                    "type": "statusChanged",
                    "status": {
                        "state": "paused"
                    }
                }
            })),
        ),
        (
            "unknown-inner-field",
            raw_json_frame(json!({
                "eventId": "bad-inner",
                "event": {
                    "type": "toolProgress",
                    "progress": {
                        "tool": "click",
                        "message": "working",
                        "percent": 10.0,
                        "surprise": true
                    }
                }
            })),
        ),
        (
            "unknown-outer-field",
            raw_json_frame(json!({
                "eventId": "bad-outer",
                "event": {
                    "type": "toolProgress",
                    "progress": progress.clone()
                },
                "surprise": true
            })),
        ),
        (
            "missing-event-id",
            raw_json_frame(json!({
                "event": {
                    "type": "toolProgress",
                    "progress": progress.clone()
                }
            })),
        ),
        (
            "empty-event-id",
            raw_json_frame(json!({
                "eventId": "   ",
                "event": {
                    "type": "toolProgress",
                    "progress": progress.clone()
                }
            })),
        ),
        ("bad-json", raw_frame(b"not-json")),
        ("zero-length", zero_length_frame()),
        ("oversize", oversized_frame_header()),
    ];

    for (name, bytes) in cases {
        let (run_dir, config, _) = accepting_config(name);
        let (runtime, mut receiver) = start_config(config, 4).await;
        let mut stream = connect_valid_hello(runtime.socket_path()).await;
        write_raw(&mut stream, &bytes).await;

        let error = tokio::time::timeout(Duration::from_secs(2), runtime.wait())
            .await
            .expect("malformed frame test deadline")
            .expect_err("malformed event must fail closed");
        assert!(
            matches!(error, SidecarEventError::Frame(_)),
            "{name}: {error:?}"
        );
        assert!(receiver.try_recv().is_err(), "{name}");
        cleanup(&run_dir);
    }
}

#[tokio::test]
async fn sidecar_eof_returns_disconnected() {
    let (run_dir, config, verifier_calls) = accepting_config("eof");
    let (runtime, _receiver) = start_config(config, 4).await;
    let stream = connect_valid_hello(runtime.socket_path()).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while verifier_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("verifier handshake timeout");
    drop(stream);

    assert_eq!(
        runtime.wait().await.expect("wait EOF"),
        SidecarEventOutcome::Disconnected
    );
    cleanup(&run_dir);
}

#[tokio::test]
async fn idle_receive_timeout_returns_idle_timeout() {
    let (run_dir, mut config, _) = accepting_config("idle");
    config.idle_timeout = Duration::from_millis(100);
    let (runtime, _receiver) = start_config(config, 4).await;
    let _stream = connect_valid_hello(runtime.socket_path()).await;

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(2), runtime.wait())
            .await
            .expect("idle timeout test deadline")
            .expect("idle timeout outcome"),
        SidecarEventOutcome::IdleTimeout
    );
    cleanup(&run_dir);
}

#[tokio::test]
async fn explicit_shutdown_returns_shutdown_and_removes_socket() {
    let (run_dir, config, _) = accepting_config("shutdown");
    let (runtime, _receiver) = start_config(config, 4).await;
    let socket_path = runtime.socket_path().to_path_buf();
    assert!(socket_path.exists());

    assert_eq!(
        runtime.shutdown().await.expect("shutdown"),
        SidecarEventOutcome::Shutdown
    );
    assert!(!socket_path.exists());
    cleanup(&run_dir);
}

#[tokio::test]
async fn closed_sink_is_an_independent_error_outcome() {
    let (run_dir, config, verifier_calls) = accepting_config("sink-closed");
    let (runtime, receiver) = start_config(config, 4).await;
    let _stream = connect_valid_hello(runtime.socket_path()).await;
    tokio::time::timeout(Duration::from_secs(1), async {
        while verifier_calls.load(Ordering::SeqCst) == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("verifier handshake timeout");
    drop(receiver);

    let error = tokio::time::timeout(Duration::from_secs(2), runtime.wait())
        .await
        .expect("closed sink test deadline")
        .expect_err("closed sink must end the event task");
    assert!(matches!(error, SidecarEventError::SinkClosed));
    cleanup(&run_dir);
}

#[tokio::test]
async fn bounded_capacity_rejects_zero_and_channels_apply_backpressure() {
    assert!(matches!(
        bounded_channel(0),
        Err(SidecarEventError::Config(_))
    ));

    let (run_dir, mut config, _) = accepting_config("backpressure");
    config.idle_timeout = Duration::from_secs(5);
    let (runtime, mut receiver) = start_config(config, 1).await;
    let mut stream = connect_valid_hello(runtime.socket_path()).await;

    let first = SidecarEvent::tool_progress(
        "event-1",
        ToolProgressEvent {
            tool: "click".to_string(),
            message: "first".to_string(),
            percent: Some(1.0),
        },
    );
    write_frame(&mut stream, &first).await.expect("write first");
    tokio::time::sleep(Duration::from_millis(100)).await;

    let second = SidecarEvent::tool_progress(
        "event-2",
        ToolProgressEvent {
            tool: "click".to_string(),
            message: "x".repeat(1024 * 1024),
            percent: Some(2.0),
        },
    );
    let second_write = tokio::time::timeout(
        Duration::from_millis(500),
        write_frame(&mut stream, &second),
    )
    .await;
    assert!(
        second_write.is_err(),
        "the sidecar write should block while the broker queue is full"
    );

    assert_eq!(
        tokio::time::timeout(Duration::from_secs(1), receiver.recv())
            .await
            .expect("first event receive timeout"),
        Some(first)
    );
    assert_eq!(
        runtime.shutdown().await.expect("shutdown blocked runtime"),
        SidecarEventOutcome::Shutdown
    );
    cleanup(&run_dir);
}

#[tokio::test]
async fn instance_validation_rejects_path_traversal() {
    let run_dir = temp_run_dir("instance-validation");
    for instance in ["", ".", "..", "../escape", "a/b", "a\\b", "a..b"] {
        assert!(
            sidecar_event_socket_path(&run_dir, instance).is_err(),
            "{instance:?} must be rejected"
        );
    }
    let socket_path = sidecar_event_socket_path(&run_dir, "instance_1-ok").unwrap();
    assert_eq!(
        socket_path,
        run_dir.join(socket_path.file_name().expect("socket file name"))
    );
    let name = socket_path
        .file_name()
        .and_then(|name| name.to_str())
        .expect("socket name is UTF-8");
    assert!(
        name.starts_with("cu-")
            && name.ends_with(".sock")
            && name[3..name.len() - 5].len() == 10
            && name[3..name.len() - 5]
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit()),
        "unexpected sidecar event socket name {name}"
    );
}

#[tokio::test]
async fn startup_handles_stale_sockets_and_refuses_active_or_symlink_paths() {
    let (stale_run_dir, config, _) = accepting_config("stale");
    std::fs::create_dir_all(&stale_run_dir).expect("create stale run dir");
    std::fs::set_permissions(&stale_run_dir, std::fs::Permissions::from_mode(0o700))
        .expect("set stale dir mode");
    let stale_socket = sidecar_event_socket_path(&stale_run_dir, INSTANCE_ID).unwrap();
    let stale_listener =
        std::os::unix::net::UnixListener::bind(&stale_socket).expect("bind stale socket");
    drop(stale_listener);
    let (stale_runtime, _stale_receiver) = start_config(config, 4).await;
    assert_eq!(
        stale_runtime.shutdown().await.expect("shutdown stale"),
        SidecarEventOutcome::Shutdown
    );
    cleanup(&stale_run_dir);

    let (active_run_dir, active_config, _) = accepting_config("active");
    let (active_runtime, _active_receiver) = start_config(active_config.clone(), 4).await;
    let (sink, _receiver) = bounded_channel(4).expect("bounded channel");
    let active_error = match SidecarEventRuntime::start(active_config, sink).await {
        Ok(_) => panic!("second listener must be refused"),
        Err(error) => error,
    };
    assert!(matches!(active_error, SidecarEventError::ActiveSocket(_)));
    active_runtime.shutdown().await.expect("shutdown active");
    cleanup(&active_run_dir);

    let (symlink_run_dir, symlink_config, _) = accepting_config("symlink");
    std::fs::create_dir_all(&symlink_run_dir).expect("create symlink run dir");
    std::fs::set_permissions(&symlink_run_dir, std::fs::Permissions::from_mode(0o700))
        .expect("set symlink dir mode");
    let target = symlink_run_dir.join("target");
    std::fs::write(&target, b"not a socket").expect("write symlink target");
    std::os::unix::fs::symlink(
        &target,
        sidecar_event_socket_path(&symlink_run_dir, INSTANCE_ID).unwrap(),
    )
    .expect("create socket-path symlink");
    let (sink, _receiver) = bounded_channel(4).expect("bounded channel");
    let symlink_error = match SidecarEventRuntime::start(symlink_config, sink).await {
        Ok(_) => panic!("socket symlink must be refused"),
        Err(error) => error,
    };
    assert!(matches!(symlink_error, SidecarEventError::Config(_)));
    assert_eq!(
        std::fs::read(&target).expect("target remains"),
        b"not a socket"
    );
    cleanup(&symlink_run_dir);
}
