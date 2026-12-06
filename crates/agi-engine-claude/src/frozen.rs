//! The frozen durable prompt path.
//!
//! A plain prompt is a process that is started and then forgotten. A frozen
//! prompt has to prove three things before it may return a receipt: the child
//! accepted exactly the frame this operation wrote, the frame became a record in
//! the transcript under this engine's own projects root, and an assistant frame
//! gives the turn a runtime identity that is not the request id.
//!
//! The join key is the client `uuid` of the stream-json user frame. Claude Code
//! copies it into the transcript row and echoes it as `user_message_uuid` on the
//! assistant and result frames, so the same deterministic conversion of the
//! durable operation id can find the turn again after the engine object or the
//! desktop process that owned it is gone.

use std::io::BufRead;
use std::path::Path;

use agi_engine::{
    EngineError, FrozenPromptSettings, PromptMode, PromptTurnConfig, PromptTurnReceipt,
};
use agi_protocol::{domain::SessionKey, engine::EngineId};
use serde_json::{json, Value};
use uuid::Uuid;

/// RFC 4122 DNS namespace. The name is prefixed below, so no real DNS name can
/// collide with an operation id.
const NAMESPACE: [u8; 16] = [
    0x6b, 0xa7, 0xb8, 0x10, 0x9d, 0xad, 0x11, 0xd1, 0x80, 0xb4, 0x00, 0xc0, 0x4f, 0xd4, 0x30, 0xc8,
];

/// The stable prefix of the UUID name for operation ids.
const NAME_PREFIX: &[u8] = b"agi-mizar:claude:frozen:";

/// The permission modes this adapter exposes, plus the CLI's `manual` alias.
const PERMISSION_MODES: &[&str] = &[
    "default",
    "acceptEdits",
    "plan",
    "auto",
    "dontAsk",
    "bypassPermissions",
    "manual",
];

/// The effort levels the installed CLI accepts.
const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// An upstream failure with a code DSH can branch on.
pub(crate) fn error(code: &str, message: impl Into<String>) -> EngineError {
    EngineError::Upstream {
        code: code.to_string(),
        message: message.into(),
        details: None,
    }
}

