#[cfg(unix)]
mod unix_bridge {
    use std::collections::HashMap;
    use std::path::PathBuf;
    use std::process::Stdio;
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
    use agi_computer_use::tools::{
        action_tool, agent_tools, TOOL_JS, TOOL_JS_RESET, TOOL_TURN_ENDED,
    };
    use anyhow::{Context, Result};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::unix::OwnedWriteHalf;
    use tokio::net::UnixStream;
    use tokio::process::{Child, ChildStdin, ChildStdout, Command};
    use tokio::signal::unix::{signal, SignalKind};
    use tokio::sync::{oneshot, Mutex};
    use tokio::time::Instant;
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
            self.request_with_timeout(request_id, command, BROKER_TIMEOUT)
                .await
        }

        async fn request_with_timeout(
            &self,
            request_id: String,
            command: BridgeCommand,
            timeout: Duration,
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

            tokio::time::timeout(timeout, receiver)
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

    // -----------------------------------------------------------------
    // Node sandbox runtime (contract §5)
    // -----------------------------------------------------------------

    const DEFAULT_JS_BUDGET: Duration = Duration::from_secs(120);
    const JS_BUDGET_ENV: &str = "AGI_MIZAR_CUA_JS_BUDGET_MS";
    const NODE_ENTRY_ENV: &str = "AGI_MIZAR_CUA_JS_ENTRY";
    const NODE_BIN_ENV: &str = "AGI_MIZAR_NODE_BIN";
    const NODE_ENTRY_NAME: &str = "cua-js/runtime.mjs";
    /// Startup probe: the contract defines no `ready` frame, so a short window
    /// in which the child must stay alive is the handshake. A process that
    /// exits during it is a failed start, not a usable runtime.
    const NODE_STARTUP_PROBE: Duration = Duration::from_millis(150);
    const NODE_TERM_GRACE: Duration = Duration::from_secs(5);
    const NODE_MAX_CONSECUTIVE_FAILURES: u32 = 5;
    const NODE_BACKOFF_START_MS: u64 = 1_000;
    const NODE_BACKOFF_MAX_MS: u64 = 8_000;
    /// `turn_ended` only marks the runtime idle; a reaper reclaims it later.
    const NODE_IDLE_RECLAIM: Duration = Duration::from_secs(300);
    const JS_RESET_TIMEOUT: Duration = Duration::from_secs(30);
    /// Contract §1: 25 000 output tokens. Tokenization is not available in the
    /// bridge, so the cap is 4 ASCII characters per token, documented as such.
    const JS_TEXT_LIMIT_CHARS: usize = 100_000;

    #[derive(Clone, Debug)]
    struct RuntimePaths {
        node: PathBuf,
        entry: PathBuf,
    }

    fn js_budget() -> Duration {
        std::env::var(JS_BUDGET_ENV)
            .ok()
            .and_then(|value| value.trim().parse::<u64>().ok())
            .filter(|millis| *millis > 0)
            .map(Duration::from_millis)
            .unwrap_or(DEFAULT_JS_BUDGET)
    }

    fn discover_node() -> Result<PathBuf, String> {
        if let Ok(value) = std::env::var(NODE_BIN_ENV) {
            let path = PathBuf::from(value.trim());
            if path.is_file() {
                return Ok(path);
            }
            return Err(format!(
                "{NODE_BIN_ENV} is set but {} is not an executable file",
                path.display()
            ));
        }
        if let Some(path) = std::env::var_os("PATH") {
            for directory in std::env::split_paths(&path) {
                let candidate = directory.join("node");
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
        for candidate in [
            "/opt/homebrew/bin/node",
            "/usr/local/bin/node",
            "/usr/bin/node",
        ] {
            let candidate = PathBuf::from(candidate);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        Err(format!("未找到 node：请安装 Node.js 或设置 {NODE_BIN_ENV}"))
    }

    fn discover_entry() -> Result<PathBuf, String> {
        if let Ok(value) = std::env::var(NODE_ENTRY_ENV) {
            let path = PathBuf::from(value.trim());
            if path.is_file() {
                return Ok(path);
            }
            return Err(format!(
                "{NODE_ENTRY_ENV} is set but {} is not a file",
                path.display()
            ));
        }
        let mut candidates = Vec::new();
        if let Ok(executable) = std::env::current_exe() {
            if let Some(directory) = executable.parent() {
                // Packaged app: <app>/Contents/Resources/agi-cua-bridge next to
                // <app>/Contents/Resources/cua-js/runtime.mjs.
                candidates.push(directory.join(NODE_ENTRY_NAME));
                candidates.push(directory.join("../Resources").join(NODE_ENTRY_NAME));
            }
        }
        // Development: cargo test / cargo run from the crate directory.
        candidates.push(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../agi-app/resources")
                .join(NODE_ENTRY_NAME),
        );
        for candidate in candidates {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
        Err(format!(
            "未找到 JS 运行时入口 {NODE_ENTRY_NAME}（可用 {NODE_ENTRY_ENV} 指定绝对路径）"
        ))
    }

    struct JsRuntime {
        paths: Result<RuntimePaths, String>,
        state: Mutex<JsState>,
    }

    #[derive(Default)]
    struct JsState {
        process: Option<NodeProcess>,
        failures: u32,
        failed: bool,
        last_failure: Option<Instant>,
        last_activity: Option<Instant>,
        run_seq: u64,
    }

    enum JsReadError {
        Budget,
        Closed(String),
    }

    struct NodeProcess {
        child: Child,
        stdin: ChildStdin,
        lines: tokio::io::Lines<BufReader<ChildStdout>>,
        stderr: tokio::task::JoinHandle<()>,
    }

    impl Drop for NodeProcess {
        fn drop(&mut self) {
            self.stderr.abort();
        }
    }

    impl NodeProcess {
        async fn spawn(paths: &RuntimePaths) -> Result<Self, CuaError> {
            let mut child = Command::new(&paths.node)
                .arg(&paths.entry)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true)
                .spawn()
                .map_err(|error| {
                    CuaError::sidecar_unavailable(format!(
                        "cannot start node ({}) for {}: {error}",
                        paths.node.display(),
                        paths.entry.display()
                    ))
                })?;
            let stdin = child
                .stdin
                .take()
                .ok_or_else(|| CuaError::sidecar_unavailable("node stdin is not piped"))?;
            let lines = BufReader::new(
                child
                    .stdout
                    .take()
                    .ok_or_else(|| CuaError::sidecar_unavailable("node stdout is not piped"))?,
            )
            .lines();
            let stderr = child
                .stderr
                .take()
                .ok_or_else(|| CuaError::sidecar_unavailable("node stderr is not piped"))?;
            // Node's stderr must never reach the MCP stdout stream, and the
            // pipe must be drained or a chatty runtime would block on writes.
            let stderr = tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    eprintln!("[agi-cua-bridge][cua-js] {line}");
                }
            });
            tokio::time::sleep(NODE_STARTUP_PROBE).await;
            if let Ok(Some(status)) = child.try_wait() {
                stderr.abort();
                return Err(CuaError::sidecar_unavailable(format!(
                    "js runtime exited during startup ({status}); check the entry script"
                )));
            }
            Ok(Self {
                child,
                stdin,
                lines,
                stderr,
            })
        }

        async fn send(&mut self, value: &Value) -> Result<(), CuaError> {
            let line = serde_json::to_string(value).map_err(|error| {
                CuaError::protocol_mismatch(format!("cannot encode a js runtime op: {error}"))
            })?;
            self.stdin
                .write_all(line.as_bytes())
                .await
                .map_err(|error| {
                    CuaError::sidecar_unavailable(format!("js runtime write failed: {error}"))
                })?;
            self.stdin.write_all(b"\n").await.map_err(|error| {
                CuaError::sidecar_unavailable(format!("js runtime write failed: {error}"))
            })?;
            self.stdin.flush().await.map_err(|error| {
                CuaError::sidecar_unavailable(format!("js runtime flush failed: {error}"))
            })?;
            Ok(())
        }
    }

    impl JsState {
        async fn send(&mut self, value: &Value) -> Result<(), CuaError> {
            match self.process.as_mut() {
                Some(process) => process.send(value).await,
                None => Err(CuaError::sidecar_unavailable("js runtime is not running")),
            }
        }

        async fn ensure(&mut self, paths: &RuntimePaths) -> Result<(), CuaError> {
            if self.failed {
                return Err(CuaError::sidecar_unavailable(format!(
                    "js runtime is marked Failed after {} consecutive start failures; call js_reset to retry",
                    self.failures
                )));
            }
            if self.process.is_some() {
                if let Ok(Some(status)) = self
                    .process
                    .as_mut()
                    .expect("checked above")
                    .child
                    .try_wait()
                {
                    self.process = None;
                    self.record_failure();
                    return Err(CuaError::sidecar_unavailable(format!(
                        "js runtime exited before this call ({status})"
                    )));
                }
                return Ok(());
            }
            if let Some(last_failure) = self.last_failure {
                let delay = backoff_for(self.failures);
                let wait = (last_failure + delay).saturating_duration_since(Instant::now());
                if !wait.is_zero() {
                    tokio::time::sleep(wait).await;
                }
            }
            match NodeProcess::spawn(paths).await {
                Ok(process) => {
                    self.process = Some(process);
                    self.failures = 0;
                    self.last_failure = None;
                    Ok(())
                }
                Err(error) => {
                    self.record_failure();
                    Err(error)
                }
            }
        }

        fn record_failure(&mut self) {
            self.failures = self.failures.saturating_add(1);
            self.last_failure = Some(Instant::now());
            if self.failures >= NODE_MAX_CONSECUTIVE_FAILURES {
                self.failed = true;
            }
        }

        fn crash(&mut self) {
            self.process = None;
            self.record_failure();
        }

        async fn next_line(&mut self, deadline: Instant) -> Result<String, JsReadError> {
            let process = match self.process.as_mut() {
                Some(process) => process,
                None => return Err(JsReadError::Closed("js runtime is not running".to_string())),
            };
            match tokio::time::timeout_at(deadline, process.lines.next_line()).await {
                Err(_) => Err(JsReadError::Budget),
                Ok(Ok(Some(line))) => Ok(line),
                Ok(Ok(None)) => Err(JsReadError::Closed(
                    "js runtime closed stdout unexpectedly".to_string(),
                )),
                Ok(Err(error)) => Err(JsReadError::Closed(format!(
                    "js runtime read failed: {error}"
                ))),
            }
        }

        /// SIGTERM, then SIGKILL after the grace period (contract §5).
        async fn terminate(&mut self) {
            let Some(mut process) = self.process.take() else {
                return;
            };
            if let Some(pid) = process.child.id() {
                // SAFETY: `pid` comes from a live child this process owns.
                unsafe {
                    libc::kill(pid as libc::pid_t, libc::SIGTERM);
                }
            }
            if tokio::time::timeout(NODE_TERM_GRACE, process.child.wait())
                .await
                .is_err()
            {
                let _ = process.child.start_kill();
                let _ = process.child.wait().await;
            }
        }
    }

    fn backoff_for(failures: u32) -> Duration {
        let exponent = failures.saturating_sub(1).min(3);
        let millis = NODE_BACKOFF_START_MS
            .saturating_mul(1u64 << exponent)
            .min(NODE_BACKOFF_MAX_MS);
        Duration::from_millis(millis)
    }

    #[derive(Default)]
    struct JsOutput {
        items: Vec<JsItem>,
        value: Option<Value>,
        meta: Option<Value>,
        error: Option<CuaError>,
    }

    enum JsItem {
        Text(String),
        Image { data: String, mime_type: String },
        Audio { data: String, mime_type: String },
    }

    impl JsOutput {
        fn push_text(&mut self, text: String) {
            self.items.push(JsItem::Text(text));
        }

        fn push_media(&mut self, kind: &str, data_url: Option<&str>) {
            let Some(data_url) = data_url else {
                self.push_text(format!("[emit {kind} without a dataUrl was ignored]"));
                return;
            };
            let Some((media_type, data)) = parse_data_url(data_url) else {
                self.push_text(format!(
                    "[emit {kind} was not a data URL and was ignored: {}]",
                    truncate_for_log(data_url)
                ));
                return;
            };
            if kind == "audio" {
                // 文件读出来的 WAV 常被嗅探成 octet-stream；音频一律按 audio/wav 交付，
                // 否则宿主与模型侧都不知道该怎么放。
                let audio_type = if media_type.starts_with("audio/") {
                    media_type.to_string()
                } else {
                    "audio/wav".to_string()
                };
                self.items.push(JsItem::Audio {
                    data: data.to_string(),
                    mime_type: audio_type,
                });
            } else {
                self.items.push(JsItem::Image {
                    data: data.to_string(),
                    mime_type: media_type,
                });
            }
        }
    }

    fn parse_data_url(value: &str) -> Option<(String, &str)> {
        let rest = value.strip_prefix("data:")?;
        let (meta, data) = rest.split_once(',')?;
        if data.is_empty() {
            return None;
        }
        let media_type = meta.split(';').next().unwrap_or(meta).trim();
        let media_type = if media_type.is_empty() {
            "application/octet-stream"
        } else {
            media_type
        };
        Some((media_type.to_string(), data))
    }

    fn truncate_for_log(value: &str) -> String {
        let mut text: String = value.chars().take(80).collect();
        if value.chars().count() > 80 {
            text.push('…');
        }
        text
    }

    fn js_error_from_code(code: &str, message: String) -> CuaError {
        let parsed: Option<CuaErrorCode> =
            serde_json::from_value(Value::String(code.to_string())).ok();
        CuaError::new(parsed.unwrap_or(CuaErrorCode::JsRuntimeError), message)
    }

    impl JsRuntime {
        fn discover() -> Self {
            let paths = discover_node()
                .and_then(|node| discover_entry().map(|entry| RuntimePaths { node, entry }));
            if let Err(message) = &paths {
                eprintln!("agi-cua-bridge: js runtime unavailable: {message}");
            }
            Self {
                paths,
                state: Mutex::new(JsState::default()),
            }
        }

        fn budget(&self) -> Duration {
            js_budget()
        }

        async fn run(&self, code: &str, budget: Duration, context: &CallContext<'_>) -> JsOutput {
            let mut output = JsOutput::default();
            let paths = match &self.paths {
                Ok(paths) => paths.clone(),
                Err(message) => {
                    output.error = Some(CuaError::sidecar_unavailable(message.clone()));
                    return output;
                }
            };
            let mut state = self.state.lock().await;
            if let Err(error) = state.ensure(&paths).await {
                output.error = Some(error);
                return output;
            }
            state.last_activity = Some(Instant::now());
            state.run_seq = state.run_seq.saturating_add(1);
            let run_id = format!("js-{}", state.run_seq);
            let deadline = Instant::now() + budget;
            let request = json!({
                "id": run_id,
                "op": "run",
                "code": code,
                "budgetMs": u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
                // Additive to contract §5: `nodeRepl.requestMeta` needs the DSH
                // identity, and the contract does not carry it on `run` yet.
                "meta": context.request_meta,
            });
            if let Err(error) = state.send(&request).await {
                state.crash();
                output.error = Some(error);
                return output;
            }
            loop {
                let line = match state.next_line(deadline).await {
                    Ok(line) => line,
                    Err(JsReadError::Budget) => {
                        state.terminate().await;
                        output.error = Some(CuaError::budget_exceeded(format!(
                            "js exceeded its {} ms budget and was terminated",
                            budget.as_millis()
                        )));
                        return output;
                    }
                    Err(JsReadError::Closed(message)) => {
                        state.crash();
                        output.error = Some(CuaError::sidecar_unavailable(message));
                        return output;
                    }
                };
                let event: Value = match serde_json::from_str(&line) {
                    Ok(event) => event,
                    Err(error) => {
                        state.crash();
                        output.error = Some(CuaError::protocol_mismatch(format!(
                            "js runtime emitted a non-JSON line: {error}"
                        )));
                        return output;
                    }
                };
                if event.get("id").and_then(Value::as_str) != Some(run_id.as_str()) {
                    // A late reply to reset/turnEnded from an earlier id.
                    continue;
                }
                match event
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "call" => {
                        let method = event
                            .get("method")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_string();
                        let arguments = event.get("args").cloned().unwrap_or(Value::Null);
                        let mut reply = context.dispatch(&method, arguments, deadline).await;
                        if let Some(object) = reply.as_object_mut() {
                            object.insert("id".to_string(), json!(run_id));
                            object.insert("type".to_string(), json!("callResult"));
                        }
                        if let Err(error) = state.send(&reply).await {
                            state.crash();
                            output.error = Some(error);
                            return output;
                        }
                    }
                    "emit" => {
                        let kind = event
                            .get("kind")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        match kind {
                            "text" => output.push_text(
                                event
                                    .get("text")
                                    .and_then(Value::as_str)
                                    .unwrap_or_default()
                                    .to_string(),
                            ),
                            "image" | "audio" => output
                                .push_media(kind, event.get("dataUrl").and_then(Value::as_str)),
                            other => output
                                .push_text(format!("[unsupported emit kind {other} was ignored]")),
                        }
                    }
                    "meta" => {
                        output.meta = event.get("value").cloned();
                    }
                    "elicit" => {
                        // The bridge has no host dialog surface of its own: the
                        // approval dialogs belong to the broker/UI. Contract §4
                        // allows the degraded answer, so the request is declined
                        // deterministically instead of hanging the JS turn.
                        let reply = json!({
                            "id": run_id,
                            "type": "elicitResult",
                            "ok": true,
                            "value": { "action": "decline" },
                        });
                        if let Err(error) = state.send(&reply).await {
                            state.crash();
                            output.error = Some(error);
                            return output;
                        }
                    }
                    "result" => {
                        let ok = event.get("ok").and_then(Value::as_bool).unwrap_or(false);
                        if ok {
                            output.value = event.get("value").cloned().filter(|v| !v.is_null());
                        } else {
                            let code = event
                                .pointer("/error/code")
                                .and_then(Value::as_str)
                                .unwrap_or("JS_RUNTIME_ERROR");
                            let message = event
                                .pointer("/error/message")
                                .and_then(Value::as_str)
                                .unwrap_or("js failed without a message")
                                .to_string();
                            output.error = Some(js_error_from_code(code, message));
                        }
                        state.last_activity = Some(Instant::now());
                        return output;
                    }
                    _ => {}
                }
            }
        }

        /// Clear the sandbox context without killing the runtime (contract §5).
        /// It is also the documented way out of the `Failed` circuit.
        async fn reset(&self) -> Result<(), CuaError> {
            let mut state = self.state.lock().await;
            state.failed = false;
            state.failures = 0;
            state.last_failure = None;
            if state.process.is_none() {
                return Ok(());
            }
            state.last_activity = Some(Instant::now());
            state.run_seq = state.run_seq.saturating_add(1);
            let reset_id = format!("reset-{}", state.run_seq);
            state
                .send(&json!({ "id": reset_id, "op": "reset" }))
                .await?;
            let deadline = Instant::now() + JS_RESET_TIMEOUT;
            loop {
                match state.next_line(deadline).await {
                    Ok(line) => {
                        let Ok(event) = serde_json::from_str::<Value>(&line) else {
                            continue;
                        };
                        if event.get("id").and_then(Value::as_str) != Some(reset_id.as_str()) {
                            continue;
                        }
                        if event.get("type").and_then(Value::as_str) == Some("result") {
                            if event.get("ok").and_then(Value::as_bool).unwrap_or(false) {
                                return Ok(());
                            }
                            state.crash();
                            return Err(CuaError::js_runtime_error(
                                "js runtime could not reset its context",
                            ));
                        }
                    }
                    Err(JsReadError::Budget) => {
                        state.terminate().await;
                        return Err(CuaError::budget_exceeded("js reset timed out"));
                    }
                    Err(JsReadError::Closed(message)) => {
                        state.crash();
                        return Err(CuaError::sidecar_unavailable(message));
                    }
                }
            }
        }

        /// Fire-and-forget turn boundary; the reaper reclaims an idle runtime.
        async fn turn_ended(&self, payload: Value) -> Result<(), CuaError> {
            let mut state = self.state.lock().await;
            if state.process.is_none() {
                return Ok(());
            }
            state.last_activity = Some(Instant::now());
            state.run_seq = state.run_seq.saturating_add(1);
            let op_id = format!("turn-{}", state.run_seq);
            if let Err(error) = state
                .send(&json!({ "id": op_id, "op": "turnEnded", "payload": payload }))
                .await
            {
                state.crash();
                return Err(error);
            }
            Ok(())
        }

        async fn reap_if_idle(self: Arc<Self>) {
            tokio::time::sleep(NODE_IDLE_RECLAIM).await;
            let mut state = self.state.lock().await;
            if state.process.is_some()
                && state
                    .last_activity
                    .is_none_or(|last| last.elapsed() >= NODE_IDLE_RECLAIM)
            {
                state.terminate().await;
            }
        }
    }

    struct CallContext<'a> {
        client: Option<&'a Arc<BridgeClient>>,
        args: &'a SharedArgs,
        request_meta: Value,
    }

    impl CallContext<'_> {
        /// Forward one `cua.<method>()` call to the broker.
        ///
        /// This is the security boundary: a nested call goes through the same
        /// `BridgeCommand::CallTool` path as a direct MCP call, so ownership,
        /// `stateEpoch`/`snapshotId` validation, `STALE_ELEMENT`, the approval
        /// gate, and audit all still apply. What is *not* carried is the outer
        /// `js` DSH proof: its MAC covers the tool name `js` and its identity is
        /// single-use, so a nested action cannot reuse it. The proof is still
        /// validated for the `js` call itself.
        async fn dispatch(&self, method: &str, arguments: Value, deadline: Instant) -> Value {
            let Some(tool) = resolve_action_tool(method) else {
                return call_failure(CuaError::protocol_mismatch(format!(
                    "unknown cua method {method}"
                )));
            };
            let Some(client) = self.client else {
                return call_failure(CuaError::sidecar_unavailable(
                    "no broker is configured for this bridge (dry-run)",
                ));
            };
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return call_failure(CuaError::budget_exceeded(
                    "the js budget ran out before this action could be dispatched",
                ));
            }
            let request_id = client.next_request_id();
            let command = BridgeCommand::CallTool {
                client_id: self.args.client_id.clone(),
                session_id: self.args.session_id.clone(),
                tool: tool.name,
                arguments,
                dsh_call: None,
                via_js: true,
            };
            match client
                .request_with_timeout(request_id, command, remaining)
                .await
            {
                Ok(response) => match (response.error, response.result) {
                    (Some(error), _) => call_failure(error),
                    (None, Some(BridgeResult::ToolResult { content })) => {
                        json!({ "ok": true, "value": content })
                    }
                    (None, Some(other)) => call_failure(CuaError::protocol_mismatch(format!(
                        "broker returned an unexpected result for a nested action: {other:?}"
                    ))),
                    (None, None) => call_failure(CuaError::protocol_mismatch(
                        "broker returned neither result nor error for a nested action",
                    )),
                },
                Err(message) => call_failure(CuaError::sidecar_unavailable(message)),
            }
        }
    }

    /// Contract §3 names the proxy methods in camelCase (`cua.getState`,
    /// `cua.performSecondaryAction`); the broker names the same actions in
    /// snake_case. Both spellings resolve here so the bridge does not depend on
    /// which side normalizes first.
    fn resolve_action_tool(method: &str) -> Option<agi_computer_use::tools::ToolDefinition> {
        if let Some(tool) = action_tool(method) {
            return Some(tool);
        }
        let mut snake = String::with_capacity(method.len() + 4);
        for character in method.chars() {
            if character.is_ascii_uppercase() {
                if !snake.is_empty() {
                    snake.push('_');
                }
                snake.push(character.to_ascii_lowercase());
            } else {
                snake.push(character);
            }
        }
        // Contract §3 spells the state read `cua.getState()` while the internal
        // action is `get_app_state`; every other name converts mechanically.
        match snake.as_str() {
            "get_state" => action_tool("get_app_state"),
            other => action_tool(other),
        }
    }

    fn call_failure(error: CuaError) -> Value {
        json!({ "ok": false, "error": error.agent_payload() })
    }

    fn request_meta(args: &SharedArgs, dsh: Option<&DshCallProof>, mcp_id: &Value) -> Value {
        match dsh {
            Some(proof) => json!({
                "sessionId": proof.identity.session_id.clone(),
                "turnId": proof.identity.turn.to_string(),
                "callId": proof.identity.call_id.clone(),
                "rootCallId": proof.identity.root_call_id.clone(),
            }),
            None => json!({
                "sessionId": args.session_id.clone(),
                "turnId": Value::Null,
                "callId": mcp_id,
                "rootCallId": Value::Null,
            }),
        }
    }

    struct JsArguments {
        code: String,
        title: Option<String>,
    }

    fn parse_js_arguments(arguments: &Value) -> Result<JsArguments, CuaError> {
        let object = arguments
            .as_object()
            .ok_or_else(|| CuaError::protocol_mismatch("js arguments must be a JSON object"))?;
        for key in object.keys() {
            if key != "code" && key != "title" {
                return Err(CuaError::protocol_mismatch(format!(
                    "unknown field(s): {key}"
                )));
            }
        }
        let code = object
            .get("code")
            .and_then(Value::as_str)
            .ok_or_else(|| CuaError::protocol_mismatch("js requires a string `code`"))?;
        if code.trim().is_empty() {
            return Err(CuaError::protocol_mismatch("js `code` must not be empty"));
        }
        let title = match object.get("title") {
            None | Some(Value::Null) => None,
            Some(Value::String(title)) => Some(title.clone()),
            Some(_) => {
                return Err(CuaError::protocol_mismatch("js `title` must be a string"));
            }
        };
        Ok(JsArguments {
            code: code.to_string(),
            title,
        })
    }

    fn render_js_items(items: &[JsItem]) -> Vec<Value> {
        let mut content = Vec::new();
        let mut remaining = JS_TEXT_LIMIT_CHARS;
        for item in items {
            match item {
                JsItem::Text(text) => {
                    if remaining == 0 {
                        continue;
                    }
                    let truncated: String = text.chars().take(remaining).collect();
                    remaining = remaining.saturating_sub(truncated.chars().count());
                    content.push(json!({ "type": "text", "text": truncated }));
                }
                JsItem::Image { data, mime_type } => content.push(json!({
                    "type": "image",
                    "data": data,
                    "mimeType": mime_type,
                })),
                JsItem::Audio { data, mime_type } => content.push(json!({
                    "type": "audio",
                    "data": data,
                    "mimeType": mime_type,
                })),
            }
        }
        if remaining == 0 {
            content.push(json!({
                "type": "text",
                "text": format!("[output truncated at {JS_TEXT_LIMIT_CHARS} characters (~25000 tokens)]"),
            }));
        }
        content
    }

    fn json_value_text(value: &Value) -> String {
        match value {
            Value::String(text) => text.clone(),
            other => serde_json::to_string_pretty(other)
                .unwrap_or_else(|_| "<unserializable result>".to_string()),
        }
    }

    fn js_response(id: Value, output: JsOutput) -> Value {
        let mut content = render_js_items(&output.items);
        let mut result = serde_json::Map::new();
        result.insert("content".to_string(), Value::Array(Vec::new()));
        result.insert("isError".to_string(), Value::Bool(false));
        match &output.error {
            Some(error) => {
                content.push(json!({
                    "type": "text",
                    "text": format!("{}: {}", error.code.as_str(), error.message),
                }));
                result.insert("isError".to_string(), Value::Bool(true));
                result.insert("structuredContent".to_string(), error.agent_payload());
            }
            None => {
                if let Some(value) = &output.value {
                    content.push(json!({ "type": "text", "text": json_value_text(value) }));
                }
                if let Some(meta) = &output.meta {
                    result.insert("_meta".to_string(), meta.clone());
                }
            }
        }
        result.insert("content".to_string(), Value::Array(content));
        json!({ "jsonrpc": "2.0", "id": id, "result": result })
    }

    fn js_error_response(id: Value, error: CuaError, mut output: JsOutput) -> Value {
        if output.error.is_none() {
            output.error = Some(error);
        }
        js_response(id, output)
    }

    async fn handle_js_tool(
        args: &SharedArgs,
        client: Option<Arc<BridgeClient>>,
        js: &Arc<JsRuntime>,
        request: &Value,
        id: Value,
    ) -> Value {
        let params = request.get("params").cloned().unwrap_or(Value::Null);
        let arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let parsed = match parse_js_arguments(&arguments) {
            Ok(parsed) => parsed,
            Err(error) => return js_error_response(id, error, JsOutput::default()),
        };
        let dsh_call = match parse_dsh_call(&params) {
            Ok(proof) => proof,
            Err(message) => {
                return js_error_response(
                    id,
                    CuaError::protocol_mismatch(message),
                    JsOutput::default(),
                )
            }
        };
        // Validate the outer `js` proof once and bind its identity to this
        // bridge connection. Nested `cua.*` calls cannot carry the single-use
        // proof, but they still need the turn scope for the in-conversation
        // preview (session/turn/call identity).
        if let (Some(proof), Some(client)) = (dsh_call.clone(), client.as_ref()) {
            let request_id = client.next_request_id();
            let command = BridgeCommand::AdmitTurnScope {
                client_id: args.client_id.clone(),
                session_id: args.session_id.clone(),
                proof,
            };
            match client
                .request_with_timeout(request_id, command, Duration::from_secs(10))
                .await
            {
                Ok(response) if response.error.is_none() => {}
                Ok(response) => {
                    let error = response
                        .error
                        .unwrap_or_else(|| CuaError::protocol_mismatch("turn scope was refused"));
                    return js_error_response(id, error, JsOutput::default());
                }
                Err(error) => {
                    return js_error_response(
                        id,
                        CuaError::sidecar_unavailable(error),
                        JsOutput::default(),
                    )
                }
            }
        }
        let context = CallContext {
            client: client.as_ref(),
            args,
            request_meta: request_meta(args, dsh_call.as_ref(), &id),
        };
        let budget = js.budget();
        let mut output = js.run(&parsed.code, budget, &context).await;
        // `title` is the UI card's label (contract §1). The bridge is the only
        // place that sees it, so it is echoed in the result `_meta` instead of
        // being silently dropped; `setResponseMeta` wins on a key conflict.
        if let Some(title) = parsed.title {
            let mut meta = output.meta.take().unwrap_or_else(|| json!({}));
            match &mut meta {
                Value::Object(object) => {
                    object
                        .entry("title".to_string())
                        .or_insert(Value::String(title));
                }
                other => {
                    meta = json!({ "title": title, "meta": other });
                }
            }
            output.meta = Some(meta);
        }
        js_response(id, output)
    }

    async fn handle_js_reset(js: &Arc<JsRuntime>, id: Value) -> Value {
        match js.reset().await {
            Ok(()) => json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "content": [{ "type": "text", "text": "运行时已重置" }],
                    "isError": false
                }
            }),
            Err(error) => js_error_response(id, error, JsOutput::default()),
        }
    }

    async fn handle_turn_ended(js: &Arc<JsRuntime>, arguments: Value, id: Value) -> Value {
        let payload = match arguments.as_object() {
            Some(object) => match object.get("hookEventName").and_then(Value::as_str) {
                Some(name) if !name.trim().is_empty() => Value::Object(object.clone()),
                _ => {
                    return js_error_response(
                        id,
                        CuaError::protocol_mismatch("turn_ended requires `hookEventName`"),
                        JsOutput::default(),
                    )
                }
            },
            None => {
                return js_error_response(
                    id,
                    CuaError::protocol_mismatch("turn_ended arguments must be a JSON object"),
                    JsOutput::default(),
                )
            }
        };
        match js.turn_ended(payload).await {
            Ok(()) => {
                let runtime = js.clone();
                tokio::spawn(async move { runtime.reap_if_idle().await });
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": { "content": [], "isError": false }
                })
            }
            Err(error) => js_error_response(id, error, JsOutput::default()),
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
        let js = Arc::new(JsRuntime::discover());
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
                            let js = js.clone();
                            let args = SharedArgs::from(&args);
                            let stdout = stdout.clone();
                            let request_ids = request_ids.clone();
                            let mcp_id_key = id_key(&id);
                            tasks.spawn(async move {
                                let response = handle_request(
                                    &args,
                                    client,
                                    js,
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
        js: Arc<JsRuntime>,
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
                if tool == TOOL_JS {
                    return handle_js_tool(args, client.clone(), &js, &request, id).await;
                }
                if tool == TOOL_JS_RESET {
                    return handle_js_reset(&js, id).await;
                }
                if tool == TOOL_TURN_ENDED {
                    return handle_turn_ended(&js, arguments, id).await;
                }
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
                        via_js: false,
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
    fn camel_case_cua_methods_resolve_to_the_internal_action_table() {
        for method in [
            "getState",
            "getAppState",
            "listApps",
            "performSecondaryAction",
            "setValue",
            "selectText",
            "pressKey",
            "typeText",
        ] {
            let tool = resolve_action_tool(method).unwrap_or_else(|| panic!("{method}"));
            assert!(tool.name.contains('_'), "{method} -> {}", tool.name);
            assert!(agi_computer_use::tools::is_action_tool(&tool.name));
        }
        assert_eq!(
            resolve_action_tool("getState").map(|tool| tool.name),
            Some("get_app_state".to_string())
        );
        assert_eq!(
            resolve_action_tool("click").map(|tool| tool.name),
            Some("click".to_string())
        );
        assert!(resolve_action_tool("rewriteDocumentation").is_none());
        assert!(resolve_action_tool("js").is_none());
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
