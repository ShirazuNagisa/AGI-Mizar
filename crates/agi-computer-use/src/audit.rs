use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::error::CuaErrorCode;

pub const AUDIT_RETENTION_DAYS: u64 = 30;
pub const DEFAULT_AUDIT_MAX_BYTES: u64 = 2 * 1024 * 1024;
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditKind {
    Tool,
    Approval,
    BridgeDisconnected,
    IdleStop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuditResult {
    Ok,
    Denied,
    Error,
    Cancelled,
    Expired,
    Disconnected,
    Stopped,
}

/// Content-free Computer Use audit metadata. This type intentionally has no
/// field for prompts, AX text, screenshots, clipboard data, or window titles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditRecord {
    pub timestamp_unix_ms: u64,
    pub kind: AuditKind,
    pub client_id: Option<String>,
    pub session_id: Option<String>,
    pub app_bundle_id: Option<String>,
    pub window_id: Option<String>,
    pub tool: Option<String>,
    pub result: AuditResult,
    pub error_code: Option<CuaErrorCode>,
    pub action_digest: Option<String>,
    pub protocol_fingerprint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditToolMetadata {
    pub timestamp_unix_ms: u64,
    pub client_id: String,
    pub session_id: String,
    pub app_bundle_id: Option<String>,
    pub window_id: Option<String>,
    pub tool: String,
    pub result: AuditResult,
    pub error_code: Option<CuaErrorCode>,
    pub action_digest: Option<String>,
    pub protocol_fingerprint: Option<String>,
}

impl AuditRecord {
    pub fn tool(metadata: AuditToolMetadata) -> Self {
        Self {
            timestamp_unix_ms: metadata.timestamp_unix_ms,
            kind: AuditKind::Tool,
            client_id: Some(metadata.client_id),
            session_id: Some(metadata.session_id),
            app_bundle_id: metadata.app_bundle_id,
            window_id: metadata.window_id,
            tool: Some(metadata.tool),
            result: metadata.result,
            error_code: metadata.error_code,
            action_digest: metadata.action_digest,
            protocol_fingerprint: metadata.protocol_fingerprint,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditSnapshot {
    pub persistent: bool,
    pub records: Option<usize>,
    pub last_error: Option<String>,
    pub retention_days: u64,
    pub capacity_bytes: u64,
}

impl AuditSnapshot {
    pub fn disabled() -> Self {
        Self {
            persistent: false,
            records: Some(0),
            last_error: None,
            retention_days: AUDIT_RETENTION_DAYS,
            capacity_bytes: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditTail {
    pub persistent: bool,
    pub records: Vec<AuditRecord>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AuditClearAck {
    pub cleared: bool,
    pub error: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum AuditError {
    #[error("audit I/O error: {0}")]
    Io(#[from] io::Error),
    #[error("audit record exceeds the configured capacity")]
    RecordTooLarge,
    #[error("audit JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

pub trait AuditSink: Send + Sync {
    fn persistent(&self) -> bool;

    fn capacity_bytes(&self) -> u64 {
        0
    }

    fn append(&self, _record: &AuditRecord) -> Result<(), AuditError> {
        Ok(())
    }

    fn clear(&self) -> Result<(), AuditError> {
        Ok(())
    }

    fn tail(&self, _limit: usize) -> Result<Vec<AuditRecord>, AuditError> {
        Ok(Vec::new())
    }

    fn count(&self) -> Result<usize, AuditError> {
        Ok(0)
    }
}

#[derive(Debug, Default)]
pub struct NoopAuditSink;

impl AuditSink for NoopAuditSink {
    fn persistent(&self) -> bool {
        false
    }
}

#[derive(Debug)]
pub struct FileAuditSink {
    path: PathBuf,
    max_bytes: u64,
    retention_days: u64,
    lock: Mutex<()>,
}

impl FileAuditSink {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self::with_limits(path, DEFAULT_AUDIT_MAX_BYTES, AUDIT_RETENTION_DAYS)
    }

    pub fn with_limits(path: impl Into<PathBuf>, max_bytes: u64, retention_days: u64) -> Self {
        Self {
            path: path.into(),
            max_bytes: max_bytes.max(1),
            retention_days: retention_days.max(1),
            lock: Mutex::new(()),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    fn rotated_path(&self) -> PathBuf {
        self.path.with_extension("jsonl.1")
    }

    fn cutoff_unix_ms(&self, now_unix_ms: u64) -> u64 {
        now_unix_ms.saturating_sub(self.retention_days.saturating_mul(DAY_MS))
    }

    fn ensure_parent(&self) -> Result<(), AuditError> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        Ok(())
    }

    fn rewrite_retained(&self, path: &Path, cutoff_unix_ms: u64) -> Result<(), AuditError> {
        if !path.exists() {
            return Ok(());
        }
        let records = read_records(path)?;
        let retained: Vec<AuditRecord> = records
            .into_iter()
            .filter(|record| record.timestamp_unix_ms >= cutoff_unix_ms)
            .collect();
        let temp = path.with_extension("jsonl.tmp");
        {
            let mut file = open_private(&temp, false)?;
            for record in &retained {
                serde_json::to_writer(&mut file, record)?;
                file.write_all(b"\n")?;
            }
            file.flush()?;
        }
        fs::rename(&temp, path)?;
        Ok(())
    }

    fn rotate_if_needed(&self, incoming: usize) -> Result<(), AuditError> {
        if !self.path.exists() {
            return Ok(());
        }
        let current = fs::metadata(&self.path)?.len();
        if current.saturating_add(incoming as u64) <= self.max_bytes {
            return Ok(());
        }
        let rotated = self.rotated_path();
        let _ = fs::remove_file(&rotated);
        fs::rename(&self.path, rotated)?;
        Ok(())
    }
}

impl AuditSink for FileAuditSink {
    fn persistent(&self) -> bool {
        true
    }

    fn capacity_bytes(&self) -> u64 {
        self.max_bytes.saturating_mul(2)
    }

    fn append(&self, record: &AuditRecord) -> Result<(), AuditError> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        self.ensure_parent()?;
        let encoded = serde_json::to_vec(record)?;
        if encoded.len() as u64 > self.max_bytes {
            return Err(AuditError::RecordTooLarge);
        }
        self.rotate_if_needed(encoded.len().saturating_add(1))?;
        {
            let mut file = open_private(&self.path, true)?;
            file.write_all(&encoded)?;
            file.write_all(b"\n")?;
            file.flush()?;
        }
        let cutoff = self.cutoff_unix_ms(now_unix_ms());
        self.rewrite_retained(&self.path, cutoff)?;
        self.rewrite_retained(&self.rotated_path(), cutoff)?;
        Ok(())
    }

    fn clear(&self) -> Result<(), AuditError> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        for path in [self.path.clone(), self.rotated_path()] {
            match fs::remove_file(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(AuditError::Io(error)),
            }
        }
        Ok(())
    }

    fn tail(&self, limit: usize) -> Result<Vec<AuditRecord>, AuditError> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        let mut records = Vec::new();
        if self.rotated_path().exists() {
            records.extend(read_records(&self.rotated_path())?);
        }
        if self.path.exists() {
            records.extend(read_records(&self.path)?);
        }
        records.sort_by_key(|record| record.timestamp_unix_ms);
        if records.len() > limit {
            records.drain(..records.len() - limit);
        }
        Ok(records)
    }

    fn count(&self) -> Result<usize, AuditError> {
        let _guard = self.lock.lock().unwrap_or_else(|error| error.into_inner());
        let mut count = 0;
        if self.rotated_path().exists() {
            count += read_records(&self.rotated_path())?.len();
        }
        if self.path.exists() {
            count += read_records(&self.path)?.len();
        }
        Ok(count)
    }
}

fn read_records(path: &Path) -> Result<Vec<AuditRecord>, AuditError> {
    let content = fs::read_to_string(path)?;
    Ok(content
        .lines()
        .filter_map(|line| serde_json::from_str::<AuditRecord>(line).ok())
        .collect())
}

fn open_private(path: &Path, append: bool) -> Result<fs::File, AuditError> {
    let mut options = OpenOptions::new();
    options.create(true).write(true);
    if append {
        options.append(true);
    } else {
        options.truncate(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(file)
}

fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(timestamp_unix_ms: u64) -> AuditRecord {
        AuditRecord::tool(AuditToolMetadata {
            timestamp_unix_ms,
            client_id: "client".to_string(),
            session_id: "session".to_string(),
            app_bundle_id: Some("com.example.app".to_string()),
            window_id: Some("1".to_string()),
            tool: "click".to_string(),
            result: AuditResult::Ok,
            error_code: None,
            action_digest: Some("digest".to_string()),
            protocol_fingerprint: Some("agi-cua/1".to_string()),
        })
    }

    #[test]
    fn file_sink_is_bounded_private_retained_and_clearable() {
        let dir = std::env::temp_dir().join(format!(
            "agi-cua-audit-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("computer-use-audit.jsonl");
        let sink = FileAuditSink::with_limits(&path, 512, 30);
        let now = now_unix_ms();
        for index in 0..40 {
            sink.append(&record(now.saturating_sub(40 - index)))
                .unwrap();
        }
        assert!(fs::metadata(&path).unwrap().len() <= 512);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert!(sink.count().unwrap() <= 40);
        assert!(!sink.tail(5).unwrap().is_empty());

        sink.append(&record(now.saturating_sub(31 * DAY_MS)))
            .unwrap();
        assert!(sink
            .tail(100)
            .unwrap()
            .iter()
            .all(|record| record.timestamp_unix_ms >= now.saturating_sub(30 * DAY_MS)));

        sink.clear().unwrap();
        assert_eq!(sink.count().unwrap(), 0);
        let _ = fs::remove_dir_all(dir);
    }
}
