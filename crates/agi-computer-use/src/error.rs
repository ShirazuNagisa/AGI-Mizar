use std::fmt;

use serde::{Deserialize, Serialize};

/// Stable errors exposed to Agents. Internal errors must map to one of these.
///
/// `code` stays the String form that predates code mode; `numeric_code` is the
/// Codex-compatible numeric form (`-10000..=-10020`) required by the C-mode
/// contract (see `docs/desktop/agi-mizar-cu-codex-parity-spec-2026-12-01.md`
/// §6.2). Both are emitted to the Agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum CuaErrorCode {
    StateRequired,
    StaleElement,
    AppDenied,
    ApprovalDenied,
    Busy,
    WindowGone,
    WindowNotFront,
    PermissionMissing,
    PermissionsPending,
    SidecarUnavailable,
    ProtocolMismatch,
    SandboxViolation,
    JsSyntaxError,
    JsRuntimeError,
    BudgetExceeded,
    ApprovalCancelled,
    InputFocusUnavailable,
    InvalidArgument,
}

impl CuaErrorCode {
    pub const ALL: [Self; 18] = [
        Self::StateRequired,
        Self::StaleElement,
        Self::AppDenied,
        Self::ApprovalDenied,
        Self::Busy,
        Self::WindowGone,
        Self::WindowNotFront,
        Self::PermissionMissing,
        Self::PermissionsPending,
        Self::SidecarUnavailable,
        Self::ProtocolMismatch,
        Self::SandboxViolation,
        Self::JsSyntaxError,
        Self::JsRuntimeError,
        Self::BudgetExceeded,
        Self::ApprovalCancelled,
        Self::InputFocusUnavailable,
        Self::InvalidArgument,
    ];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StateRequired => "STATE_REQUIRED",
            Self::StaleElement => "STALE_ELEMENT",
            Self::AppDenied => "APP_DENIED",
            Self::ApprovalDenied => "APPROVAL_DENIED",
            Self::Busy => "BUSY",
            Self::WindowGone => "WINDOW_GONE",
            Self::WindowNotFront => "WINDOW_NOT_FRONT",
            Self::PermissionMissing => "PERMISSION_MISSING",
            Self::PermissionsPending => "PERMISSIONS_PENDING",
            Self::SidecarUnavailable => "SIDECAR_UNAVAILABLE",
            Self::ProtocolMismatch => "PROTOCOL_MISMATCH",
            Self::SandboxViolation => "SANDBOX_VIOLATION",
            Self::JsSyntaxError => "JS_SYNTAX_ERROR",
            Self::JsRuntimeError => "JS_RUNTIME_ERROR",
            Self::BudgetExceeded => "BUDGET_EXCEEDED",
            Self::ApprovalCancelled => "APPROVAL_CANCELLED",
            Self::InputFocusUnavailable => "INPUT_FOCUS_UNAVAILABLE",
            Self::InvalidArgument => "INVALID_ARGUMENT",
        }
    }

    /// Codex-compatible numeric error code (main spec §6.2).
    ///
    /// Codes the spec table does not name explicitly are mapped to the closest
    /// documented semantic, not invented: `BUSY` (control held elsewhere /
    /// approval pending) and `APPROVAL_CANCELLED` both mean "the user
    /// intervened", `SANDBOX_VIOLATION` means the requested action is not
    /// supported in this sandbox, and both `JS_RUNTIME_ERROR` and
    /// `BUDGET_EXCEEDED` are failures with no narrower Codex code.
    pub const fn numeric_code(self) -> i32 {
        match self {
            Self::PermissionMissing => -10009,
            Self::PermissionsPending => -10014,
            Self::AppDenied => -10006,
            Self::WindowGone | Self::WindowNotFront | Self::StateRequired => -10011,
            Self::StaleElement => -10008,
            Self::Busy | Self::ApprovalDenied | Self::ApprovalCancelled => -10016,
            Self::SidecarUnavailable => -10019,
            Self::ProtocolMismatch => -10013,
            Self::SandboxViolation => -10004,
            Self::JsSyntaxError => -10003,
            Self::JsRuntimeError | Self::BudgetExceeded | Self::InvalidArgument => -10005,
            Self::InputFocusUnavailable => -10011,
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

    pub fn window_not_front(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::WindowNotFront, message)
    }

    pub fn protocol_mismatch(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::ProtocolMismatch, message)
    }

    pub fn sidecar_unavailable(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::SidecarUnavailable, message)
    }

    pub fn sandbox_violation(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::SandboxViolation, message)
    }

    pub fn js_syntax_error(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::JsSyntaxError, message)
    }

    pub fn js_runtime_error(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::JsRuntimeError, message)
    }

    pub fn budget_exceeded(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::BudgetExceeded, message)
    }

    pub fn approval_cancelled(message: impl Into<String>) -> Self {
        Self::new(CuaErrorCode::ApprovalCancelled, message)
    }

    /// The Agent-facing numeric counterpart of `code`.
    pub const fn numeric_code(&self) -> i32 {
        self.code.numeric_code()
    }

    /// The Agent-facing error body: String code, numeric code, and message.
    pub fn agent_payload(&self) -> serde_json::Value {
        serde_json::json!({
            "code": self.code.as_str(),
            "numericCode": self.numeric_code(),
            "message": self.message,
        })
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_code_has_a_stable_string_and_numeric_form() {
        assert_eq!(CuaErrorCode::ALL.len(), 18);
        for code in CuaErrorCode::ALL {
            assert!(!code.as_str().is_empty());
            assert!(
                (-10020..=-10000).contains(&code.numeric_code()),
                "{} has an out-of-range numeric code",
                code.as_str()
            );
            let round_trip: CuaErrorCode =
                serde_json::from_value(serde_json::json!(code.as_str())).unwrap();
            assert_eq!(round_trip, code, "serde rename drifted for {code}");
        }
    }

    #[test]
    fn numeric_codes_follow_the_main_spec_table() {
        use CuaErrorCode::*;
        assert_eq!(PermissionMissing.numeric_code(), -10009);
        assert_eq!(PermissionsPending.numeric_code(), -10014);
        assert_eq!(AppDenied.numeric_code(), -10006);
        assert_eq!(WindowGone.numeric_code(), -10011);
        assert_eq!(WindowNotFront.numeric_code(), -10011);
        assert_eq!(StateRequired.numeric_code(), -10011);
        assert_eq!(StaleElement.numeric_code(), -10008);
        assert_eq!(ApprovalDenied.numeric_code(), -10016);
        assert_eq!(ProtocolMismatch.numeric_code(), -10013);
        assert_eq!(SidecarUnavailable.numeric_code(), -10019);
    }

    #[test]
    fn agent_payload_carries_both_codes() {
        let error = CuaError::budget_exceeded("js ran past 120s");
        let payload = error.agent_payload();
        assert_eq!(payload["code"], "BUDGET_EXCEEDED");
        assert_eq!(payload["numericCode"], -10005);
        assert_eq!(payload["message"], "js ran past 120s");
    }
}