/// The deterministic client uuid for one durable operation.
///
/// A caller that already supplies a UUID keeps it (canonical lower-case); any
/// other stable id is mapped to UUID v5 so the value is reproducible after a
/// restart and is always valid for `--session-id`-style UUID validation.
pub(crate) fn frame_uuid(operation_id: &str) -> String {
    if let Ok(uuid) = Uuid::parse_str(operation_id) {
        return uuid.hyphenated().to_string();
    }
    let mut name = Vec::with_capacity(NAME_PREFIX.len() + operation_id.len());
    name.extend_from_slice(NAME_PREFIX);
    name.extend_from_slice(operation_id.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&sha1(&[&NAMESPACE, &name[..]].concat())[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x50;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes).hyphenated().to_string()
}

/// One newline-delimited stream-json user frame.
pub(crate) fn user_frame(session: &str, frame_uuid: &str, text: &str) -> String {
    let frame = json!({
        "type": "user",
        "message": {
            "role": "user",
            "content": [{ "type": "text", "text": text }],
        },
        "parent_tool_use_id": null,
        "uuid": frame_uuid,
        "session_id": session,
    });
    let mut line = serde_json::to_string(&frame).unwrap_or_else(|_| "{}".to_string());
    line.push('\n');
    line
}

/// Check the frozen settings before anything is spawned.
pub(crate) fn validate_settings(settings: &FrozenPromptSettings) -> Result<(), EngineError> {
    let provider = settings.provider.trim();
    if provider.is_empty() {
        return Err(error(
            "CLAUDE_FROZEN_SETTINGS_INCOMPLETE",
            "the frozen provider is empty",
        ));
    }
    if !matches!(
        provider.to_ascii_lowercase().as_str(),
        "anthropic" | "claude" | "claude-code" | "claude_code" | "firstparty"
    ) {
        return Err(EngineError::Unsupported {
            engine: EngineId::Claude,
            feature: "FROZEN_PROVIDER",
        });
    }
    if settings.model.trim().is_empty() {
        return Err(error(
            "CLAUDE_FROZEN_SETTINGS_INCOMPLETE",
            "the frozen model is empty",
        ));
    }
    if settings.permission.trim().is_empty() {
        return Err(error(
            "CLAUDE_FROZEN_SETTINGS_INCOMPLETE",
            "the frozen permission mode is empty",
        ));
    }
    if !PERMISSION_MODES.contains(&settings.permission.as_str()) {
        return Err(error(
            "CLAUDE_FROZEN_PERMISSION_INVALID",
            format!(
                "the Claude CLI has no permission mode {:?}",
                settings.permission
            ),
        ));
    }
    if let Some(effort) = settings
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
    {
        if !EFFORT_LEVELS.contains(&effort) {
            return Err(error(
                "CLAUDE_FROZEN_EFFORT_INVALID",
                format!("the Claude CLI has no effort level {effort:?}"),
            ));
        }
    }
    Ok(())
}

/// The exact launch arguments for a frozen prompt.
///
/// Kept separate from spawning so a test can assert the argument vector without
/// installing a shell.
pub(crate) fn launch_args(
    session: &str,
    resume: bool,
    settings: &FrozenPromptSettings,
) -> Vec<String> {
    let mut args = vec![
        "-p".to_string(),
        "--input-format".to_string(),
        "stream-json".to_string(),
        "--output-format".to_string(),
        "stream-json".to_string(),
        "--verbose".to_string(),
        "--replay-user-messages".to_string(),
        if resume { "--resume" } else { "--session-id" }.to_string(),
        session.to_string(),
        "--model".to_string(),
        settings.model.clone(),
    ];
    if let Some(effort) = settings
        .reasoning_effort
        .as_deref()
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
    {
        args.push("--effort".to_string());
        args.push(effort.to_string());
    }
    args.push("--permission-mode".to_string());
    args.push(settings.permission.clone());
    args
}

/// What one stdout frame says about this operation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum FrameKind {
    /// The CLI's session-init frame, naming the model and permission mode it
    /// actually adopted for this run rather than merely the flags it received.
    Init {
        model: Option<String>,
        permission_mode: Option<String>,
        session_id: Option<String>,
    },
    /// The CLI acknowledged the stdin frame back on stdout.
    Replay { session_id: Option<String> },
    /// The turn began; `turn_id` is the CLI's own assistant message id.
    Assistant {
        turn_id: String,
        session_id: Option<String>,
    },
    /// The turn finished.
    Result {
        end_reason: Option<String>,
        session_id: Option<String>,
    },
    /// A frame for some other turn, or bookkeeping.
    Other,
}

/// Classify one stream-json line against the operation's frame uuid.
pub(crate) fn classify_frame(frame: &Value, frame_uuid: &str) -> FrameKind {
    let names = |field: &str| {
        frame
            .get(field)
            .and_then(Value::as_str)
            .is_some_and(|value| value.eq_ignore_ascii_case(frame_uuid))
            || frame
                .get("user_message_uuids")
                .and_then(Value::as_array)
                .is_some_and(|values| {
                    values.iter().any(|value| {
                        value
                            .as_str()
                            .is_some_and(|value| value.eq_ignore_ascii_case(frame_uuid))
                    })
                })
    };
    let session_id = frame
        .get("session_id")
        .and_then(Value::as_str)
        .map(str::to_string);
    match frame.get("type").and_then(Value::as_str) {
        Some("system") if frame.get("subtype").and_then(Value::as_str) == Some("init") => {
            FrameKind::Init {
                model: frame
                    .get("model")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                permission_mode: frame
                    .get("permissionMode")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                session_id,
            }
        }
        Some("user")
            if frame.get("isReplay").and_then(Value::as_bool) == Some(true)
                && frame
                    .get("uuid")
                    .and_then(Value::as_str)
                    .is_some_and(|uuid| uuid.eq_ignore_ascii_case(frame_uuid)) =>
        {
            FrameKind::Replay { session_id }
        }
        Some("assistant")
            if frame.get("parent_tool_use_id").is_none_or(Value::is_null)
                && frame.get("isSidechain").and_then(Value::as_bool) != Some(true)
                && names("user_message_uuid") =>
        {
            // The turn identity is the native assistant `message.id`. The
            // top-level frame `uuid` is the stream record's own id, not the
            // assistant message, so it must never become the turn ID.
            match frame
                .get("message")
                .and_then(|message| message.get("id"))
                .and_then(Value::as_str)
            {
                Some(turn_id)
                    if !turn_id.is_empty() && !turn_id.eq_ignore_ascii_case(frame_uuid) =>
                {
                    FrameKind::Assistant {
                        turn_id: turn_id.to_string(),
                        session_id,
                    }
                }
                _ => FrameKind::Other,
            }
        }
        Some("result") if names("user_message_uuid") => {
            let end_reason = frame
                .get("stop_reason")
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    frame
                        .get("subtype")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                });
            FrameKind::Result {
                end_reason,
                session_id,
            }
        }
        _ => FrameKind::Other,
    }
}

