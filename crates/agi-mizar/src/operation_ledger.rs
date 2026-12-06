//! Durable, scoped idempotency records for phone-originated operations.
//!
//! A reservation is written before an operation can cross an external effect
//! boundary. Acceptance, execution, and final state keep the same ordering:
//! encode the next file completely, sync it, replace the previous file
//! atomically, sync the parent directory, and only then update memory and
//! return. A restart can therefore distinguish a durable reservation from a
//! request that was never recorded without treating an I/O error as absence.
//!
//! The ledger stores metadata only. Callers fingerprint the canonical request
//! bytes and keep prompt text, attachments, credentials, and settings payloads
//! in their existing scoped stores.

use std::collections::BTreeMap;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use agi_engine::{PromptEngineTurnReceipt, PromptTurnReceipt};

const SCHEMA_VERSION: u32 = 2;
const OPERATION_ID_MAX_BYTES: usize = 128;
const FINGERPRINT_BYTES: usize = 64;
const PUBLIC_TEXT_MAX_BYTES: usize = 256;

/// The complete ownership scope for one operation.
///
/// Values are stable opaque identifiers. `account` is absent for a self-hosted
/// pairing, and `session` is absent while a session is being created.
#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationScope {
    pub server: String,
    pub account: Option<String>,
    pub device: String,
    pub engine: String,
    pub session: Option<String>,
}

impl OperationScope {
    pub fn new(
        server: impl Into<String>,
        account: Option<String>,
        device: impl Into<String>,
        engine: impl Into<String>,
        session: Option<String>,
    ) -> Self {
        Self {
            server: server.into(),
            account,
            device: device.into(),
            engine: engine.into(),
            session,
        }
    }

    fn validate(&self) -> Result<(), OperationLedgerError> {
        validate_text("server scope", &self.server, PUBLIC_TEXT_MAX_BYTES)?;
        validate_optional_text("account scope", self.account.as_deref())?;
        validate_text("device scope", &self.device, PUBLIC_TEXT_MAX_BYTES)?;
        validate_text("engine scope", &self.engine, PUBLIC_TEXT_MAX_BYTES)?;
        validate_optional_text("session scope", self.session.as_deref())
    }
}

/// The wire operation families that share this durability contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OperationKind {
    SessionCreate,
    SessionSettings,
    QueueDispatch,
}

/// Durable stages exposed to a retrying phone.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum OperationStatus {
    /// The request is durable, but the desktop has not confirmed acceptance.
    Reserved,
    /// The desktop accepted the request and may execute it.
    Accepted,
    /// The engine accepted the stable request ID.
    Enqueued,
    /// Execution or enqueueing has started.
    Running,
    /// The operation reached its successful final state.
    Completed,
    /// The operation reached its failed final state.
    Failed,
}

/// Everything needed to reserve one operation without persisting its payload.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OperationRequest {
    pub operation_id: String,
    pub kind: OperationKind,
    pub request_fingerprint: String,
    pub expected_revision: u64,
}

impl OperationRequest {
    pub fn new(
        operation_id: impl Into<String>,
        kind: OperationKind,
        request_fingerprint: impl Into<String>,
        expected_revision: u64,
    ) -> Self {
        Self {
            operation_id: operation_id.into(),
            kind,
            request_fingerprint: request_fingerprint.into(),
            expected_revision,
        }
    }

    fn validate(&self) -> Result<(), OperationLedgerError> {
        validate_identifier("operation id", &self.operation_id)?;
        validate_fingerprint(&self.request_fingerprint)
    }
}

/// The immutable request metadata plus its current durable state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationRecord {
    pub operation_id: String,
    pub scope: OperationScope,
    pub kind: OperationKind,
    pub request_fingerprint: String,
    pub expected_revision: u64,
    pub status: OperationStatus,
    pub accepted_revision: Option<u64>,
    #[serde(default)]
    pub engine_request_id: Option<String>,
    #[serde(default)]
    pub turn_receipt: Option<PromptTurnReceipt>,
    #[serde(default)]
    pub engine_turn_receipt: Option<PromptEngineTurnReceipt>,
    pub result_id: Option<String>,
    pub failure_code: Option<String>,
    pub reserved_at_ms: i64,
    pub updated_at_ms: i64,
}

impl OperationRecord {
    fn matches_request(&self, request: &OperationRequest) -> bool {
        self.kind == request.kind
            && self.request_fingerprint == request.request_fingerprint
            && self.expected_revision == request.expected_revision
    }

    fn key(&self) -> OperationKey {
        OperationKey {
            scope: self.scope.clone(),
            operation_id: self.operation_id.clone(),
        }
    }

