#[cfg(unix)]
mod unix_bridge {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    use agi_computer_use::contract::{BRIDGE_CAPABILITIES, PROTOCOL_FINGERPRINT};
    use agi_computer_use::error::{CuaError, CuaErrorCode};
    use agi_computer_use::frame::{decode_frame, read_frame, write_frame};
    use agi_computer_use::protocol::{
        BridgeCommand, BridgeRequest, BridgeResponse, BridgeResult, DshCallProof,
        SidecarUnavailableError,
    };
    use agi_computer_use::tools::agent_tools;
    use anyhow::{Context, Result};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::unix::OwnedWriteHalf;
    use tokio::net::UnixStream;
    use tokio::signal::unix::{signal, SignalKind};
    use tokio::sync::{oneshot, Mutex};
    use uuid::Uuid;

    const BROKER_TIMEOUT: Duration = Duration::from_secs(75);
    const MCP_PROTOCOL_VERSION: &str = "2024-11-05";
    /// The only MCP metadata key this bridge reads. The bridge never derives a
    /// DSH identity from its own random client/session, and never stores one.
    const DSH_CALL_META_KEY: &str = "agi-mizar/dsh-call";

    type PendingResponses =
        Arc<Mutex<HashMap<String, oneshot::Sender<Result<BridgeResponse, String>>>>>;

    #[derive(Debug)]
    struct Args {
        uds: Option<PathBuf>,
        client_id: Option<String>,
        session_id: Option<String>,
        dry_run: bool,
    }

    impl Args {
        fn parse() -> Result<Self> {
            let mut args = std::env::args().skip(1);
            let mut parsed = Self {
                uds: None,
                client_id: None,
                session_id: None,
                dry_run: false,
            };
            while let Some(arg) = args.next() {
                match arg.as_str() {
                    "--uds" => {
                        parsed.uds =
                            Some(PathBuf::from(args.next().context("--uds requires a path")?));
                    }
                    "--client-id" => {
                        parsed.client_id =
                            Some(args.next().context("--client-id requires a value")?);
                    }
                    "--session-id" => {
                        parsed.session_id =
                            Some(args.next().context("--session-id requires a value")?);
                    }
                    "--dry-run" => parsed.dry_run = true,
                    "-h" | "--help" => {
                        eprintln!(
                            "usage: agi-cua-bridge --uds <path> --client-id <id> --session-id <id|auto>\n\
       agi-cua-bridge --dry-run"
                        );
                        std::process::exit(0);
                    }
                    other => anyhow::bail!("unknown argument {other}"),
                }
            }
            if !parsed.dry_run {
                if parsed.uds.is_none() {
                    anyhow::bail!("--uds is required unless --dry-run is set");
                }
                if parsed
                    .client_id
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
                {
                    anyhow::bail!("--client-id is required unless --dry-run is set");
                }
                if parsed
                    .session_id
                    .as_deref()
                    .unwrap_or_default()
                    .trim()
                    .is_empty()
                {
                    anyhow::bail!("--session-id is required unless --dry-run is set");
                }
            }
            if parsed.session_id.as_deref() == Some("auto") {
                parsed.session_id = Some(Uuid::new_v4().to_string());
            }
            Ok(parsed)
        }
    }

    #[derive(Clone)]
    struct BridgeConnection {
        writer: Arc<Mutex<OwnedWriteHalf>>,
        pending: PendingResponses,
    }

    struct BridgeClient {
        uds: PathBuf,
        connection: Mutex<Option<BridgeConnection>>,
        next_request: AtomicU64,
    }

    impl BridgeClient {
        fn new(uds: PathBuf) -> Self {
            Self {
                uds,
                connection: Mutex::new(None),
                next_request: AtomicU64::new(1),
            }
        }

        fn next_request_id(&self) -> String {
            format!(
                "bridge-{}",
                self.next_request.fetch_add(1, Ordering::SeqCst)
            )
        }