/// What the transcript says about one operation's turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TranscriptReceipt {
    pub turn_id: String,
    pub turn_ended: bool,
    pub end_reason: Option<String>,
    pub model: Option<String>,
}

/// What a transcript lookup found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TranscriptLookup {
    /// No user row with the operation's stable uuid exists here.
    Absent,
    /// The user row exists but no assistant has named the turn yet.
    Pending,
    /// Both the user row and the correlated assistant identity exist.
    Observed(TranscriptReceipt),
}

/// Find the transcript row for `frame_uuid` and the assistant identity after it.
///
/// The assistant identity is its native `message.id`, never the top-level
/// record `uuid`. A missing file, an unreadable line, a different session id, or
/// a user row with no assistant after it are all `Absent`/`Pending`: the caller
/// must report unknown, never a made-up receipt.
pub(crate) fn transcript_lookup(
    path: &Path,
    session: &str,
    frame_uuid: &str,
) -> std::io::Result<TranscriptLookup> {
    let file = match std::fs::File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(TranscriptLookup::Absent)
        }
        Err(error) => return Err(error),
    };
    let reader = std::io::BufReader::new(file);
    let mut seen_user = false;
    let mut turn_id: Option<String> = None;
    let mut model: Option<String> = None;
    let mut ended = false;
    let mut end_reason: Option<String> = None;

    for line in reader.lines() {
        let line = match line {
            Ok(line) => line,
            Err(_) => continue,
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(value) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        // The row must name this exact session. A missing or different
        // `sessionId` is malformed for this lookup, not evidence of a turn.
        if value.get("sessionId").and_then(Value::as_str) != Some(session) {
            continue;
        }
        let kind = value.get("type").and_then(Value::as_str);
        if !seen_user {
            if kind == Some("user")
                && value
                    .get("uuid")
                    .and_then(Value::as_str)
                    .is_some_and(|uuid| uuid.eq_ignore_ascii_case(frame_uuid))
            {
                seen_user = true;
            }
            continue;
        }
        match kind {
            Some("assistant") => {
                if value.get("isSidechain").and_then(Value::as_bool) == Some(true) {
                    continue;
                }
                if turn_id.is_none() {
                    if let Some(id) = value
                        .get("message")
                        .and_then(|message| message.get("id"))
                        .and_then(Value::as_str)
                        .filter(|id| !id.is_empty())
                    {
                        turn_id = Some(id.to_string());
                    }
                }
                if let Some(found) = value
                    .get("message")
                    .and_then(|message| message.get("model"))
                    .and_then(Value::as_str)
                    .filter(|model| !model.is_empty())
                {
                    model = Some(found.to_string());
                }
                if let Some(stop) = value
                    .get("message")
                    .and_then(|message| message.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    if stop != "tool_use" {
                        ended = true;
                        end_reason = Some(stop.to_string());
                    }
                }
            }
            Some("user")
                if crate::transcript::is_human_prompt(&value)
                    && !value
                        .get("uuid")
                        .and_then(Value::as_str)
                        .is_some_and(|uuid| uuid.eq_ignore_ascii_case(frame_uuid)) =>
            {
                // A later human prompt is a turn boundary even when the
                // transcript never wrote a stop reason.
                ended = true;
            }
            _ => {}
        }
    }
    match (seen_user, turn_id) {
        (false, _) => Ok(TranscriptLookup::Absent),
        (true, None) => Ok(TranscriptLookup::Pending),
        (true, Some(turn_id)) => Ok(TranscriptLookup::Observed(TranscriptReceipt {
            turn_id,
            turn_ended: ended,
            end_reason,
            model,
        })),
    }
}

