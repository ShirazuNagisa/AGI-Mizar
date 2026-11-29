#![cfg(unix)]

use std::process::Stdio;
use std::time::Duration;

use agi_computer_use::contract::{BRIDGE_CAPABILITIES, PROTOCOL_FINGERPRINT};
use agi_computer_use::frame::{decode_frame, read_frame, write_frame};
use agi_computer_use::protocol::{BridgeCommand, BridgeRequest, BridgeResponse, BridgeResult};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use uuid::Uuid;

fn spawn(args: &[&str]) -> (Child, ChildStdin, BufReader<ChildStdout>) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_agi-cua-bridge"));
    child.args(args);
    let mut child = child
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn bridge");
    let stdin = child.stdin.take().expect("stdin");
    let stdout = BufReader::new(child.stdout.take().expect("stdout"));
    (child, stdin, stdout)
}

async fn send(stdin: &mut ChildStdin, stdout: &mut BufReader<ChildStdout>, value: Value) -> Value {
    stdin
        .write_all(format!("{value}\n").as_bytes())
        .await
        .unwrap();
    stdin.flush().await.unwrap();
    let mut line = String::new();
    tokio::time::timeout(Duration::from_secs(5), stdout.read_line(&mut line))
        .await
        .expect("bridge answered")
        .unwrap();
    serde_json::from_str(&line).expect("stdout is one JSON-RPC object")
}

async fn capture_auto_session(client_id: &str) -> (String, String) {
    let suffix = Uuid::new_v4().simple().to_string();
    let socket = std::path::PathBuf::from("/tmp").join(format!(
        "agi-br-{}-{}.sock",
        std::process::id(),
        &suffix[..8]
    ));
    let listener = UnixListener::bind(&socket).expect("bind fake broker");
    let expected_client = client_id.to_string();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("bridge connection");

        let body = read_frame(&mut stream).await.expect("initialize frame");
        let initialize: BridgeRequest = decode_frame(&body).expect("initialize JSON");
        let (initialize_client, initialize_session) = match initialize.command {
            BridgeCommand::InitializeClient {
                client_id,
                session_id,
                ..
            } => (client_id, session_id),
            other => panic!("unexpected initialize command: {other:?}"),
        };
        assert_eq!(initialize_client, expected_client);
        write_frame(
            &mut stream,
            &BridgeResponse::ok(
                initialize.request_id,
                BridgeResult::Initialized {
                    client_id: initialize_client.clone(),
                    session_id: initialize_session.clone(),
                    state: agi_computer_use::state::ControlState::Ready,
                },
            ),
        )
        .await
        .expect("initialize response");

        let body = read_frame(&mut stream).await.expect("tools/call frame");
        let call: BridgeRequest = decode_frame(&body).expect("tools/call JSON");
        let (call_client, call_session) = match call.command {
            BridgeCommand::CallTool {
                client_id,
                session_id,
                ..
            } => (client_id, session_id),
            other => panic!("unexpected bridge command: {other:?}"),
        };
        assert_eq!(call_client, expected_client);
        write_frame(
            &mut stream,
            &BridgeResponse::ok(
                call.request_id,
                BridgeResult::ToolResult {
                    content: json!({ "ok": true }),
                },
            ),
        )
        .await
        .expect("tools/call response");

        (initialize_session, call_session)
    });

    let socket = socket.to_string_lossy().into_owned();
    let (mut child, mut stdin, mut stdout) = spawn(&[
        "--uds",
        &socket,
        "--client-id",
        client_id,
        "--session-id",
        "auto",
    ]);
    let init = send(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 10,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "agi-cua-bridge");
    let call = send(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 11,
            "method": "tools/call",
            "params": { "name": "list_apps", "arguments": {} }
        }),
    )
    .await;
    assert_eq!(call["result"]["structuredContent"]["ok"], true);

    let sessions = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("fake broker exits")
        .unwrap();
    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let _ = std::fs::remove_file(socket);
    sessions
}

#[tokio::test]
async fn auto_session_is_a_unique_uuid_and_stays_fixed_for_the_process() {
    let first = capture_auto_session("same-client").await;
    let second = capture_auto_session("same-client").await;

    assert_eq!(first.0, first.1);
    assert_eq!(second.0, second.1);
    assert_ne!(first.0, second.0);
    Uuid::parse_str(&first.0).expect("first auto session is a UUID");
    Uuid::parse_str(&second.0).expect("second auto session is a UUID");
}

#[tokio::test]
async fn dry_run_mcp_lists_exactly_the_eleven_agent_tools() {
    let (mut child, mut stdin, mut stdout) = spawn(&["--dry-run"]);
    let init = send(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "agi-cua-bridge");

    let list = send(
        &mut stdin,
        &mut stdout,
        json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }),
    )
    .await;
    let tools = list["result"]["tools"].as_array().expect("tools array");
    assert_eq!(tools.len(), 11);
    assert!(tools.iter().all(|tool| !tool["name"]
        .as_str()
        .unwrap_or_default()
        .starts_with("cua_")));

    drop(stdin);
    let status = tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .expect("bridge exits on EOF")
        .unwrap();
    assert!(status.success());
}

#[tokio::test]
async fn broker_unavailable_becomes_structured_mcp_error() {
    let socket = std::env::temp_dir().join(format!(
        "agi-cua-bridge-missing-{}.sock",
        std::process::id()
    ));
    let _ = std::fs::remove_file(&socket);
    let socket = socket.to_string_lossy().into_owned();
    let (mut child, mut stdin, mut stdout) = spawn(&[
        "--uds",
        &socket,
        "--client-id",
        "test-client",
        "--session-id",
        "test-session",
    ]);
    let response = send(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "list_apps",
                "arguments": {}
            }
        }),
    )
    .await;
    assert_eq!(response["error"]["data"]["code"], "SIDECAR_UNAVAILABLE");

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

