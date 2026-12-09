use serde::de::Error as DeError;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use crate::error::{CuaError, CuaErrorCode};
use crate::state::{BrokerSnapshot, ClientSessionKey, ControlState};
use crate::tools::ToolDefinition;

fn non_empty_id<'de, D>(deserializer: D) -> Result<String, D::Error>
where
    D: Deserializer<'de>,
{
    let value = String::deserialize(deserializer)?;
    if value.trim().is_empty() {
        return Err(D::Error::custom("id must not be empty"));
    }
    Ok(value)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeRequest {
    #[serde(deserialize_with = "non_empty_id")]
    pub request_id: String,
    pub command: BridgeCommand,
}

impl BridgeRequest {
    pub fn new(request_id: impl Into<String>, command: BridgeCommand) -> Self {
        Self {
            request_id: request_id.into(),
            command,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum BridgeCommand {
    InitializeClient {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "protocolFingerprint", default)]
        protocol_fingerprint: Option<String>,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    ListTools,
    CallTool {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        tool: String,
        #[serde(default)]
        arguments: Value,
        /// Optional DSH invocation proof. The bridge copies it from MCP
        /// `params._meta["agi-mizar/dsh-call"]`; it never invents one.
        #[serde(rename = "dshCall", default, skip_serializing_if = "Option::is_none")]
        dsh_call: Option<DshCallProof>,
        /// True only for a call made from inside the model's `js` code. Nested
        /// calls have no proof of their own and inherit the turn scope the
        /// bridge admitted for the outer `js` call.
        #[serde(rename = "viaJs", default)]
        via_js: bool,
    },
    /// Validate the outer `js` proof once and remember its identity for this
    /// bridge connection. Nested `cua.*` calls cannot reuse the single-use
    /// proof, but they still need the turn's session/call identity so the broker
    /// can register a scoped activity (and therefore an in-conversation preview).
    AdmitTurnScope {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        proof: DshCallProof,
    },
    CancelCall {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    GetSnapshot,
    ResolveApproval {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "approvalId")]
        approval_id: String,
        decision: ApprovalDecision,
    },
    Pause {
        #[serde(default)]
        reason: Option<String>,
    },
    Resume {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
    },
    Takeover {
        #[serde(default)]
        reason: Option<String>,
    },
    Stop {
        #[serde(default)]
        reason: Option<String>,
    },
}

impl<'de> Deserialize<'de> for BridgeCommand {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let value = Value::deserialize(deserializer)?;
        let object = value
            .as_object()
            .ok_or_else(|| D::Error::custom("command must be an object"))?;
        let kind = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or_else(|| D::Error::custom("command.type is required"))?;
        let allowed: &[&str] = match kind {
            "initializeClient" => &[
                "type",
                "clientId",
                "sessionId",
                "protocolFingerprint",
                "capabilities",
            ],
            "listTools" => &["type"],
            "callTool" => &[
                "type",
                "clientId",
                "sessionId",
                "tool",
                "arguments",
                "dshCall",
                "viaJs",
            ],
            "admitTurnScope" => &["type", "clientId", "sessionId", "proof"],
            "cancelCall" => &["type", "requestId"],
            "getSnapshot" => &["type"],
            "resolveApproval" => &["type", "clientId", "sessionId", "approvalId", "decision"],
            "pause" => &["type", "reason"],
            "resume" => &["type", "clientId", "sessionId"],
            "takeover" => &["type", "reason"],
            "stop" => &["type", "reason"],
            _ => return Err(D::Error::custom(format!("unknown command type `{kind}`"))),
        };
        if let Some(field) = object
            .keys()
            .find(|field| !allowed.contains(&field.as_str()))
        {
            return Err(D::Error::custom(format!("unknown field `{field}`")));
        }
        let command = RawBridgeCommand::deserialize(value).map_err(D::Error::custom)?;
        Ok(command.into())
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum RawBridgeCommand {
    InitializeClient {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "protocolFingerprint", default)]
        protocol_fingerprint: Option<String>,
        #[serde(default)]
        capabilities: Vec<String>,
    },
    ListTools,
    CallTool {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        tool: String,
        #[serde(default)]
        arguments: Value,
        #[serde(rename = "dshCall", default)]
        dsh_call: Option<DshCallProof>,
        #[serde(rename = "viaJs", default)]
        via_js: bool,
    },
    AdmitTurnScope {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        proof: DshCallProof,
    },
    CancelCall {
        #[serde(rename = "requestId")]
        request_id: String,
    },
    GetSnapshot,
    ResolveApproval {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        #[serde(rename = "approvalId")]
        approval_id: String,
        decision: ApprovalDecision,
    },
    Pause {
        #[serde(default)]
        reason: Option<String>,
    },
    Resume {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
    },
    Takeover {
        #[serde(default)]
        reason: Option<String>,
    },
    Stop {
        #[serde(default)]
        reason: Option<String>,
    },
}

impl From<RawBridgeCommand> for BridgeCommand {
    fn from(command: RawBridgeCommand) -> Self {
        match command {
            RawBridgeCommand::InitializeClient {
                client_id,
                session_id,
                protocol_fingerprint,
                capabilities,
            } => Self::InitializeClient {
                client_id,
                session_id,
                protocol_fingerprint,
                capabilities,
            },
            RawBridgeCommand::ListTools => Self::ListTools,
            RawBridgeCommand::CallTool {
                client_id,
                session_id,
                tool,
                arguments,
                dsh_call,
                via_js,
            } => Self::CallTool {
                client_id,
                session_id,
                tool,
                arguments,
                dsh_call,
                via_js,
            },
            RawBridgeCommand::AdmitTurnScope {
                client_id,
                session_id,
                proof,
            } => Self::AdmitTurnScope {
                client_id,
                session_id,
                proof,
            },
            RawBridgeCommand::CancelCall { request_id } => Self::CancelCall { request_id },
            RawBridgeCommand::GetSnapshot => Self::GetSnapshot,
            RawBridgeCommand::ResolveApproval {
                client_id,
                session_id,
                approval_id,
                decision,
            } => Self::ResolveApproval {
                client_id,
                session_id,
                approval_id,
                decision,
            },
            RawBridgeCommand::Pause { reason } => Self::Pause { reason },
            RawBridgeCommand::Resume {
                client_id,
                session_id,
            } => Self::Resume {
                client_id,
                session_id,
            },
            RawBridgeCommand::Takeover { reason } => Self::Takeover { reason },
            RawBridgeCommand::Stop { reason } => Self::Stop { reason },
        }
    }
}

impl BridgeCommand {
    pub fn claimed_owner(&self) -> Option<ClientSessionKey> {
        match self {
            Self::InitializeClient {
                client_id,
                session_id,
                ..
            }
            | Self::CallTool {
                client_id,
                session_id,
                ..
            }
            | Self::ResolveApproval {
                client_id,
                session_id,
                ..
            }
            | Self::Resume {
                client_id,
                session_id,
            } => Some(ClientSessionKey::new(client_id, session_id)),
            _ => None,
        }
    }

    pub fn is_bridge_visible(&self) -> bool {
        matches!(
            self,
            Self::InitializeClient { .. }
                | Self::ListTools
                | Self::CallTool { .. }
                | Self::AdmitTurnScope { .. }
                | Self::CancelCall { .. }
        )
    }

    pub fn is_host_control(&self) -> bool {
        matches!(
            self,
            Self::GetSnapshot
                | Self::ResolveApproval { .. }
                | Self::Pause { .. }
                | Self::Resume { .. }
                | Self::Takeover { .. }
                | Self::Stop { .. }
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalDecision {
    Approved,
    Denied,
}

/// The DSH invocation a Computer Use call belongs to.
///
/// This is deliberately separate from [`ClientSessionKey`]: the bridge still
/// registers a random client/session pair per connection, while the DSH identity
/// comes only from a proof minted by the core. A turn may issue a root call and
/// nested calls; `call_id` names this call and `root_call_id` names the turn's
/// root, so two turns never share an activity slot.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshCallIdentity {
    pub session_id: String,
    pub turn: u64,
    pub call_id: String,
    pub root_call_id: String,
}

/// A core-signed claim that this bridge call belongs to a DSH invocation.
///
/// The broker validates the identity shape, freshness, and one-time nonce; the
/// core owns the MAC key and the authoritative clock, so only the injected
/// [`crate::DshCallProofVerifier`] can declare `mac` valid.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshCallProof {
    pub identity: DshCallIdentity,
    pub issued_at_unix_ms: i64,
    pub nonce: String,
    pub mac: String,
}

impl std::fmt::Debug for DshCallProof {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DshCallProof")
            .field("identity", &self.identity)
            .field("issued_at_unix_ms", &self.issued_at_unix_ms)
            .field("nonce", &"[redacted]")
            .field("mac", &"[redacted]")
            .finish()
    }
}

/// Per-call lifecycle exposed to the DSH UI. It tracks one identity only; it is
/// never global broker state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DshCallPhase {
    AwaitingApproval,
    Running,
    Completed,
    Failed,
    Takeover,
    Paused,
}

