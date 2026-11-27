use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable errors exposed to Agents. Internal errors must map to one of these.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CuaErrorCode {
    StateRequired,
    StaleElement,
    AppDenied,
    ApprovalDenied,
    Busy,
    WindowGone,
    PermissionMissing,
    SidecarUnavailable,
    ProtocolMismatch,
}

impl CuaErrorCode {
    pub const ALL: [Self; 9] = [
        Self::StateRequired,
        Self::StaleElement,
        Self::AppDenied,
        Self::ApprovalDenied,
        Self::Busy,
        Self::WindowGone,
        Self::PermissionMissing,
        Self::SidecarUnavailable,
        Self::ProtocolMismatch,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StateRequired => "STATE_REQUIRED",
            Self::StaleElement => "STALE_ELEMENT",
            Self::AppDenied => "APP_DENIED",
            Self::ApprovalDenied => "APPROVAL_DENIED",
            Self::Busy => "BUSY",
            Self::WindowGone => "WINDOW_GONE",
            Self::PermissionMissing => "PERMISSION_MISSING",
            Self::SidecarUnavailable => "SIDECAR_UNAVAILABLE",
            Self::ProtocolMismatch => "PROTOCOL_MISMATCH",
        }
    }
}

impl fmt::Display for CuaErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A stable Agent-facing error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CuaError {
    pub code: CuaErrorCode,
    pub message: String,
}

impl CuaError {
    pub fn new(code: CuaErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    pub fn state_required(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::StateRequired, message)
    }

    pub fn busy(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::Busy, message)
    }

    pub fn approval_denied(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::ApprovalDenied, message)
    }

    pub fn app_denied(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::AppDenied, message)
    }

    pub fn stale_element(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::StaleElement, message)
    }

    pub fn window_gone(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::WindowGone, message)
    }

    pub fn protocol_mismatch(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::ProtocolMismatch, message)
    }

    pub fn sidecar_unavailable(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::SidecarUnavailable, message)
    }
}

impl fmt::Display for CuaError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for CuaError {}

/// UDS frame failures. These are transport/protocol failures, not Agent errors.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("empty frame")]
    EmptyFrame,
    #[error("frame is {length} bytes; maximum is {max}")]
    FrameTooLarge { length: usize, max: usize },
    #[error("frame ended before the declared body: expected {expected}, got {actual}")]
    IncompleteFrame { expected: usize, actual: usize },
    #[error("unexpected EOF")]
    Eof,
    #[error("frame body is not valid UTF-8 JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}