#[tokio::test]
async fn initialize_registers_the_mcp_client_session_with_the_broker() {
    let socket =
        std::env::temp_dir().join(format!("agi-cua-bridge-init-{}.sock", std::process::id()));
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).expect("bind fake broker");
    let (registered_tx, registered_rx) = tokio::sync::oneshot::channel();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("bridge connection");
        let body = read_frame(&mut stream).await.expect("bridge request frame");
        let request: BridgeRequest = decode_frame(&body).expect("bridge request JSON");
        registered_tx.send(request.command).expect("report command");
        write_frame(
            &mut stream,
            &BridgeResponse::ok(
                request.request_id,
                BridgeResult::Initialized {
                    client_id: "test-client".to_string(),
                    session_id: "test-session".to_string(),
                    state: agi_computer_use::state::ControlState::Ready,
                },
            ),
        )
        .await
        .expect("write broker response");
    });

    let socket = socket.to_string_lossy().into_owned();
    let (mut child, mut stdin, mut stdout) = spawn(&[
        "--uds",
        &socket,
        "--client-id",
        "test-client",
        "--session-id",
        "test-session",
    ]);
    let response = send(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    )
    .await;
    assert_eq!(response["result"]["serverInfo"]["name"], "agi-cua-bridge");

    let command = tokio::time::timeout(Duration::from_secs(5), registered_rx)
        .await
        .expect("broker received registration")
        .expect("registration command");
    assert_eq!(
        command,
        BridgeCommand::InitializeClient {
            client_id: "test-client".to_string(),
            session_id: "test-session".to_string(),
            protocol_fingerprint: Some(PROTOCOL_FINGERPRINT.to_string()),
            capabilities: BRIDGE_CAPABILITIES
                .iter()
                .map(|value| value.to_string())
                .collect(),
        }
    );
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("fake broker exits")
        .unwrap();

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let _ = std::fs::remove_file(socket);
}

#[tokio::test]
async fn tools_call_forwards_the_dsh_proof_from_meta_without_touching_connection_identity() {
    let suffix = Uuid::new_v4().simple().to_string();
    let socket = std::path::PathBuf::from("/tmp").join(format!(
        "agi-br-dsh-{}-{}.sock",
        std::process::id(),
        &suffix[..8]
    ));
    let listener = UnixListener::bind(&socket).expect("bind fake broker");
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.expect("bridge connection");
        let body = read_frame(&mut stream).await.expect("initialize frame");
        let initialize: BridgeRequest = decode_frame(&body).expect("initialize JSON");
        let request_id = initialize.request_id;
        let (client_id, session_id) = match initialize.command {
            BridgeCommand::InitializeClient {
                client_id,
                session_id,
                ..
            } => (client_id, session_id),
            other => panic!("unexpected initialize command: {other:?}"),
        };
        write_frame(
            &mut stream,
            &BridgeResponse::ok(
                request_id,
                BridgeResult::Initialized {
                    client_id,
                    session_id,
                    state: agi_computer_use::state::ControlState::Ready,
                },
            ),
        )
        .await
        .expect("initialize response");

        let body = read_frame(&mut stream).await.expect("tools/call frame");
        let call: BridgeRequest = decode_frame(&body).expect("tools/call JSON");
        let proof = match call.command {
            BridgeCommand::CallTool {
                client_id,
                session_id,
                dsh_call,
                ..
            } => {
                // The bridge's own connection identity is untouched.
                assert_eq!(client_id, "connection-client");
                assert_eq!(session_id, "connection-session");
                dsh_call.expect("proof forwarded from _meta")
            }
            other => panic!("unexpected bridge command: {other:?}"),
        };
        write_frame(
            &mut stream,
            &BridgeResponse::ok(
                call.request_id,
                BridgeResult::ToolResult {
                    content: json!({ "ok": true }),
                },
            ),
        )
        .await
        .expect("tools/call response");
        proof
    });

    let socket = socket.to_string_lossy().into_owned();
    let (mut child, mut stdin, mut stdout) = spawn(&[
        "--uds",
        &socket,
        "--client-id",
        "connection-client",
        "--session-id",
        "connection-session",
    ]);
    let init = send(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 20,
            "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "agi-cua-bridge");

    let call = send(
        &mut stdin,
        &mut stdout,
        json!({
            "jsonrpc": "2.0",
            "id": 21,
            "method": "tools/call",
            "params": {
                "name": "list_apps",
                "arguments": {},
                "_meta": {
                    "agi-mizar/dsh-call": {
                        "identity": {
                            "sessionId": "dsh-session",
                            "turn": 4,
                            "callId": "call-1",
                            "rootCallId": "root-1"
                        },
                        "issuedAtUnixMs": 1_700_000_000_000i64,
                        "nonce": "nonce-1",
                        "mac": "mac-1"
                    }
                }
            }
        }),
    )
    .await;
    assert_eq!(call["result"]["structuredContent"]["ok"], true);

    let proof = tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("fake broker exits")
        .unwrap();
    assert_eq!(proof.identity.session_id, "dsh-session");
    assert_eq!(proof.identity.turn, 4);
    assert_eq!(proof.identity.call_id, "call-1");
    assert_eq!(proof.identity.root_call_id, "root-1");

    drop(stdin);
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
    let _ = std::fs::remove_file(socket);
}