        async fn request(
            &self,
            request_id: String,
            command: BridgeCommand,
        ) -> Result<BridgeResponse, String> {
            let connection = self.connection().await?;
            let request = BridgeRequest::new(request_id.clone(), command);
            let (responder, receiver) = oneshot::channel();
            connection
                .pending
                .lock()
                .await
                .insert(request_id.clone(), responder);

            {
                let mut writer = connection.writer.lock().await;
                if let Err(error) = write_frame(&mut *writer, &request).await {
                    connection.pending.lock().await.remove(&request_id);
                    return Err(format!("cannot write broker request: {error}"));
                }
            }

            tokio::time::timeout(BROKER_TIMEOUT, receiver)
                .await
                .map_err(|_| "timed out waiting for broker response".to_string())?
                .map_err(|_| "broker connection closed before replying".to_string())?
        }

        async fn cancel(&self, target_request_id: String) -> Result<(), String> {
            let connection = self.connection().await?;
            let request_id = self.next_request_id();
            let request = BridgeRequest::new(
                request_id,
                BridgeCommand::CancelCall {
                    request_id: target_request_id,
                },
            );
            let mut writer = connection.writer.lock().await;
            write_frame(&mut *writer, &request)
                .await
                .map_err(|error| format!("cannot write broker cancellation: {error}"))
        }

        async fn connection(&self) -> Result<BridgeConnection, String> {
            let mut slot = self.connection.lock().await;
            if let Some(connection) = slot.as_ref() {
                return Ok(connection.clone());
            }

            let stream = tokio::time::timeout(BROKER_TIMEOUT, UnixStream::connect(&self.uds))
                .await
                .map_err(|_| "timed out connecting to broker".to_string())?
                .map_err(|error| format!("cannot connect to broker: {error}"))?;
            let (mut reader, writer) = stream.into_split();
            let pending: PendingResponses = Arc::new(Mutex::new(HashMap::new()));
            let reader_pending = pending.clone();
            tokio::spawn(async move {
                loop {
                    let body = match read_frame(&mut reader).await {
                        Ok(body) => body,
                        Err(_) => break,
                    };
                    let response: BridgeResponse = match decode_frame(&body) {
                        Ok(response) => response,
                        Err(_) => continue,
                    };
                    if let Some(sender) = reader_pending.lock().await.remove(&response.request_id) {
                        let _ = sender.send(Ok(response));
                    }
                }
                let mut pending = reader_pending.lock().await;
                for (_, sender) in pending.drain() {
                    let _ = sender.send(Err("broker connection closed".to_string()));
                }
            });

            let connection = BridgeConnection {
                writer: Arc::new(Mutex::new(writer)),
                pending,
            };
            *slot = Some(connection.clone());
            Ok(connection)
        }
    }