/// Where the Agent acted inside the approved window, normalized to `0..=1`.
///
/// The broker derives it from the same screenshot geometry it validates for
/// coordinate input. Both components are finite and clamped into the window,
/// so the picture-in-picture can multiply them by the card size without a
/// second unit conversion. It is carried only while the call that produced it
/// is still running.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshCallPointer {
    pub x: f64,
    pub y: f64,
}

impl DshCallPointer {
    /// A window-relative point clamped into the window.
    ///
    /// Returns `None` instead of guessing when either component is not finite,
    /// so a malformed argument can never become a drawable pointer.
    pub fn normalized(x: f64, y: f64) -> Option<Self> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        Some(Self {
            x: x.clamp(0.0, 1.0),
            y: y.clamp(0.0, 1.0),
        })
    }

    /// Both components are finite and inside `0..=1`, so the UI can draw it.
    pub fn is_normalized(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && (0.0..=1.0).contains(&self.x)
            && (0.0..=1.0).contains(&self.y)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshCallActivity {
    pub identity: DshCallIdentity,
    /// Random bridge connection that carried the verified proof. It is not the
    /// DSH session id and is only a public correlation key.
    pub bridge_owner: ClientSessionKey,
    pub tool: String,
    pub phase: DshCallPhase,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub percent: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_bundle_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    /// Only present while a coordinate-bearing call is running; settled calls
    /// never carry it, so no stale arrow is drawn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer: Option<DshCallPointer>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DshCallActivitySnapshot {
    pub state: ControlState,
    pub state_epoch: u64,
    pub control_owner: Option<ClientSessionKey>,
    pub input_lease: Option<ClientSessionKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_owner: Option<ClientSessionKey>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_identity: Option<DshCallIdentity>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actionable_approval_id: Option<String>,
    pub activities: Vec<DshCallActivity>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeResponse {
    #[serde(deserialize_with = "non_empty_id")]
    pub request_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<BridgeResult>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<CuaError>,
}

impl BridgeResponse {
    pub fn ok(request_id: impl Into<String>, result: BridgeResult) -> Self {
        Self {
            request_id: request_id.into(),
            result: Some(result),
            error: None,
        }
    }

    pub fn err(request_id: impl Into<String>, error: CuaError) -> Self {
        Self {
            request_id: request_id.into(),
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum BridgeResult {
    Ack,
    Initialized {
        #[serde(rename = "clientId")]
        client_id: String,
        #[serde(rename = "sessionId")]
        session_id: String,
        state: ControlState,
    },
    Tools {
        tools: Vec<ToolDefinition>,
    },
    ToolResult {
        content: Value,
    },
    Snapshot {
        snapshot: Box<BrokerSnapshot>,
    },
    ApprovalRequired {
        #[serde(rename = "approvalId")]
        approval_id: String,
    },
    StateChanged {
        state: ControlState,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BridgeEvent {
    #[serde(deserialize_with = "non_empty_id")]
    pub event_id: String,
    pub event: BridgeEventKind,
}

impl BridgeEvent {
    pub fn new(event_id: impl Into<String>, event: BridgeEventKind) -> Self {
        Self {
            event_id: event_id.into(),
            event,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub enum BridgeEventKind {
    StatusChanged { status: StatusChangedEvent },
    ApprovalRequested { approval: ApprovalRequestedEvent },
    ToolProgress { progress: ToolProgressEvent },
    ToolCompleted { completed: ToolCompletedEvent },
    Frame { frame: FrameEvent },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct StatusChangedEvent {
    pub state: ControlState,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ApprovalRequestedEvent {
    pub approval_id: String,
    pub client_id: String,
    pub session_id: String,
    pub app_bundle_id: Option<String>,
    pub window_id: Option<String>,
    pub tool: String,
    pub action_digest: String,
    pub created_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolProgressEvent {
    pub tool: String,
    pub message: String,
    pub percent: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ToolCompletedEvent {
    pub tool: String,
    pub ok: bool,
    pub error: Option<CuaError>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FrameEvent {
    /// Approved window this frame claims to show. Empty never matches a grant.
    #[serde(default)]
    pub window_id: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub encoding: String,
    /// JPEG bytes. The sidecar sends base64; tests and older frames send a byte array.
    #[serde(deserialize_with = "bytes_from_json")]
    pub data: Vec<u8>,
}

fn bytes_from_json<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
where
    D: Deserializer<'de>,
{
    struct Bytes;

    impl<'de> serde::de::Visitor<'de> for Bytes {
        type Value = Vec<u8>;

        fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
            formatter.write_str("a byte array or a base64 string")
        }

        fn visit_seq<A>(self, mut seq: A) -> Result<Vec<u8>, A::Error>
        where
            A: serde::de::SeqAccess<'de>,
        {
            let mut out = Vec::new();
            while let Some(byte) = seq.next_element::<u64>()? {
                let byte = u8::try_from(byte)
                    .map_err(|_| A::Error::custom("frame byte is outside 0..=255"))?;
                out.push(byte);
            }
            Ok(out)
        }

        fn visit_str<E>(self, value: &str) -> Result<Vec<u8>, E>
        where
            E: DeError,
        {
            decode_base64(value).map_err(|_| E::custom("frame data is not valid base64"))
        }

        fn visit_string<E>(self, value: String) -> Result<Vec<u8>, E>
        where
            E: DeError,
        {
            self.visit_str(&value)
        }
    }

    deserializer.deserialize_any(Bytes)
}

fn decode_base64(input: &str) -> Result<Vec<u8>, ()> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let mut out = Vec::with_capacity(input.len() * 3 / 4);
    let mut buffer = [0u8; 4];
    let mut filled = 0usize;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            break;
        }
        buffer[filled] = value(byte).ok_or(())?;
        filled += 1;
        if filled == 4 {
            out.push((buffer[0] << 2) | (buffer[1] >> 4));
            out.push((buffer[1] << 4) | (buffer[2] >> 2));
            out.push((buffer[2] << 6) | buffer[3]);
            filled = 0;
        }
    }
    match filled {
        0 => Ok(out),
        1 => Err(()),
        2 => {
            out.push((buffer[0] << 2) | (buffer[1] >> 4));
            Ok(out)
        }
        3 => {
            out.push((buffer[0] << 2) | (buffer[1] >> 4));
            out.push((buffer[1] << 4) | (buffer[2] >> 2));
            Ok(out)
        }
        _ => Err(()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SidecarUnavailableError {
    pub code: CuaErrorCode,
    pub message: String,
}

impl SidecarUnavailableError {
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            code: CuaErrorCode::SidecarUnavailable,
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn request_requires_request_id() {
        let error = serde_json::from_value::<BridgeRequest>(json!({
            "command": { "type": "listTools" }
        }))
        .unwrap_err();
        assert!(error.to_string().contains("missing field `requestId`"));
    }

    #[test]
    fn event_requires_event_id_and_rejects_unknown_fields() {
        let missing = serde_json::from_value::<BridgeEvent>(json!({
            "event": {
                "type": "statusChanged",
                "status": { "state": "ready" }
            }
        }))
        .unwrap_err();
        assert!(missing.to_string().contains("missing field `eventId`"));

        let unknown = serde_json::from_value::<BridgeEvent>(json!({
            "eventId": "event-1",
            "event": {
                "type": "statusChanged",
                "status": { "state": "ready" },
                "extra": true
            }
        }))
        .unwrap_err();
        assert!(unknown.to_string().contains("unknown field"));
    }

    #[test]
    fn request_rejects_unknown_fields() {
        let error = serde_json::from_value::<BridgeRequest>(json!({
            "requestId": "request-1",
            "command": { "type": "listTools" },
            "surprise": true
        }))
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }

    #[test]
    fn frame_data_accepts_base64_and_a_byte_array() {
        let from_base64 = serde_json::from_value::<FrameEvent>(json!({
            "windowId": "7",
            "width": 2,
            "height": 2,
            "scale": 1.0,
            "encoding": "jpeg",
            "data": "/9j/"
        }))
        .unwrap();
        assert_eq!(from_base64.data, vec![0xFF, 0xD8, 0xFF]);
        assert_eq!(from_base64.window_id, "7");

        let from_array = serde_json::from_value::<FrameEvent>(json!({
            "width": 1,
            "height": 1,
            "scale": 1.0,
            "encoding": "jpeg",
            "data": [255, 216, 255]
        }))
        .unwrap();
        assert_eq!(from_array.window_id, "");
        assert_eq!(from_array.data, vec![0xFF, 0xD8, 0xFF]);
    }

    #[test]
    fn command_rejects_unknown_fields() {
        let error = serde_json::from_value::<BridgeRequest>(json!({
            "requestId": "request-1",
            "command": { "type": "listTools", "surprise": true }
        }))
        .unwrap_err();
        assert!(error.to_string().contains("unknown field"));
    }

    #[test]
    fn call_tool_carries_an_optional_camel_case_dsh_proof() {
        let identity = json!({
            "sessionId": "dsh-session",
            "turn": 7,
            "callId": "call-1",
            "rootCallId": "root-1"
        });
        let proof = json!({
            "identity": identity,
            "issuedAtUnixMs": 1_700_000_000_000i64,
            "nonce": "nonce-1",
            "mac": "mac-1"
        });
        let request: BridgeRequest = serde_json::from_value(json!({
            "requestId": "request-1",
            "command": {
                "type": "callTool",
                "clientId": "connection-client",
                "sessionId": "connection-session",
                "tool": "list_apps",
                "arguments": {},
                "dshCall": proof
            }
        }))
        .unwrap();
        match request.command {
            BridgeCommand::CallTool { dsh_call, .. } => {
                let dsh_call = dsh_call.expect("proof parsed");
                assert_eq!(dsh_call.identity.session_id, "dsh-session");
                assert_eq!(dsh_call.identity.turn, 7);
                assert_eq!(dsh_call.identity.call_id, "call-1");
                assert_eq!(dsh_call.identity.root_call_id, "root-1");
                assert_eq!(dsh_call.issued_at_unix_ms, 1_700_000_000_000);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let legacy: BridgeRequest = serde_json::from_value(json!({
            "requestId": "request-2",
            "command": {
                "type": "callTool",
                "clientId": "connection-client",
                "sessionId": "connection-session",
                "tool": "list_apps",
                "arguments": {}
            }
        }))
        .unwrap();
        match legacy.command {
            BridgeCommand::CallTool { dsh_call, .. } => assert!(dsh_call.is_none()),
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn dsh_activity_and_phase_use_stable_wire_names() {
        let activity = DshCallActivity {
            identity: DshCallIdentity {
                session_id: "dsh-session".to_string(),
                turn: 3,
                call_id: "call".to_string(),
                root_call_id: "root".to_string(),
            },
            bridge_owner: ClientSessionKey::new("bridge-client", "bridge-session"),
            tool: "click".to_string(),
            phase: DshCallPhase::AwaitingApproval,
            message: Some("waiting".to_string()),
            percent: Some(12.5),
            app_bundle_id: Some("com.example.app".to_string()),
            window_id: Some("42".to_string()),
            pointer: DshCallPointer::normalized(0.125, 0.5),
        };
        let json = serde_json::to_value(&activity).unwrap();
        assert_eq!(json["identity"]["sessionId"], "dsh-session");
        assert_eq!(json["identity"]["rootCallId"], "root");
        assert_eq!(json["bridgeOwner"]["clientId"], "bridge-client");
        assert_eq!(json["phase"], "awaiting_approval");
        assert_eq!(json["percent"], 12.5);
        assert_eq!(json["appBundleId"], "com.example.app");
        assert_eq!(json["windowId"], "42");
        assert_eq!(json["pointer"]["x"], 0.125);
        assert_eq!(json["pointer"]["y"], 0.5);
        assert_eq!(
            serde_json::to_value(DshCallPhase::Takeover).unwrap(),
            json!("takeover")
        );

        // A settled activity omits the key entirely rather than sending null.
        let settled = DshCallActivity {
            pointer: None,
            ..activity
        };
        assert!(serde_json::to_value(&settled)
            .unwrap()
            .get("pointer")
            .is_none());
    }

    #[test]
    fn pointer_normalization_clamps_and_rejects_non_finite_points() {
        assert_eq!(
            DshCallPointer::normalized(0.25, 0.75),
            Some(DshCallPointer { x: 0.25, y: 0.75 })
        );
        assert_eq!(
            DshCallPointer::normalized(-3.0, 4.0),
            Some(DshCallPointer { x: 0.0, y: 1.0 }),
            "points outside the window clamp to its edge"
        );
        assert_eq!(DshCallPointer::normalized(f64::NAN, 0.5), None);
        assert_eq!(DshCallPointer::normalized(0.5, f64::INFINITY), None);
        assert!(!DshCallPointer { x: 2.0, y: 0.5 }.is_normalized());
        assert!(!DshCallPointer {
            x: f64::NAN,
            y: 0.5
        }
        .is_normalized());
        assert!(DshCallPointer { x: 0.0, y: 1.0 }.is_normalized());
    }

    #[test]
    fn dsh_proof_debug_redacts_nonce_and_mac() {
        let proof = DshCallProof {
            identity: DshCallIdentity {
                session_id: "dsh-session".to_string(),
                turn: 3,
                call_id: "call".to_string(),
                root_call_id: "root".to_string(),
            },
            issued_at_unix_ms: 1_700_000_000_000,
            nonce: "secret-nonce".to_string(),
            mac: "secret-mac".to_string(),
        };
        let debug = format!("{proof:?}");
        assert!(debug.contains("[redacted]"));
        assert!(!debug.contains("secret-nonce"));
        assert!(!debug.contains("secret-mac"));
    }
}
