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
            "callTool" => &["type", "clientId", "sessionId", "tool", "arguments"],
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
            } => Self::CallTool {
                client_id,
                session_id,
                tool,
                arguments,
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
                let byte = u8::try_from(byte).map_err(|_| {
                    A::Error::custom("frame byte is outside 0..=255")
                })?;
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
}