    fn validate(&self) -> Result<(), OperationLedgerError> {
        self.scope.validate()?;
        validate_identifier("operation id", &self.operation_id)?;
        validate_fingerprint(&self.request_fingerprint)?;
        if let Some(engine_request_id) = self.engine_request_id.as_deref() {
            validate_identifier("engine request id", engine_request_id)?;
        }
        if let Some(receipt) = self.turn_receipt.as_ref() {
            validate_identifier("receipt request id", &receipt.request_id)?;
            validate_identifier("receipt message id", &receipt.message_id)?;
            if self.engine_request_id.as_deref() != Some(receipt.request_id.as_str()) {
                return Err(OperationLedgerError::InvalidData(
                    "turn receipt names a different engine request",
                ));
            }
        }
        if let Some(receipt) = self.engine_turn_receipt.as_ref() {
            validate_identifier("receipt request id", &receipt.request_id)?;
            validate_identifier("receipt message id", &receipt.message_id)?;
            validate_identifier("receipt turn id", &receipt.turn_id)?;
            if self.engine_request_id.as_deref() != Some(receipt.request_id.as_str()) {
                return Err(OperationLedgerError::InvalidData(
                    "engine turn receipt names a different engine request",
                ));
            }
        }
        if self.turn_receipt.is_some() && self.engine_turn_receipt.is_some() {
            return Err(OperationLedgerError::InvalidData(
                "operation has two different turn evidence shapes",
            ));
        }
        validate_optional_public_text("result id", self.result_id.as_deref())?;
        validate_optional_public_text("failure code", self.failure_code.as_deref())?;

        match self.status {
            OperationStatus::Reserved => {
                if self.accepted_revision.is_some()
                    || self.engine_request_id.is_some()
                    || self.turn_receipt.is_some()
                    || self.engine_turn_receipt.is_some()
                    || self.result_id.is_some()
                    || self.failure_code.is_some()
                {
                    return Err(OperationLedgerError::InvalidData(
                        "reserved operation has terminal or acceptance fields",
                    ));
                }
            }
            OperationStatus::Accepted => {
                if self.accepted_revision.is_none()
                    || self.engine_request_id.is_some()
                    || self.turn_receipt.is_some()
                    || self.engine_turn_receipt.is_some()
                    || self.result_id.is_some()
                    || self.failure_code.is_some()
                {
                    return Err(OperationLedgerError::InvalidData(
                        "accepted operation has inconsistent fields",
                    ));
                }
            }
            OperationStatus::Enqueued => {
                if self.accepted_revision.is_none()
                    || self.engine_request_id.is_none()
                    || self.engine_turn_receipt.is_some()
                    || self.result_id.is_some()
                    || self.failure_code.is_some()
                {
                    return Err(OperationLedgerError::InvalidData(
                        "enqueued operation has inconsistent fields",
                    ));
                }
                if self.turn_receipt.as_ref().is_some_and(|receipt| {
                    receipt.turn.is_some() || receipt.turn_id.is_some() || receipt.turn_ended
                }) {
                    return Err(OperationLedgerError::InvalidData(
                        "enqueued operation has a turn-dependent receipt",
                    ));
                }
            }
            OperationStatus::Running => {
                if self.accepted_revision.is_none()
                    || self.result_id.is_some()
                    || self.failure_code.is_some()
                {
                    return Err(OperationLedgerError::InvalidData(
                        "in-progress operation has inconsistent fields",
                    ));
                }
            }
            OperationStatus::Completed => {
                if self.accepted_revision.is_none() || self.failure_code.is_some() {
                    return Err(OperationLedgerError::InvalidData(
                        "completed operation has inconsistent fields",
                    ));
                }
            }
            OperationStatus::Failed => {
                if self.failure_code.is_none() || self.result_id.is_some() {
                    return Err(OperationLedgerError::InvalidData(
                        "failed operation has inconsistent fields",
                    ));
                }
            }
        }

        Ok(())
    }
}

/// Whether `reserve` created a row or found the same durable row.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ReserveOutcome {
    Created(OperationRecord),
    Existing(OperationRecord),
}

impl ReserveOutcome {
    pub fn record(&self) -> &OperationRecord {
        match self {
            Self::Created(record) | Self::Existing(record) => record,
        }
    }

    pub fn was_created(&self) -> bool {
        matches!(self, Self::Created(_))
    }
}

/// A successful lookup after the ledger has been loaded from durable storage.
///
/// `Ok(None)` means no reservation exists in this exact scope. A storage or
/// decode failure is returned as `Err` and callers must keep the remote result
/// unknown rather than interpreting it as "not received".
#[derive(Debug, thiserror::Error)]
pub enum OperationLedgerError {
    #[error("invalid operation ledger value: {0}")]
    InvalidData(&'static str),
    #[error("operation {operation_id} already exists with different request metadata")]
    Conflict { operation_id: String },
    #[error("operation {operation_id} was not found in the requested scope")]
    NotFound { operation_id: String },
    #[error(
        "operation {operation_id} expected revision {expected}, but the desktop has {observed}"
    )]
    RevisionMismatch {
        operation_id: String,
        expected: u64,
        observed: u64,
    },
    #[error("operation {operation_id} cannot make the requested state transition")]
    InvalidTransition {
        operation_id: String,
        from: OperationStatus,
        to: OperationStatus,
    },
    #[error("operation {operation_id} already has a different final state")]
    FinalStateConflict { operation_id: String },
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Io(#[from] io::Error),
}

#[derive(Clone, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
struct OperationKey {
    scope: OperationScope,
    operation_id: String,
}