    pub async fn main() -> Result<()> {
        let args = Args::parse()?;
        let client = (!args.dry_run).then(|| {
            BridgeClient::new(
                args.uds
                    .clone()
                    .expect("validated non-dry-run broker UDS path"),
            )
        });
        let client = client.map(Arc::new);
        let request_ids = Arc::new(Mutex::new(HashMap::<String, String>::new()));
        let stdout = Arc::new(Mutex::new(tokio::io::stdout()));
        let mut lines = BufReader::new(tokio::io::stdin()).lines();
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sigint = signal(SignalKind::interrupt())?;
        let mut tasks = tokio::task::JoinSet::new();

        loop {
            tokio::select! {
                line = lines.next_line() => {
                    match line? {
                        Some(line) => {
                            if line.trim().is_empty() {
                                continue;
                            }
                            let request: Value = match serde_json::from_str(&line) {
                                Ok(request) => request,
                                Err(error) => {
                                    write_protocol_line(
                                        &stdout,
                                        rpc_error(
                                            Value::Null,
                                            -32700,
                                            format!("parse error: {error}"),
                                            json!({ "code": "PROTOCOL_MISMATCH" }),
                                        ),
                                    )
                                    .await?;
                                    continue;
                                }
                            };
                            if request.get("method").and_then(Value::as_str)
                                == Some("notifications/cancelled")
                            {
                                if let (Some(client), Some(target)) = (
                                    client.as_ref(),
                                    cancelled_broker_request(&request, &request_ids).await,
                                ) {
                                    let _ = client.cancel(target).await;
                                }
                                continue;
                            }
                            let Some(id) = request.get("id").cloned() else {
                                continue;
                            };
                            let broker_request_id = client
                                .as_ref()
                                .map(|client| client.next_request_id());
                            if let Some(broker_request_id) = broker_request_id.as_ref() {
                                request_ids
                                    .lock()
                                    .await
                                    .insert(id_key(&id), broker_request_id.clone());
                            }
                            let client = client.clone();
                            let args = SharedArgs::from(&args);
                            let stdout = stdout.clone();
                            let request_ids = request_ids.clone();
                            let mcp_id_key = id_key(&id);
                            tasks.spawn(async move {
                                let response = handle_request(
                                    &args,
                                    client,
                                    request,
                                    id,
                                    broker_request_id,
                                )
                                .await;
                                let _ = write_protocol_line(&stdout, response).await;
                                request_ids.lock().await.remove(&mcp_id_key);
                            });
                        }
                        None => break,
                    }
                }
                _ = sigterm.recv() => break,
                _ = sigint.recv() => break,
                _ = tasks.join_next(), if !tasks.is_empty() => {}
            }
        }
        tasks.abort_all();
        while tasks.join_next().await.is_some() {}
        Ok(())
    }

    #[derive(Clone)]
    struct SharedArgs {
        client_id: String,
        session_id: String,
        dry_run: bool,
    }

    impl From<&Args> for SharedArgs {
        fn from(args: &Args) -> Self {
            Self {
                client_id: args.client_id.clone().unwrap_or_default(),
                session_id: args.session_id.clone().unwrap_or_default(),
                dry_run: args.dry_run,
            }
        }
    }