/// The most recent assistant model in a transcript.
pub(crate) fn last_assistant_model(path: &Path) -> Option<String> {
    let file = std::fs::File::open(path).ok()?;
    let reader = std::io::BufReader::new(file);
    let mut model = None;
    for line in reader.lines().map_while(Result::ok) {
        let Ok(value) = serde_json::from_str::<Value>(line.trim()) else {
            continue;
        };
        if value.get("type").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        if let Some(found) = value
            .get("message")
            .and_then(|message| message.get("model"))
            .and_then(Value::as_str)
            .filter(|model| !model.is_empty())
        {
            model = Some(found.to_string());
        }
    }
    model
}

/// The config a journal receipt would carry, when a caller wants one.
#[allow(dead_code)]
pub(crate) fn turn_config(provider: &str, model: &str, permission: &str) -> PromptTurnConfig {
    PromptTurnConfig {
        provider: Some(provider.to_string()),
        model: Some(model.to_string()),
        reasoning_effort: None,
        permission: Some(permission.to_string()),
    }
}

/// The engine receipt for an observed transcript row.
#[allow(dead_code)]
pub(crate) fn journal_receipt(
    request_id: &str,
    message_id: &str,
    receipt: &TranscriptReceipt,
    config: PromptTurnConfig,
) -> PromptTurnReceipt {
    PromptTurnReceipt {
        request_id: request_id.to_string(),
        message_id: message_id.to_string(),
        turn: None,
        turn_id: Some(receipt.turn_id.clone()),
        config,
        turn_ended: receipt.turn_ended,
        end_reason: receipt.end_reason.clone(),
    }
}

/// Reject a mode the durable path cannot own.
pub(crate) fn require_queue(mode: PromptMode) -> Result<(), EngineError> {
    match mode {
        PromptMode::Queue => Ok(()),
        PromptMode::Steer => Err(EngineError::Unsupported {
            engine: EngineId::Claude,
            feature: "FROZEN_STEER_PROMPT",
        }),
    }
}

/// Reject a session key that cannot be a Claude transcript id.
pub(crate) fn validate_session(session: &SessionKey) -> Result<(), EngineError> {
    if session.engine != EngineId::Claude {
        return Err(EngineError::UnknownSession(session.clone()));
    }
    if Uuid::parse_str(session.raw()).is_err() {
        return Err(error(
            "CLAUDE_FROZEN_SESSION_ID",
            "a Claude session id must be a UUID",
        ));
    }
    Ok(())
}