#[derive(Clone, Debug, Default)]
struct LedgerState {
    operations: BTreeMap<OperationKey, OperationRecord>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PersistedLedger {
    schema_version: u32,
    operations: Vec<OperationRecord>,
}

/// Serializes read-modify-write transitions for one ledger file.
///
/// One application owner should hold the only `OperationLedger` instance for a
/// path. This mutex coordinates that owner's concurrent callers.
pub struct OperationLedger {
    path: PathBuf,
    state: Mutex<LedgerState>,
}

impl OperationLedger {
    /// Opens a ledger, returning an empty in-memory state when the file does
    /// not exist yet. Existing files are fully decoded and validated first.
    pub fn open(path: impl Into<PathBuf>) -> Result<Self, OperationLedgerError> {
        let path = path.into();
        let state = match File::open(&path) {
            Ok(mut file) => {
                let mut bytes = Vec::new();
                file.read_to_end(&mut bytes)?;
                decode_state(&bytes)?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => LedgerState::default(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            path,
            state: Mutex::new(state),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Durably reserves an operation before it crosses an external boundary.
    ///
    /// Retrying identical metadata returns the existing row unchanged. Reusing
    /// the same scoped operation ID with a different fingerprint, revision, or
    /// kind is rejected.
    pub fn reserve(
        &self,
        scope: &OperationScope,
        mut request: OperationRequest,
    ) -> Result<ReserveOutcome, OperationLedgerError> {
        scope.validate()?;
        request.validate()?;
        request.request_fingerprint.make_ascii_lowercase();
        let key = OperationKey {
            scope: scope.clone(),
            operation_id: request.operation_id.clone(),
        };
        let mut state = self.lock_state();
        if let Some(existing) = state.operations.get(&key) {
            if existing.matches_request(&request) {
                return Ok(ReserveOutcome::Existing(existing.clone()));
            }
            return Err(OperationLedgerError::Conflict {
                operation_id: request.operation_id,
            });
        }

        let now = crate::pairing::now_ms();
        let record = OperationRecord {
            operation_id: request.operation_id,
            scope: scope.clone(),
            kind: request.kind,
            request_fingerprint: request.request_fingerprint,
            expected_revision: request.expected_revision,
            status: OperationStatus::Reserved,
            accepted_revision: None,
            engine_request_id: None,
            turn_receipt: None,
            engine_turn_receipt: None,
            result_id: None,
            failure_code: None,
            reserved_at_ms: now,
            updated_at_ms: now,
        };
        let mut next = state.clone();
        next.operations.insert(key, record.clone());
        self.persist(&next)?;
        *state = next;
        Ok(ReserveOutcome::Created(record))
    }

    /// Looks up one operation in one exact scope.
    pub fn get(
        &self,
        scope: &OperationScope,
        operation_id: &str,
    ) -> Result<Option<OperationRecord>, OperationLedgerError> {
        scope.validate()?;
        validate_identifier("operation id", operation_id)?;
        let key = OperationKey {
            scope: scope.clone(),
            operation_id: operation_id.to_owned(),
        };
        Ok(self.lock_state().operations.get(&key).cloned())
    }

    /// Atomically verifies the phone's frozen revision and marks the operation
    /// accepted. Acceptance is persisted before this method returns.
    pub fn accept(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        observed_revision: u64,
    ) -> Result<OperationRecord, OperationLedgerError> {
        self.transition(scope, operation_id, |record, now| match record.status {
            OperationStatus::Reserved => {
                if record.expected_revision != observed_revision {
                    return Err(OperationLedgerError::RevisionMismatch {
                        operation_id: operation_id.to_owned(),
                        expected: record.expected_revision,
                        observed: observed_revision,
                    });
                }
                record.status = OperationStatus::Accepted;
                record.accepted_revision = Some(observed_revision);
                record.updated_at_ms = now;
                Ok(Some(record.clone()))
            }
            OperationStatus::Accepted
            | OperationStatus::Enqueued
            | OperationStatus::Running
            | OperationStatus::Completed
            | OperationStatus::Failed => Ok(None),
        })
    }

    /// Records the engine's successful acceptance of the operation ID.
    ///
    /// This is distinct from the desktop's `Accepted` state and from any turn
    /// identity. The stored engine request ID is never treated as a turn ID.
    pub fn mark_enqueued(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        engine_request_id: impl Into<String>,
    ) -> Result<OperationRecord, OperationLedgerError> {
        let engine_request_id = engine_request_id.into();
        validate_identifier("engine request id", &engine_request_id)?;
        self.transition(scope, operation_id, |record, now| match record.status {
            OperationStatus::Accepted => {
                record.status = OperationStatus::Enqueued;
                record.engine_request_id = Some(engine_request_id.clone());
                record.updated_at_ms = now;
                Ok(Some(record.clone()))
            }
            OperationStatus::Enqueued
            | OperationStatus::Running
            | OperationStatus::Completed
            | OperationStatus::Failed
                if record.engine_request_id.as_deref() == Some(&engine_request_id) =>
            {
                Ok(None)
            }
            OperationStatus::Enqueued
            | OperationStatus::Running
            | OperationStatus::Completed
            | OperationStatus::Failed => Err(OperationLedgerError::FinalStateConflict {
                operation_id: operation_id.to_owned(),
            }),
            OperationStatus::Reserved => Err(OperationLedgerError::InvalidTransition {
                operation_id: operation_id.to_owned(),
                from: record.status,
                to: OperationStatus::Enqueued,
            }),
        })
    }

    /// Verifies the frozen revision again before execution or enqueueing.
    pub fn start(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        observed_revision: u64,
    ) -> Result<OperationRecord, OperationLedgerError> {
        self.transition(scope, operation_id, |record, now| match record.status {
            OperationStatus::Reserved => Err(OperationLedgerError::InvalidTransition {
                operation_id: operation_id.to_owned(),
                from: record.status,
                to: OperationStatus::Running,
            }),
            OperationStatus::Accepted | OperationStatus::Enqueued => {
                if record.expected_revision != observed_revision {
                    return Err(OperationLedgerError::RevisionMismatch {
                        operation_id: operation_id.to_owned(),
                        expected: record.expected_revision,
                        observed: observed_revision,
                    });
                }
                record.status = OperationStatus::Running;
                record.updated_at_ms = now;
                Ok(Some(record.clone()))
            }
            OperationStatus::Running | OperationStatus::Completed | OperationStatus::Failed => {
                Ok(None)
            }
        })
    }

    /// Persists the durable journal message and turn that carried the request.
    ///
    /// The receipt's request ID must match the engine request ID recorded by
    /// `mark_enqueued`. An open turn remains `Running`; a matching `turn/end`
    /// completes a queue dispatch with the observed turn as its result identity.
    pub fn record_turn_receipt(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        receipt: PromptTurnReceipt,
    ) -> Result<OperationRecord, OperationLedgerError> {
        if receipt.turn_ended && receipt.turn.is_none() && receipt.turn_id.is_none() {
            return Err(OperationLedgerError::InvalidData(
                "an ended turn receipt needs a turn identity",
            ));
        }
        self.transition(scope, operation_id, |record, now| {
            let has_turn = receipt.turn.is_some() || receipt.turn_id.is_some();
            let target = match (has_turn, receipt.turn_ended) {
                (true, true) => OperationStatus::Completed,
                (true, false) => OperationStatus::Running,
                (false, _) => OperationStatus::Enqueued,
            };
            if record.kind != OperationKind::QueueDispatch {
                return Err(OperationLedgerError::InvalidTransition {
                    operation_id: operation_id.to_owned(),
                    from: record.status,
                    to: target,
                });
            }
            if record.engine_request_id.as_deref() != Some(receipt.request_id.as_str()) {
                return Err(OperationLedgerError::FinalStateConflict {
                    operation_id: operation_id.to_owned(),
                });
            }
            match record.status {
                OperationStatus::Enqueued | OperationStatus::Running => {
                    if let Some(existing) = record.turn_receipt.as_ref() {
                        if existing.message_id != receipt.message_id
                            || existing.turn.is_some() && existing.turn != receipt.turn
                            || existing.turn_id.is_some() && existing.turn_id != receipt.turn_id
                        {
                            return Err(OperationLedgerError::FinalStateConflict {
                                operation_id: operation_id.to_owned(),
                            });
                        }
                    }
                    let result_id = if receipt.turn_ended {
                        receipt
                            .turn_id
                            .clone()
                            .or_else(|| receipt.turn.map(|turn| format!("turn:{turn}")))
                    } else {
                        None
                    };
                    record.status = target;
                    record.turn_receipt = Some(receipt);
                    record.result_id = result_id;
                    record.failure_code = None;
                    record.updated_at_ms = now;
                    Ok(Some(record.clone()))
                }
                OperationStatus::Completed if record.turn_receipt.as_ref() == Some(&receipt) => {
                    Ok(None)
                }
                OperationStatus::Completed => Err(OperationLedgerError::FinalStateConflict {
                    operation_id: operation_id.to_owned(),
                }),
                OperationStatus::Reserved | OperationStatus::Accepted | OperationStatus::Failed => {
                    Err(OperationLedgerError::InvalidTransition {
                        operation_id: operation_id.to_owned(),
                        from: record.status,
                        to: target,
                    })
                }
            }
        })
    }

    /// Persists a protocol-issued turn ID such as Codex `turn/start` returns.
    ///
    /// This shape is separate from a DSH journal receipt because it proves a
    /// real turn identity but not a journal message/config correlation.
    pub fn record_engine_turn_receipt(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        receipt: PromptEngineTurnReceipt,
    ) -> Result<OperationRecord, OperationLedgerError> {
        self.transition(scope, operation_id, |record, now| {
            let target = if receipt.turn_ended {
                OperationStatus::Completed
            } else {
                OperationStatus::Running
            };
            if record.kind != OperationKind::QueueDispatch {
                return Err(OperationLedgerError::InvalidTransition {
                    operation_id: operation_id.to_owned(),
                    from: record.status,
                    to: target,
                });
            }
            if record.engine_request_id.as_deref() != Some(receipt.request_id.as_str()) {
                return Err(OperationLedgerError::FinalStateConflict {
                    operation_id: operation_id.to_owned(),
                });
            }
            match record.status {
                OperationStatus::Enqueued | OperationStatus::Running => {
                    if let Some(existing) = record.engine_turn_receipt.as_ref() {
                        if existing.turn_id != receipt.turn_id
                            || existing.message_id != receipt.message_id
                        {
                            return Err(OperationLedgerError::FinalStateConflict {
                                operation_id: operation_id.to_owned(),
                            });
                        }
                    }
                    record.status = target;
                    record.engine_turn_receipt = Some(receipt.clone());
                    record.result_id = receipt.turn_ended.then_some(receipt.turn_id);
                    record.failure_code = None;
                    record.updated_at_ms = now;
                    Ok(Some(record.clone()))
                }
                OperationStatus::Completed
                    if record.engine_turn_receipt.as_ref() == Some(&receipt) =>
                {
                    Ok(None)
                }
                OperationStatus::Completed => Err(OperationLedgerError::FinalStateConflict {
                    operation_id: operation_id.to_owned(),
                }),
                OperationStatus::Reserved | OperationStatus::Accepted | OperationStatus::Failed => {
                    Err(OperationLedgerError::InvalidTransition {
                        operation_id: operation_id.to_owned(),
                        from: record.status,
                        to: target,
                    })
                }
            }
        })
    }

    /// Persists a successful final state before an event or response is sent.
    ///
    /// Repeating the same successful result is idempotent.
    pub fn complete(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        result_id: Option<String>,
    ) -> Result<OperationRecord, OperationLedgerError> {
        if let Some(result_id) = result_id.as_deref() {
            validate_identifier("result id", result_id)?;
        }
        self.transition(scope, operation_id, |record, now| match record.status {
            OperationStatus::Accepted | OperationStatus::Enqueued | OperationStatus::Running => {
                record.status = OperationStatus::Completed;
                record.result_id = result_id.clone();
                record.failure_code = None;
                record.updated_at_ms = now;
                Ok(Some(record.clone()))
            }
            OperationStatus::Completed if record.result_id == result_id => Ok(None),
            OperationStatus::Completed => Err(OperationLedgerError::FinalStateConflict {
                operation_id: operation_id.to_owned(),
            }),
            OperationStatus::Reserved | OperationStatus::Failed => {
                Err(OperationLedgerError::InvalidTransition {
                    operation_id: operation_id.to_owned(),
                    from: record.status,
                    to: OperationStatus::Completed,
                })
            }
        })
    }

    /// Persists a failed final state before an event or response is sent.
    ///
    /// A reserved operation may fail during acceptance checks. Repeating the
    /// same public failure code is idempotent.
    pub fn fail(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        failure_code: impl Into<String>,
    ) -> Result<OperationRecord, OperationLedgerError> {
        let failure_code = failure_code.into();
        validate_identifier("failure code", &failure_code)?;
        self.transition(scope, operation_id, |record, now| match record.status {
            OperationStatus::Reserved
            | OperationStatus::Accepted
            | OperationStatus::Enqueued
            | OperationStatus::Running => {
                record.status = OperationStatus::Failed;
                record.result_id = None;
                record.failure_code = Some(failure_code.clone());
                record.updated_at_ms = now;
                Ok(Some(record.clone()))
            }
            OperationStatus::Failed if record.failure_code.as_deref() == Some(&failure_code) => {
                Ok(None)
            }
            OperationStatus::Failed => Err(OperationLedgerError::FinalStateConflict {
                operation_id: operation_id.to_owned(),
            }),
            OperationStatus::Completed => Err(OperationLedgerError::InvalidTransition {
                operation_id: operation_id.to_owned(),
                from: record.status,
                to: OperationStatus::Failed,
            }),
        })
    }

    fn transition<F>(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        apply: F,
    ) -> Result<OperationRecord, OperationLedgerError>
    where
        F: FnOnce(
            &mut OperationRecord,
            i64,
        ) -> Result<Option<OperationRecord>, OperationLedgerError>,
    {
        scope.validate()?;
        validate_identifier("operation id", operation_id)?;
        let key = OperationKey {
            scope: scope.clone(),
            operation_id: operation_id.to_owned(),
        };
        let mut state = self.lock_state();
        let mut next = state.clone();
        let record =
            next.operations
                .get_mut(&key)
                .ok_or_else(|| OperationLedgerError::NotFound {
                    operation_id: operation_id.to_owned(),
                })?;
        let changed = apply(record, crate::pairing::now_ms())?;
        let answer = changed.unwrap_or_else(|| record.clone());
        if state.operations.get(&key) != Some(&answer) {
            record.validate()?;
            self.persist(&next)?;
            *state = next;
        }
        Ok(answer)
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, LedgerState> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn persist(&self, state: &LedgerState) -> Result<(), OperationLedgerError> {
        let mut operations = state.operations.values().cloned().collect::<Vec<_>>();
        operations.sort_by_cached_key(OperationRecord::key);
        let persisted = PersistedLedger {
            schema_version: SCHEMA_VERSION,
            operations,
        };
        let mut bytes = serde_json::to_vec_pretty(&persisted)?;
        bytes.push(b'\n');
        atomic_write(&self.path, &bytes)?;
        Ok(())
    }
}

/// The default ledger path, beside the device roster and other durable state.
pub fn default_operation_ledger_path() -> PathBuf {
    agi_platform::data_dir().join("operation-ledger.json")
}

/// Returns a lower-case SHA-256 for canonical request bytes.
///
/// Callers must use a stable encoding and include all fields that make two
/// requests semantically different, including the expected turn configuration.
/// The canonical bytes themselves are not persisted.
pub fn request_fingerprint(canonical_request: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(canonical_request);
    format!("{:x}", hasher.finalize())
}

fn decode_state(bytes: &[u8]) -> Result<LedgerState, OperationLedgerError> {
    let persisted: PersistedLedger = serde_json::from_slice(bytes)?;
    if !matches!(persisted.schema_version, 1 | SCHEMA_VERSION) {
        return Err(OperationLedgerError::InvalidData(
            "unsupported operation ledger schema",
        ));
    }
    let mut operations = BTreeMap::new();
    for record in persisted.operations {
        record.validate()?;
        if operations.insert(record.key(), record).is_some() {
            return Err(OperationLedgerError::InvalidData(
                "duplicate scoped operation in ledger",
            ));
        }
    }
    Ok(LedgerState { operations })
}

fn validate_text(
    label: &'static str,
    value: &str,
    max_bytes: usize,
) -> Result<(), OperationLedgerError> {
    if value.is_empty() || value.len() > max_bytes || value.chars().any(char::is_control) {
        return Err(OperationLedgerError::InvalidData(label));
    }
    Ok(())
}

fn validate_identifier(label: &'static str, value: &str) -> Result<(), OperationLedgerError> {
    if value.len() > OPERATION_ID_MAX_BYTES {
        return Err(OperationLedgerError::InvalidData(label));
    }
    validate_text(label, value, OPERATION_ID_MAX_BYTES)
}

fn validate_optional_text(
    label: &'static str,
    value: Option<&str>,
) -> Result<(), OperationLedgerError> {
    match value {
        Some(value) => validate_text(label, value, PUBLIC_TEXT_MAX_BYTES),
        None => Ok(()),
    }
}

fn validate_optional_public_text(
    label: &'static str,
    value: Option<&str>,
) -> Result<(), OperationLedgerError> {
    match value {
        Some(value) => validate_text(label, value, PUBLIC_TEXT_MAX_BYTES),
        None => Ok(()),
    }
}

fn validate_fingerprint(value: &str) -> Result<(), OperationLedgerError> {
    if value.len() != FINGERPRINT_BYTES || !value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(OperationLedgerError::InvalidData(
            "request fingerprint must be a SHA-256 hex digest",
        ));
    }
    Ok(())
}

fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("operation-ledger.json");
    let temp = parent.join(format!(".{file_name}.{}.tmp", uuid::Uuid::new_v4()));

    let result = (|| {
        let mut options = OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        replace_file(&temp, path)?;
        #[cfg(unix)]
        File::open(parent)?.sync_all()?;
        Ok(())
    })();

    if result.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    result
}

#[cfg(not(windows))]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    std::fs::rename(temp, path)
}

#[cfg(windows)]
fn replace_file(temp: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "Kernel32")]
    extern "system" {
        fn MoveFileExW(
            existing_file_name: *const u16,
            new_file_name: *const u16,
            flags: u32,
        ) -> i32;
    }

    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;
    const MOVEFILE_WRITE_THROUGH: u32 = 0x8;

