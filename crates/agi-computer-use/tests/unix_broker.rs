#![cfg(unix)]

use std::os::fd::{AsRawFd, BorrowedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use agi_computer_use::broker::FakeSidecarClient;
use agi_computer_use::contract::{BRIDGE_CAPABILITIES, PROTOCOL_FINGERPRINT};
use agi_computer_use::error::{CuaError, CuaErrorCode};
use agi_computer_use::frame::{decode_frame, read_frame, write_frame};
use agi_computer_use::protocol::{BridgeCommand, BridgeRequest, BridgeResponse, BridgeResult};
use agi_computer_use::state::ControlState;
use agi_computer_use::unix_broker::{
    AuthorizedBridge, BridgePeer, BridgePeerVerifier, UnixBrokerConfig, UnixBrokerRuntime,
};
use agi_computer_use::BrokerActor;
use serde_json::json;
use tokio::net::UnixStream;

struct TestVerifier;

impl BridgePeerVerifier for TestVerifier {
    fn verify(
        &self,
        peer: &BridgePeer,
        accepted_socket: BorrowedFd<'_>,
    ) -> Result<AuthorizedBridge, CuaError> {
        assert!(accepted_socket.as_raw_fd() >= 0);
        assert_eq!(
            peer.protocol_fingerprint.as_deref(),
            Some(PROTOCOL_FINGERPRINT)
        );
        assert!(peer.capabilities.iter().any(|value| value == "cancel"));
        Ok(AuthorizedBridge {
            client_id: peer.claimed_client_id.clone(),
            session_id: peer.claimed_session_id.clone(),
            executable: PathBuf::from("/fake/agi-cua-bridge"),
        })
    }
}

fn temp_socket(name: &str) -> (PathBuf, PathBuf) {
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = PathBuf::from("/tmp").join(format!(
        "agi-cua-broker-{name}-{}-{unique}",
        std::process::id()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    let socket = dir.join("broker.sock");
    (dir, socket)
}

fn start_runtime(socket: PathBuf, response_timeout: Duration) -> UnixBrokerRuntime {
    let config = UnixBrokerConfig::new(socket).with_verifier(TestVerifier);
    let config = UnixBrokerConfig {
        required_protocol_fingerprint: Some(PROTOCOL_FINGERPRINT.to_string()),
        response_timeout,
        ..config
    };
    UnixBrokerRuntime::start(
        BrokerActor::new(ControlState::Ready, FakeSidecarClient::default()),
        config,
    )
    .expect("start broker runtime")
}

fn initialize(client_id: &str, session_id: &str) -> BridgeRequest {
    BridgeRequest::new(
        "init",
        BridgeCommand::InitializeClient {
            client_id: client_id.to_string(),
            session_id: session_id.to_string(),
            protocol_fingerprint: Some(PROTOCOL_FINGERPRINT.to_string()),
            capabilities: BRIDGE_CAPABILITIES
                .iter()
                .map(|value| value.to_string())
                .collect(),
        },
    )
}

async fn write_request(stream: &mut UnixStream, request: BridgeRequest) {
    write_frame(stream, &request).await.expect("write request");
}

async fn read_response(stream: &mut UnixStream) -> BridgeResponse {
    let body = tokio::time::timeout(Duration::from_secs(5), read_frame(stream))
        .await
        .expect("response timeout")
        .expect("response frame");
    decode_frame(&body).expect("response JSON")
}

async fn connect_initialized(socket: &Path, client_id: &str, session_id: &str) -> UnixStream {
    let mut stream = UnixStream::connect(socket).await.expect("connect broker");
    write_request(&mut stream, initialize(client_id, session_id)).await;
    let response = read_response(&mut stream).await;
    assert!(response.error.is_none(), "{response:?}");
    stream
}

async fn wait_for_approval(handle: &agi_computer_use::BrokerHandle) -> String {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let snapshot = handle.snapshot().await.expect("snapshot");
        if let Some(approval) = snapshot.approvals.first() {
            return approval.approval_id.clone();
        }
        assert!(tokio::time::Instant::now() < deadline, "approval timed out");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn incompatible_bridge_cannot_register() {
    let (dir, socket) = temp_socket("contract");
    let runtime = start_runtime(socket.clone(), Duration::from_secs(5));
    for (fingerprint, advertised) in [
        ("wrong-fingerprint", BRIDGE_CAPABILITIES),
        (PROTOCOL_FINGERPRINT, &["cancel"][..]),
    ] {
        let mut stream = UnixStream::connect(&socket).await.unwrap();
        let request = BridgeRequest::new(
            "incompatible",
            BridgeCommand::InitializeClient {
                client_id: "client-a".to_string(),
                session_id: "session-a".to_string(),
                protocol_fingerprint: Some(fingerprint.to_string()),
                capabilities: advertised.iter().map(|value| value.to_string()).collect(),
            },
        );
        write_request(&mut stream, request).await;
        let error = read_response(&mut stream)
            .await
            .error
            .expect("contract rejected");
        assert_eq!(error.code, CuaErrorCode::ProtocolMismatch);
    }

    let stream = connect_initialized(&socket, "client-a", "session-a").await;
    drop(stream);
    runtime.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn uds_modes_and_host_control_rejection_are_enforced() {
    let (dir, socket) = temp_socket("modes");
    let runtime = start_runtime(socket.clone(), Duration::from_secs(5));

    let dir_mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
    let socket_mode = std::fs::metadata(&socket).unwrap().permissions().mode() & 0o777;
    assert_eq!(dir_mode, 0o700);
    assert_eq!(socket_mode, 0o600);

    let mut stream = connect_initialized(&socket, "client-a", "session-a").await;
    write_request(
        &mut stream,
        BridgeRequest::new(
            "host-control",
            BridgeCommand::Pause {
                reason: Some("must not arrive over UDS".to_string()),
            },
        ),
    )
    .await;
    let response = read_response(&mut stream).await;
    assert_eq!(
        response.error.expect("host command rejected").code,
        CuaErrorCode::ProtocolMismatch
    );
    drop(stream);
    runtime.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn approved_result_returns_to_original_uds_request_and_disconnect_cleanup_is_immediate() {
    let (dir, socket) = temp_socket("original-result");
    let runtime = start_runtime(socket.clone(), Duration::from_secs(5));
    let handle = runtime.handle();
    let mut stream = connect_initialized(&socket, "client-a", "session-a").await;

    write_request(
        &mut stream,
        BridgeRequest::new(
            "state-call",
            BridgeCommand::CallTool {
                client_id: "client-a".to_string(),
                session_id: "session-a".to_string(),
                tool: "get_app_state".to_string(),
                arguments: json!({ "appBundleId": "com.example.app", "windowId": 1 }),
                dsh_call: None,
                via_js: false,
            },
        ),
    )
    .await;
    let approval_id = wait_for_approval(&handle).await;
    handle.approve(&approval_id).await.unwrap();
    let response = read_response(&mut stream).await;
    assert_eq!(response.request_id, "state-call");
    let result = response.result.expect("original request result");
    let snapshot_id = match result {
        BridgeResult::ToolResult { content } => content["structuredContent"]["snapshotId"]
            .as_str()
            .expect("snapshot id")
            .to_string(),
        other => panic!("unexpected result: {other:?}"),
    };

    let snapshot = handle.snapshot().await.unwrap();
    write_request(
        &mut stream,
        BridgeRequest::new(
            "pending-click",
            BridgeCommand::CallTool {
                client_id: "client-a".to_string(),
                session_id: "session-a".to_string(),
                tool: "click".to_string(),
                arguments: json!({
                    "appBundleId": "com.example.app",
                    "windowId": 1,
                    "stateEpoch": snapshot.state_epoch,
                    "snapshotId": snapshot_id,
                    "elementIndex": 0
                }),
                dsh_call: None,
                via_js: false,
            },
        ),
    )
    .await;
    let dropped_approval = wait_for_approval(&handle).await;
    drop(stream);

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let snapshot = handle.snapshot().await.unwrap();
        if snapshot.sessions.is_empty() && snapshot.approval_count == 0 {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "disconnect cleanup timed out: {snapshot:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let error = handle
        .approve(&dropped_approval)
        .await
        .expect_err("old approval must not replay");
    assert_eq!(error.code, CuaErrorCode::StateRequired);

    runtime.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn bridge_cannot_claim_another_connections_identity() {
    let (dir, socket) = temp_socket("identity");
    let runtime = start_runtime(socket.clone(), Duration::from_secs(5));
    let mut stream = connect_initialized(&socket, "client-a", "session-a").await;
    write_request(
        &mut stream,
        BridgeRequest::new(
            "wrong-identity",
            BridgeCommand::CallTool {
                client_id: "client-b".to_string(),
                session_id: "session-b".to_string(),
                tool: "list_apps".to_string(),
                arguments: json!({}),
                dsh_call: None,
                via_js: false,
            },
        ),
    )
    .await;
    let response = read_response(&mut stream).await;
    assert_eq!(
        response.error.expect("identity rejected").code,
        CuaErrorCode::ProtocolMismatch
    );
    runtime.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn pending_request_timeout_cancels_and_does_not_auto_replay() {
    let (dir, socket) = temp_socket("timeout");
    let runtime = start_runtime(socket.clone(), Duration::from_millis(100));
    let handle = runtime.handle();
    let mut stream = connect_initialized(&socket, "client-a", "session-a").await;
    write_request(
        &mut stream,
        BridgeRequest::new(
            "slow-approval",
            BridgeCommand::CallTool {
                client_id: "client-a".to_string(),
                session_id: "session-a".to_string(),
                tool: "get_app_state".to_string(),
                arguments: json!({ "appBundleId": "com.example.app", "windowId": 1 }),
                dsh_call: None,
                via_js: false,
            },
        ),
    )
    .await;
    let approval_id = wait_for_approval(&handle).await;
    let response = read_response(&mut stream).await;
    assert_eq!(
        response.error.expect("timed out request").code,
        CuaErrorCode::ApprovalDenied
    );
    tokio::time::sleep(Duration::from_millis(250)).await;
    let error = handle
        .approve(&approval_id)
        .await
        .expect_err("timed out approval must not replay");
    assert_eq!(error.code, CuaErrorCode::StateRequired);

    runtime.shutdown().await.unwrap();
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn stale_paths_are_not_deleted_unless_they_are_owned_sockets() {
    let (dir, socket) = temp_socket("stale-file");
    std::fs::write(&socket, b"do not delete").unwrap();
    let config = UnixBrokerConfig::new(socket.clone()).with_verifier(TestVerifier);
    let error = match UnixBrokerRuntime::start(
        BrokerActor::new(ControlState::Ready, FakeSidecarClient::default()),
        config,
    ) {
        Ok(_) => panic!("non-socket path must fail closed"),
        Err(error) => error,
    };
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    assert_eq!(std::fs::read(&socket).unwrap(), b"do not delete");

    std::fs::remove_file(&socket).unwrap();
    std::fs::write(dir.join("target"), b"target").unwrap();
    std::os::unix::fs::symlink(dir.join("target"), &socket).unwrap();
    let config = UnixBrokerConfig::new(socket.clone()).with_verifier(TestVerifier);
    let error = match UnixBrokerRuntime::start(
        BrokerActor::new(ControlState::Ready, FakeSidecarClient::default()),
        config,
    ) {
        Ok(_) => panic!("symlink must fail closed"),
        Err(error) => error,
    };
    assert_eq!(error.code, CuaErrorCode::SidecarUnavailable);
    assert!(std::fs::symlink_metadata(&socket)
        .expect("symlink remains")
        .file_type()
        .is_symlink());
    let _ = std::fs::remove_dir_all(dir);
}