    async fn handle_request(
        args: &SharedArgs,
        client: Option<Arc<BridgeClient>>,
        request: Value,
        id: Value,
        broker_request_id: Option<String>,
    ) -> Value {
        let method = request
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        match method {
            "initialize" => {
                let requested_version = request
                    .get("params")
                    .and_then(|params| params.get("protocolVersion"))
                    .and_then(Value::as_str)
                    .unwrap_or(MCP_PROTOCOL_VERSION);
                if args.dry_run {
                    return mcp_initialize_result(id, requested_version);
                }
                match broker_call(
                    client.as_ref(),
                    broker_request_id,
                    BridgeCommand::InitializeClient {
                        client_id: args.client_id.clone(),
                        session_id: args.session_id.clone(),
                        protocol_fingerprint: Some(PROTOCOL_FINGERPRINT.to_string()),
                        capabilities: BRIDGE_CAPABILITIES
                            .iter()
                            .map(|capability| (*capability).to_string())
                            .collect(),
                    },
                )
                .await
                {
                    Ok(response) if response.error.is_some() => {
                        bridge_response_to_rpc(id, response)
                    }
                    Ok(response) => match response.result {
                        Some(BridgeResult::Initialized { .. }) => {
                            mcp_initialize_result(id, requested_version)
                        }
                        Some(other) => rpc_error(
                            id,
                            -32010,
                            "broker returned an unexpected result for initialize".to_string(),
                            json!({ "code": "PROTOCOL_MISMATCH", "result": other }),
                        ),
                        None => rpc_error(
                            id,
                            -32010,
                            "broker returned neither result nor error".to_string(),
                            json!({ "code": "PROTOCOL_MISMATCH" }),
                        ),
                    },
                    Err(error) => sidecar_unavailable_rpc(id, error),
                }
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": id, "result": {} }),
            "tools/list" => {
                if args.dry_run {
                    json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": { "tools": agent_tools() }
                    })
                } else {
                    match broker_call(client.as_ref(), broker_request_id, BridgeCommand::ListTools)
                        .await
                    {
                        Ok(response) => bridge_response_to_rpc(id, response),
                        Err(error) => sidecar_unavailable_rpc(id, error),
                    }
                }
            }
            "tools/call" => {
                let params = request.get("params").cloned().unwrap_or(Value::Null);
                let Some(tool) = params.get("name").and_then(Value::as_str) else {
                    return rpc_error(
                        id,
                        -32602,
                        "tools/call requires params.name".to_string(),
                        json!({ "code": "PROTOCOL_MISMATCH" }),
                    );
                };
                let arguments = params
                    .get("arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let dsh_call = match parse_dsh_call(&params) {
                    Ok(proof) => proof,
                    Err(message) => {
                        return rpc_error(
                            id,
                            -32602,
                            message,
                            json!({ "code": "PROTOCOL_MISMATCH" }),
                        );
                    }
                };
                if args.dry_run {
                    return sidecar_unavailable_rpc(id, "dry-run has no broker daemon".to_string());
                }
                match broker_call(
                    client.as_ref(),
                    broker_request_id,
                    BridgeCommand::CallTool {
                        client_id: args.client_id.clone(),
                        session_id: args.session_id.clone(),
                        tool: tool.to_string(),
                        arguments,
                        dsh_call,
                    },
                )
                .await
                {
                    Ok(response) => bridge_response_to_rpc(id, response),
                    Err(error) => sidecar_unavailable_rpc(id, error),
                }
            }
            other => rpc_error(
                id,
                -32601,
                format!("unknown method {other}"),
                json!({ "code": "PROTOCOL_MISMATCH" }),
            ),
        }
    }

    /// Read the proof only from MCP `params._meta["agi-mizar/dsh-call"]`.
    /// A missing key is a legacy call; a present-but-malformed value is an
    /// explicit protocol error rather than a silently unscoped call.
    fn parse_dsh_call(params: &Value) -> Result<Option<DshCallProof>, String> {
        let Some(value) = params
            .get("_meta")
            .and_then(|meta| meta.get(DSH_CALL_META_KEY))
        else {
            return Ok(None);
        };
        serde_json::from_value(value.clone())
            .map(Some)
            .map_err(|error| format!("invalid {DSH_CALL_META_KEY}: {error}"))
    }

    async fn broker_call(
        client: Option<&Arc<BridgeClient>>,
        request_id: Option<String>,
        command: BridgeCommand,
    ) -> Result<BridgeResponse, String> {
        let client = client.ok_or_else(|| "broker UDS is not configured".to_string())?;
        let request_id = request_id.ok_or_else(|| "missing broker request id".to_string())?;
        client.request(request_id, command).await
    }

    async fn cancelled_broker_request(
        request: &Value,
        request_ids: &Arc<Mutex<HashMap<String, String>>>,
    ) -> Option<String> {
        let mcp_id = request
            .get("params")
            .and_then(|params| params.get("requestId"))?;
        request_ids.lock().await.remove(&id_key(mcp_id))
    }

    fn id_key(id: &Value) -> String {
        serde_json::to_string(id).unwrap_or_else(|_| "null".to_string())
    }

    fn mcp_initialize_result(id: Value, protocol_version: &str) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": protocol_version,
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "agi-cua-bridge",
                    "version": env!("CARGO_PKG_VERSION")
                }
            }
        })
    }

    fn bridge_response_to_rpc(id: Value, response: BridgeResponse) -> Value {
        if let Some(error) = response.error {
            return cua_error_rpc(id, error);
        }
        match response.result {
            Some(BridgeResult::Ack) => {
                json!({ "jsonrpc": "2.0", "id": id, "result": {} })
            }
            Some(BridgeResult::Tools { tools }) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tools }
            }),
            Some(BridgeResult::ToolResult { content })
                if content.get("content").is_some_and(Value::is_array) =>
            {
                json!({ "jsonrpc": "2.0", "id": id, "result": content })
            }
            Some(BridgeResult::ToolResult { content }) => {
                let text =
                    serde_json::to_string(&content).unwrap_or_else(|_| "{\"ok\":true}".to_string());
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "structuredContent": content,
                        "isError": false
                    }
                })
            }
            Some(BridgeResult::ApprovalRequired { approval_id }) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{
                        "type": "text",
                        "text": "Computer Use approval is required"
                    }],
                    "structuredContent": {
                        "status": "approvalRequired",
                        "approvalId": approval_id
                    },
                    "isError": false
                }
            }),
            Some(other) => rpc_error(
                id,
                -32010,
                "broker returned an unexpected result for this MCP method".to_string(),
                json!({ "code": "PROTOCOL_MISMATCH", "result": other }),
            ),
            None => rpc_error(
                id,
                -32010,
                "broker returned neither result nor error".to_string(),
                json!({ "code": "PROTOCOL_MISMATCH" }),
            ),
        }
    }

    #[test]
    fn dsh_proof_is_read_only_from_the_documented_meta_key() {
        let proof = json!({
            "identity": {
                "sessionId": "dsh-session",
                "turn": 2,
                "callId": "call-1",
                "rootCallId": "root-1"
            },
            "issuedAtUnixMs": 1_700_000_000_000i64,
            "nonce": "nonce-1",
            "mac": "mac-1"
        });
        let parsed = parse_dsh_call(&json!({ "_meta": { "agi-mizar/dsh-call": proof } }))
            .expect("valid metadata");
        let parsed = parsed.expect("scoped call");
        assert_eq!(parsed.identity.session_id, "dsh-session");
        assert_eq!(parsed.identity.turn, 2);

        assert!(parse_dsh_call(&json!({})).unwrap().is_none());
        assert!(parse_dsh_call(&json!({
            "_meta": { "agi-mizar/dsh-call": { "identity": {} } }
        }))
        .is_err());
        assert!(parse_dsh_call(&json!({
            "_meta": { "agi-mizar/dsh-call": proof },
            "arguments": {}
        }))
        .unwrap()
        .is_some());
    }

    #[test]
    fn sidecar_image_remains_an_mcp_image_content_item() {
        let content = json!({
            "content": [{ "type": "image", "data": "aW1hZ2U=", "mimeType": "image/jpeg" }],
            "structuredContent": { "stateEpoch": 3, "snapshotId": "snapshot-3" },
            "isError": false
        });
        let response = BridgeResponse::ok(
            "bridge-1",
            BridgeResult::ToolResult {
                content: content.clone(),
            },
        );
        assert_eq!(
            bridge_response_to_rpc(json!(1), response)["result"],
            content
        );
    }

    fn cua_error_rpc(id: Value, error: CuaError) -> Value {
        rpc_error(
            id,
            -32010,
            error.message.clone(),
            json!({ "code": error.code, "message": error.message }),
        )
    }

    fn sidecar_unavailable_rpc(id: Value, message: String) -> Value {
        let data = SidecarUnavailableError::new(message.clone());
        rpc_error(
            id,
            -32011,
            message,
            serde_json::to_value(data).unwrap_or_else(|_| {
                json!({ "code": CuaErrorCode::SidecarUnavailable, "message": "broker unavailable" })
            }),
        )
    }

    fn rpc_error(id: Value, code: i64, message: String, data: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": code,
                "message": message,
                "data": data
            }
        })
    }

    async fn write_protocol_line(
        stdout: &Arc<Mutex<tokio::io::Stdout>>,
        value: Value,
    ) -> Result<()> {
        let mut stdout = stdout.lock().await;
        let line = serde_json::to_string(&value)?;
        stdout.write_all(line.as_bytes()).await?;
        stdout.write_all(b"\n").await?;
        stdout.flush().await?;
        Ok(())
    }
}

#[cfg(unix)]
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    unix_bridge::main().await
}

#[cfg(not(unix))]
fn main() {
    eprintln!("agi-cua-bridge requires Unix domain sockets");
    std::process::exit(1);
}
