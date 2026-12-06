use std::path::PathBuf;
use std::sync::Arc;

use tokio::sync::{Mutex, OnceCell};

use crate::operation_ledger::{
    OperationKind, OperationLedger, OperationLedgerError, OperationRecord, OperationRequest,
    OperationScope, OperationStatus,
};
use agi_engine::{PromptEngineTurnReceipt, PromptTurnReceipt};

/// Failures a caller can map to a wire response without exposing disk paths.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OperationServiceError {
    Unavailable,
    Invalid,
    Conflict,
    Inconsistent,
}

/// One request's durable state after the create-specific reservation step.
pub(crate) struct BeginOperation {
    pub record: OperationRecord,
    pub execute: bool,
}

/// Owns the ledger and serializes its read-modify-write state transitions.
///
/// The ledger stays lazy so opening and syncing it happen on Tokio's blocking
/// pool, not on the async worker that is serving the phone handshake.
pub(crate) struct OperationService {
    path: PathBuf,
    ledger: OnceCell<Result<Arc<OperationLedger>, OperationServiceError>>,
    begin_gate: Mutex<()>,
}

impl OperationService {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self {
            path,
            ledger: OnceCell::new(),
            begin_gate: Mutex::new(()),
        }
    }

    pub(crate) async fn ready(&self) -> bool {
        self.ledger().await.is_ok()
    }

    pub(crate) async fn begin_create(
        &self,
        scope: OperationScope,
        operation_id: String,
        request_fingerprint: String,
    ) -> Result<BeginOperation, OperationServiceError> {
        self.begin(
            scope,
            OperationKind::SessionCreate,
            operation_id,
            request_fingerprint,
            0,
        )
        .await
    }

    pub(crate) async fn begin(
        &self,
        scope: OperationScope,
        kind: OperationKind,
        operation_id: String,
        request_fingerprint: String,
        expected_revision: u64,
    ) -> Result<BeginOperation, OperationServiceError> {
        let _gate = self.begin_gate.lock().await;
        let ledger = self.ledger().await?;
        let request = OperationRequest::new(
            operation_id.clone(),
            kind,
            request_fingerprint,
            expected_revision,
        );
        let reserve_scope = scope.clone();
        let reserve = {
            let ledger = Arc::clone(&ledger);
            run_blocking(move || ledger.reserve(&reserve_scope, request)).await?
        };
        let mut record = reserve.record().clone();

        if record.status == OperationStatus::Reserved {
            let accept_scope = scope.clone();
            let id = operation_id.clone();
            record = {
                let ledger = Arc::clone(&ledger);
                run_blocking(move || ledger.accept(&accept_scope, &id, expected_revision)).await?
            };
        }
        if record.status == OperationStatus::Accepted && kind != OperationKind::QueueDispatch {
            let start_scope = scope;
            let id = operation_id;
            record = {
                let ledger = Arc::clone(&ledger);
                run_blocking(move || ledger.start(&start_scope, &id, expected_revision)).await?
            };
        }

        let execute = match kind {
            OperationKind::QueueDispatch => record.status == OperationStatus::Accepted,
            OperationKind::SessionCreate | OperationKind::SessionSettings => {
                record.status == OperationStatus::Running
            }
        };
        Ok(BeginOperation { record, execute })
    }

    pub(crate) async fn status(
        &self,
        scope: &OperationScope,
        operation_id: &str,
    ) -> Result<Option<OperationRecord>, OperationServiceError> {
        let ledger = self.ledger().await?;
        ledger.get(scope, operation_id).map_err(map_ledger_error)
    }

    pub(crate) async fn complete(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        result_id: String,
    ) -> Result<OperationRecord, OperationServiceError> {
        let ledger = self.ledger().await?;
        let scope = scope.clone();
        let operation_id = operation_id.to_string();
        run_blocking(move || ledger.complete(&scope, &operation_id, Some(result_id))).await
    }

    pub(crate) async fn mark_enqueued(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        engine_request_id: String,
    ) -> Result<OperationRecord, OperationServiceError> {
        let ledger = self.ledger().await?;
        let scope = scope.clone();
        let operation_id = operation_id.to_string();
        run_blocking(move || ledger.mark_enqueued(&scope, &operation_id, engine_request_id)).await
    }

    pub(crate) async fn record_turn_receipt(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        receipt: PromptTurnReceipt,
    ) -> Result<OperationRecord, OperationServiceError> {
        let ledger = self.ledger().await?;
        let scope = scope.clone();
        let operation_id = operation_id.to_string();
        run_blocking(move || ledger.record_turn_receipt(&scope, &operation_id, receipt)).await
    }

    pub(crate) async fn record_engine_turn_receipt(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        receipt: PromptEngineTurnReceipt,
    ) -> Result<OperationRecord, OperationServiceError> {
        let ledger = self.ledger().await?;
        let scope = scope.clone();
        let operation_id = operation_id.to_string();
        run_blocking(move || ledger.record_engine_turn_receipt(&scope, &operation_id, receipt))
            .await
    }

    pub(crate) async fn fail(
        &self,
        scope: &OperationScope,
        operation_id: &str,
        failure_code: &str,
    ) -> Result<OperationRecord, OperationServiceError> {
        let ledger = self.ledger().await?;
        let scope = scope.clone();
        let operation_id = operation_id.to_string();
        let failure_code = failure_code.to_string();
        run_blocking(move || ledger.fail(&scope, &operation_id, failure_code)).await
    }

    async fn ledger(&self) -> Result<Arc<OperationLedger>, OperationServiceError> {
        self.ledger
            .get_or_init(|| async {
                let path = self.path.clone();
                match tokio::task::spawn_blocking(move || OperationLedger::open(path)).await {
                    Ok(Ok(ledger)) => Ok(Arc::new(ledger)),
                    Ok(Err(error)) => {
                        tracing::warn!("mizar: operation ledger unavailable: {error}");
                        Err(OperationServiceError::Unavailable)
                    }
                    Err(error) => {
                        tracing::warn!("mizar: operation ledger task failed: {error}");
                        Err(OperationServiceError::Unavailable)
                    }
                }
            })
            .await
            .clone()
    }
}

async fn run_blocking<T>(
    operation: impl FnOnce() -> Result<T, OperationLedgerError> + Send + 'static,
) -> Result<T, OperationServiceError>
where
    T: Send + 'static,
{
    match tokio::task::spawn_blocking(operation).await {
        Ok(result) => result.map_err(map_ledger_error),
        Err(error) => {
            tracing::warn!("mizar: operation ledger task failed: {error}");
            Err(OperationServiceError::Unavailable)
        }
    }
}

fn map_ledger_error(error: OperationLedgerError) -> OperationServiceError {
    match error {
        OperationLedgerError::Conflict { .. }
        | OperationLedgerError::RevisionMismatch { .. }
        | OperationLedgerError::FinalStateConflict { .. } => OperationServiceError::Conflict,
        OperationLedgerError::InvalidData(_) | OperationLedgerError::InvalidTransition { .. } => {
            OperationServiceError::Invalid
        }
        OperationLedgerError::NotFound { .. } => OperationServiceError::Inconsistent,
        OperationLedgerError::Io(_) | OperationLedgerError::Json(_) => {
            OperationServiceError::Unavailable
        }
    }
}