/// SHA-1, the hash UUID v5 is defined over.
fn sha1(data: &[u8]) -> [u8; 20] {
    let mut state: [u32; 5] = [
        0x6745_2301,
        0xefcd_ab89,
        0x98ba_dcfe,
        0x1032_5476,
        0xc3d2_e1f0,
    ];
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in message.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (index, word) in words.iter_mut().enumerate().take(16) {
            let start = index * 4;
            *word = u32::from_be_bytes([
                chunk[start],
                chunk[start + 1],
                chunk[start + 2],
                chunk[start + 3],
            ]);
        }
        for index in 16..80 {
            words[index] =
                (words[index - 3] ^ words[index - 8] ^ words[index - 14] ^ words[index - 16])
                    .rotate_left(1);
        }

        let [mut a, mut b, mut c, mut d, mut e] = state;
        for (index, word) in words.iter().enumerate() {
            let (f, k) = match index {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(*word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
    }

    let mut digest = [0u8; 20];
    for (index, word) in state.iter().enumerate() {
        digest[index * 4..index * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    digest
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> FrozenPromptSettings {
        FrozenPromptSettings {
            provider: "anthropic".to_string(),
            model: "claude-opus-4".to_string(),
            reasoning_effort: Some("high".to_string()),
            permission: "plan".to_string(),
            approval_policy: Value::Null,
        }
    }

    #[test]
    fn sha1_matches_the_standard_vectors() {
        assert_eq!(
            sha1(b"abc"),
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ]
        );
        assert_eq!(
            sha1(b""),
            [
                0xda, 0x39, 0xa3, 0xee, 0x5e, 0x6b, 0x4b, 0x0d, 0x32, 0x55, 0xbf, 0xef, 0x95, 0x60,
                0x18, 0x90, 0xaf, 0xd8, 0x07, 0x09
            ]
        );
    }

    #[test]
    fn uuid_v5_matches_the_rfc_example() {
        let mut name = Vec::new();
        name.extend_from_slice(&NAMESPACE);
        name.extend_from_slice(b"www.example.com");
        let digest = sha1(&name);
        let mut bytes = [0u8; 16];
        bytes.copy_from_slice(&digest[..16]);
        bytes[6] = (bytes[6] & 0x0f) | 0x50;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        assert_eq!(
            Uuid::from_bytes(bytes).hyphenated().to_string(),
            "2ed6657d-e927-568b-95e1-2665a8aea6a2"
        );
    }

    #[test]
    fn an_operation_id_maps_to_one_stable_uuid() {
        let first = frame_uuid("operation-42");
        assert_eq!(first, frame_uuid("operation-42"));
        assert_ne!(first, frame_uuid("operation-43"));
        assert_eq!(Uuid::parse_str(&first).unwrap().to_string(), first);
        // An operation id that is already a UUID is kept, canonically.
        assert_eq!(
            frame_uuid("11111111-1111-5111-8111-111111111111"),
            "11111111-1111-5111-8111-111111111111"
        );
        assert_eq!(
            frame_uuid("11111111-1111-5111-8111-11111111111A"),
            "11111111-1111-5111-8111-11111111111a"
        );
    }

    #[test]
    fn the_frame_is_one_safe_stream_json_line() {
        let line = user_frame(
            "22222222-2222-4222-8222-222222222222",
            "11111111-1111-5111-8111-111111111111",
            "quote \" newline\nand unicode ✓",
        );
        assert_eq!(line.matches('\n').count(), 1);
        let frame: Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(frame["type"], "user");
        assert_eq!(
            frame["message"]["content"][0]["text"],
            "quote \" newline\nand unicode ✓"
        );
        assert_eq!(frame["uuid"], "11111111-1111-5111-8111-111111111111");
        assert_eq!(frame["session_id"], "22222222-2222-4222-8222-222222222222");
        assert!(frame["parent_tool_use_id"].is_null());
    }

    #[test]
    fn launch_args_carry_the_exact_settings() {
        let args = launch_args("22222222-2222-4222-8222-222222222222", true, &settings());
        assert_eq!(
            args,
            [
                "-p",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--replay-user-messages",
                "--resume",
                "22222222-2222-4222-8222-222222222222",
                "--model",
                "claude-opus-4",
                "--effort",
                "high",
                "--permission-mode",
                "plan",
            ]
        );
        let mut no_effort = settings();
        no_effort.reasoning_effort = None;
        let args = launch_args("s", false, &no_effort);
        assert!(!args.iter().any(|arg| arg == "--effort"));
        assert!(args.contains(&"--session-id".to_string()));
    }

    #[test]
    fn invalid_settings_are_refused_before_spawn() {
        let mut wrong = settings();
        wrong.permission = "everything".to_string();
        assert_eq!(
            validate_settings(&wrong).unwrap_err().code(),
            "CLAUDE_FROZEN_PERMISSION_INVALID"
        );

        let mut wrong = settings();
        wrong.reasoning_effort = Some("turbo".to_string());
        assert_eq!(
            validate_settings(&wrong).unwrap_err().code(),
            "CLAUDE_FROZEN_EFFORT_INVALID"
        );

        let mut wrong = settings();
        wrong.provider = "openai".to_string();
        assert!(matches!(
            validate_settings(&wrong),
            Err(EngineError::Unsupported { .. })
        ));

        let mut blank = settings();
        blank.model.clear();
        assert_eq!(
            validate_settings(&blank).unwrap_err().code(),
            "CLAUDE_FROZEN_SETTINGS_INCOMPLETE"
        );
    }

    #[test]
    fn stream_frames_are_bound_to_the_client_uuid() {
        let uuid = "11111111-1111-5111-8111-111111111111";
        let replay = json!({
            "type": "user",
            "isReplay": true,
            "uuid": uuid,
            "session_id": "s",
            "message": { "role": "user", "content": [] },
        });
        assert_eq!(
            classify_frame(&replay, uuid),
            FrameKind::Replay {
                session_id: Some("s".to_string())
            }
        );
        let assistant = json!({
            "type": "assistant",
            "uuid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "parent_tool_use_id": null,
            "user_message_uuid": uuid,
            "session_id": "s",
            "message": {
                "id": "msg_native_1",
                "role": "assistant",
                "content": [],
            },
        });
        assert_eq!(
            classify_frame(&assistant, uuid),
            FrameKind::Assistant {
                turn_id: "msg_native_1".to_string(),
                session_id: Some("s".to_string())
            }
        );
        // The top-level frame uuid is never the turn identity.
        let frame_uuid_only = json!({
            "type": "assistant",
            "uuid": "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa",
            "parent_tool_use_id": null,
            "user_message_uuid": uuid,
            "session_id": "s",
            "message": { "role": "assistant", "content": [] },
        });
        assert_eq!(classify_frame(&frame_uuid_only, uuid), FrameKind::Other);
        let result = json!({
            "type": "result",
            "uuid": "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb",
            "user_message_uuid": uuid,
            "stop_reason": "end_turn",
            "session_id": "s",
        });
        assert_eq!(
            classify_frame(&result, uuid),
            FrameKind::Result {
                end_reason: Some("end_turn".to_string()),
                session_id: Some("s".to_string()),
            }
        );
        // A different operation's reply is not this operation's receipt.
        let other = json!({
            "type": "assistant",
            "uuid": "cccccccc-cccc-4ccc-8ccc-cccccccccccc",
            "user_message_uuid": "33333333-3333-4333-8333-333333333333",
            "parent_tool_use_id": null,
        });
        assert_eq!(classify_frame(&other, uuid), FrameKind::Other);
        // A subagent's assistant message never supplies the turn identity.
        let subagent = json!({
            "type": "assistant",
            "uuid": "dddddddd-dddd-4ddd-8ddd-dddddddddddd",
            "user_message_uuid": uuid,
            "parent_tool_use_id": "toolu_1",
        });
        assert_eq!(classify_frame(&subagent, uuid), FrameKind::Other);
    }

    #[test]
    fn a_transcript_row_is_correlated_to_the_assistant_it_started() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let uuid = "11111111-1111-5111-8111-111111111111";
        let lines = [
            json!({
                "type": "user",
                "uuid": uuid,
                "sessionId": "22222222-2222-4222-8222-222222222222",
                "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
            }),
            json!({
                "type": "assistant",
                "uuid": "top-level-record-uuid",
                "sessionId": "22222222-2222-4222-8222-222222222222",
                "message": {
                    "id": "msg_native_1",
                    "role": "assistant",
                    "model": "claude-opus-4",
                    "stop_reason": "end_turn",
                    "content": [{ "type": "text", "text": "hello" }],
                },
            }),
        ];
        let text = lines
            .iter()
            .map(|line| format!("{line}\n"))
            .collect::<String>();
        std::fs::write(&path, text).unwrap();

        let found =
            match transcript_lookup(&path, "22222222-2222-4222-8222-222222222222", uuid).unwrap() {
                TranscriptLookup::Observed(receipt) => receipt,
                other => panic!("expected an observed row, got {other:?}"),
            };
        assert_eq!(found.turn_id, "msg_native_1");
        assert!(found.turn_ended);
        assert_eq!(found.end_reason.as_deref(), Some("end_turn"));
        assert_eq!(found.model.as_deref(), Some("claude-opus-4"));

        // Unknown operation, wrong session, and a user row without a reply are
        // all Unknown, never a fabricated receipt.
        assert_eq!(
            transcript_lookup(
                &path,
                "22222222-2222-4222-8222-222222222222",
                "33333333-3333-4333-8333-333333333333"
            )
            .unwrap(),
            TranscriptLookup::Absent
        );
        assert_eq!(
            transcript_lookup(&path, "other-session", uuid).unwrap(),
            TranscriptLookup::Absent
        );
    }

    #[test]
    fn a_user_row_without_an_assistant_is_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        let uuid = "11111111-1111-5111-8111-111111111111";
        let text = format!(
            "{}\n",
            json!({
                "type": "user",
                "uuid": uuid,
                "sessionId": "22222222-2222-4222-8222-222222222222",
                "message": { "role": "user", "content": [{ "type": "text", "text": "hi" }] },
            })
        );
        std::fs::write(&path, text).unwrap();
        assert_eq!(
            transcript_lookup(&path, "22222222-2222-4222-8222-222222222222", uuid).unwrap(),
            TranscriptLookup::Pending
        );
    }

    #[test]
    fn a_non_uuid_session_is_refused() {
        let key = SessionKey::new(EngineId::Claude, "not-a-uuid");
        assert_eq!(
            validate_session(&key).unwrap_err().code(),
            "CLAUDE_FROZEN_SESSION_ID"
        );
        let key = SessionKey::new(EngineId::Codex, "22222222-2222-4222-8222-222222222222");
        assert!(matches!(
            validate_session(&key),
            Err(EngineError::UnknownSession(_))
        ));
    }
}