    let existing = temp
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let destination = path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect::<Vec<_>>();
    let result = unsafe {
        MoveFileExW(
            existing.as_ptr(),
            destination.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if result == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scope(session: &str) -> OperationScope {
        OperationScope::new(
            "https://server.example",
            Some("account-1".to_owned()),
            "device-1",
            "dsh",
            Some(session.to_owned()),
        )
    }

    fn request(id: &str, fingerprint: &str, revision: u64) -> OperationRequest {
        OperationRequest::new(id, OperationKind::SessionSettings, fingerprint, revision)
    }

    fn fingerprint(seed: &str) -> String {
        request_fingerprint(seed.as_bytes())
    }

    #[test]
    fn schema_one_ledgers_upgrade_without_losing_operations() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        std::fs::write(&path, r#"{"schemaVersion":1,"operations":[]}"#).unwrap();

        let ledger = OperationLedger::open(&path).unwrap();
        ledger
            .reserve(
                &scope("session-1"),
                request("operation-1", &fingerprint("request"), 1),
            )
            .unwrap();
        drop(ledger);

        let value: serde_json::Value =
            serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
        assert_eq!(value["schemaVersion"], 2);
        assert_eq!(value["operations"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn reservation_is_durable_and_reopens_as_the_same_operation() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        let scope = scope("session-1");
        let request = request("operation-1", &fingerprint("first"), 7);

        let first = OperationLedger::open(&path).unwrap();
        let created = first.reserve(&scope, request.clone()).unwrap();
        assert!(created.was_created());
        assert_eq!(created.record().status, OperationStatus::Reserved);
        drop(first);

        assert!(path.exists());
        let reopened = OperationLedger::open(&path).unwrap();
        let found = reopened.get(&scope, "operation-1").unwrap().unwrap();
        assert_eq!(found.status, OperationStatus::Reserved);
        let existing = reopened.reserve(&scope, request).unwrap();
        assert!(!existing.was_created());
        assert_eq!(existing.record(), &found);
    }

    #[test]
    fn same_id_with_different_request_metadata_is_rejected() {
        let temp = tempfile::tempdir().unwrap();
        let ledger = OperationLedger::open(temp.path().join("operation-ledger.json")).unwrap();
        let scope = scope("session-1");
        ledger
            .reserve(&scope, request("operation-1", &fingerprint("first"), 7))
            .unwrap();

        let error = ledger
            .reserve(
                &scope,
                OperationRequest::new(
                    "operation-1",
                    OperationKind::QueueDispatch,
                    fingerprint("second"),
                    7,
                ),
            )
            .unwrap_err();
        assert!(matches!(error, OperationLedgerError::Conflict { .. }));
    }

    #[test]
    fn revision_is_checked_at_accept_and_start_and_final_state_is_durable() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        let scope = scope("session-1");
        let request = request("operation-1", &fingerprint("frozen request"), 7);
        let ledger = OperationLedger::open(&path).unwrap();
        ledger.reserve(&scope, request.clone()).unwrap();

        let mismatch = ledger.accept(&scope, "operation-1", 8).unwrap_err();
        assert!(matches!(
            mismatch,
            OperationLedgerError::RevisionMismatch { .. }
        ));
        assert_eq!(
            ledger.get(&scope, "operation-1").unwrap().unwrap().status,
            OperationStatus::Reserved
        );

        let accepted = ledger.accept(&scope, "operation-1", 7).unwrap();
        assert_eq!(accepted.status, OperationStatus::Accepted);
        assert_eq!(accepted.accepted_revision, Some(7));
        drop(ledger);

        let ledger = OperationLedger::open(&path).unwrap();
        assert_eq!(
            ledger.reserve(&scope, request).unwrap().record().status,
            OperationStatus::Accepted
        );
        assert!(matches!(
            ledger.start(&scope, "operation-1", 8).unwrap_err(),
            OperationLedgerError::RevisionMismatch { .. }
        ));
        ledger.start(&scope, "operation-1", 7).unwrap();
        ledger
            .complete(&scope, "operation-1", Some("session-created".to_owned()))
            .unwrap();
        ledger
            .complete(&scope, "operation-1", Some("session-created".to_owned()))
            .unwrap();
        assert!(matches!(
            ledger
                .complete(&scope, "operation-1", Some("other-session".to_owned()))
                .unwrap_err(),
            OperationLedgerError::FinalStateConflict { .. }
        ));
        drop(ledger);

        let reopened = OperationLedger::open(&path).unwrap();
        let completed = reopened.get(&scope, "operation-1").unwrap().unwrap();
        assert_eq!(completed.status, OperationStatus::Completed);
        assert_eq!(completed.result_id.as_deref(), Some("session-created"));
    }

    #[test]
    fn engine_acceptance_and_journal_turn_are_distinct_durable_stages() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        let scope = scope("session-1");
        let ledger = OperationLedger::open(&path).unwrap();
        ledger
            .reserve(
                &scope,
                OperationRequest::new(
                    "operation-1",
                    OperationKind::QueueDispatch,
                    fingerprint("queued prompt"),
                    7,
                ),
            )
            .unwrap();
        ledger.accept(&scope, "operation-1", 7).unwrap();
        let enqueued = ledger
            .mark_enqueued(&scope, "operation-1", "operation-1")
            .unwrap();
        assert_eq!(enqueued.status, OperationStatus::Enqueued);
        assert_eq!(enqueued.engine_request_id.as_deref(), Some("operation-1"));
        assert!(enqueued.turn_receipt.is_none());
        assert!(enqueued.result_id.is_none());
        drop(ledger);

        let ledger = OperationLedger::open(&path).unwrap();
        let message_only = ledger
            .record_turn_receipt(
                &scope,
                "operation-1",
                PromptTurnReceipt {
                    request_id: "operation-1".to_string(),
                    message_id: "message-1".to_string(),
                    turn: None,
                    turn_id: None,
                    config: agi_engine::PromptTurnConfig::default(),
                    turn_ended: false,
                    end_reason: None,
                },
            )
            .unwrap();
        assert_eq!(message_only.status, OperationStatus::Enqueued);
        assert!(message_only.result_id.is_none());
        drop(ledger);

        let ledger = OperationLedger::open(&path).unwrap();
        let running = ledger
            .record_turn_receipt(
                &scope,
                "operation-1",
                PromptTurnReceipt {
                    request_id: "operation-1".to_string(),
                    message_id: "message-1".to_string(),
                    turn: Some(2),
                    turn_id: None,
                    config: agi_engine::PromptTurnConfig {
                        provider: Some("provider-1".to_string()),
                        model: Some("model-1".to_string()),
                        reasoning_effort: Some("high".to_string()),
                        permission: Some("workspace-write".to_string()),
                    },
                    turn_ended: false,
                    end_reason: None,
                },
            )
            .unwrap();
        assert_eq!(running.status, OperationStatus::Running);
        assert_eq!(
            running
                .turn_receipt
                .as_ref()
                .and_then(|receipt| receipt.turn),
            Some(2)
        );
        assert!(running.result_id.is_none());
        drop(ledger);

        let ledger = OperationLedger::open(&path).unwrap();
        let completed = ledger
            .record_turn_receipt(
                &scope,
                "operation-1",
                PromptTurnReceipt {
                    request_id: "operation-1".to_string(),
                    message_id: "message-1".to_string(),
                    turn: Some(2),
                    turn_id: None,
                    config: running.turn_receipt.as_ref().unwrap().config.clone(),
                    turn_ended: true,
                    end_reason: Some("completed".to_string()),
                },
            )
            .unwrap();
        assert_eq!(completed.status, OperationStatus::Completed);
        assert_eq!(completed.result_id.as_deref(), Some("turn:2"));
        drop(ledger);

        let reopened = OperationLedger::open(&path).unwrap();
        let found = reopened.get(&scope, "operation-1").unwrap().unwrap();
        assert_eq!(found.status, OperationStatus::Completed);
        assert_eq!(found.engine_request_id.as_deref(), Some("operation-1"));
        assert_eq!(
            found.turn_receipt.as_ref().and_then(|receipt| receipt.turn),
            Some(2)
        );
    }

    #[test]
    fn another_scope_cannot_see_or_claim_the_same_operation_id() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        let ledger = OperationLedger::open(&path).unwrap();
        let first_scope = scope("session-1");
        let second_scope = scope("session-2");

        ledger
            .reserve(
                &first_scope,
                request("operation-1", &fingerprint("first"), 3),
            )
            .unwrap();
        assert!(ledger.get(&second_scope, "operation-1").unwrap().is_none());
        let second = ledger
            .reserve(
                &second_scope,
                request("operation-1", &fingerprint("second"), 9),
            )
            .unwrap();
        assert!(second.was_created());

        let first = ledger.get(&first_scope, "operation-1").unwrap().unwrap();
        let second = ledger.get(&second_scope, "operation-1").unwrap().unwrap();
        assert_eq!(first.expected_revision, 3);
        assert_eq!(second.expected_revision, 9);
        drop(ledger);

        let reopened = OperationLedger::open(&path).unwrap();
        assert_eq!(
            reopened
                .get(&first_scope, "operation-1")
                .unwrap()
                .unwrap()
                .expected_revision,
            3
        );
        assert_eq!(
            reopened
                .get(&second_scope, "operation-1")
                .unwrap()
                .unwrap()
                .expected_revision,
            9
        );
    }

    #[test]
    fn protocol_turn_receipt_is_persisted_without_using_the_request_as_its_turn() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        let scope = scope("session-1");
        let ledger = OperationLedger::open(&path).unwrap();
        ledger
            .reserve(
                &scope,
                OperationRequest::new(
                    "operation-1",
                    OperationKind::QueueDispatch,
                    fingerprint("codex prompt"),
                    1,
                ),
            )
            .unwrap();
        ledger.accept(&scope, "operation-1", 1).unwrap();
        ledger
            .mark_enqueued(&scope, "operation-1", "operation-1")
            .unwrap();
        let running = ledger
            .record_engine_turn_receipt(
                &scope,
                "operation-1",
                agi_engine::PromptEngineTurnReceipt {
                    request_id: "operation-1".to_string(),
                    message_id: "operation-1".to_string(),
                    turn_id: "turn-9".to_string(),
                    turn_ended: false,
                },
            )
            .unwrap();
        assert_eq!(running.status, OperationStatus::Running);
        assert_eq!(
            running
                .engine_turn_receipt
                .as_ref()
                .map(|receipt| receipt.turn_id.as_str()),
            Some("turn-9")
        );
        assert!(running.result_id.is_none());
        drop(ledger);

        let reopened = OperationLedger::open(&path).unwrap();
        let completed = reopened
            .record_engine_turn_receipt(
                &scope,
                "operation-1",
                agi_engine::PromptEngineTurnReceipt {
                    request_id: "operation-1".to_string(),
                    message_id: "operation-1".to_string(),
                    turn_id: "turn-9".to_string(),
                    turn_ended: true,
                },
            )
            .unwrap();
        assert_eq!(completed.status, OperationStatus::Completed);
        assert_eq!(completed.result_id.as_deref(), Some("turn-9"));
    }

    #[test]
    fn a_failure_from_reservation_is_also_a_final_durable_state() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        let scope = scope("session-1");
        let ledger = OperationLedger::open(&path).unwrap();
        ledger
            .reserve(&scope, request("operation-1", &fingerprint("request"), 4))
            .unwrap();
        ledger
            .fail(&scope, "operation-1", "revision-conflict")
            .unwrap();
        ledger
            .fail(&scope, "operation-1", "revision-conflict")
            .unwrap();
        drop(ledger);

        let reopened = OperationLedger::open(&path).unwrap();
        let failed = reopened.get(&scope, "operation-1").unwrap().unwrap();
        assert_eq!(failed.status, OperationStatus::Failed);
        assert_eq!(failed.failure_code.as_deref(), Some("revision-conflict"));
    }

    #[cfg(unix)]
    #[test]
    fn ledger_file_is_owner_only() {
        use std::os::unix::fs::PermissionsExt;

        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("operation-ledger.json");
        let ledger = OperationLedger::open(&path).unwrap();
        ledger
            .reserve(
                &scope("session-1"),
                request("operation-1", &fingerprint("request"), 1),
            )
            .unwrap();
        assert_eq!(
            std::fs::metadata(path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
