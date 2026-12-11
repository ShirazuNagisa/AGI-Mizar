//! Incremental session and workspace projections for `session.catalog`.
//!
//! The catalog keeps a small, fixed window of complete projections per
//! authenticated scope. A cursor names one retained projection, so a delta can
//! be exact without keeping an unbounded change log. A cursor that fell out of
//! that window, belongs to another scope, or was never issued produces a full
//! reset instead.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use agi_protocol::engine::EngineId;
use serde::Serialize;
use serde_json::Value;

const CURSOR_PREFIX: &str = "sc1";
const MAX_SCOPES: usize = 32;
const MAX_SNAPSHOTS: usize = 6;

/// The exact host-authenticated view a cursor belongs to.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CatalogScope {
    pub engine: Option<EngineId>,
    /// Device identity plus the peer's current workspace authorization.
    pub subject: String,
}

/// The current rows authorized for one scope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogProjection {
    sessions: Vec<Value>,
    workspaces: Vec<Value>,
}

impl CatalogProjection {
    /// Build an ordered projection, rejecting duplicate row identities.
    pub fn new(
        sessions: impl IntoIterator<Item = Value>,
        workspaces: impl IntoIterator<Item = Value>,
    ) -> Result<Self, &'static str> {
        let mut projection = Self::default();
        let mut session_ids = HashSet::new();
        for row in sessions {
            let id = row
                .get("sessionId")
                .and_then(Value::as_str)
                .ok_or("a session row has no sessionId")?;
            if !session_ids.insert(id.to_string()) {
                return Err("session.catalog received duplicate session rows");
            }
            projection.sessions.push(row);
        }
        let mut workspace_ids = HashSet::new();
        for row in workspaces {
            let id = row
                .get("workspaceId")
                .and_then(Value::as_str)
                .ok_or("a workspace row has no workspaceId")?;
            if !workspace_ids.insert(id.to_string()) {
                return Err("session.catalog received duplicate workspace rows");
            }
            projection.workspaces.push(row);
        }
        Ok(projection)
    }
}

/// One `session.catalog` result.
#[derive(Debug, Clone, Serialize)]
pub struct CatalogResult {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    pub complete: bool,
    pub reset: bool,
    pub items: Vec<Value>,
    #[serde(rename = "workspaceItems")]
    pub workspace_items: Vec<Value>,
    /// Present in the previous complete projection and absent from this one.
    /// This retires an active row; it is not a claim that history was deleted.
    #[serde(rename = "retiredSessionIds")]
    pub retired_session_ids: Vec<String>,
    #[serde(rename = "removedWorkspaceIds")]
    pub removed_workspace_ids: Vec<String>,
}

impl CatalogResult {
    /// An incomplete read: no cursor promotion and no removals.
    pub fn incomplete() -> Self {
        Self {
            cursor: None,
            complete: false,
            reset: false,
            items: Vec::new(),
            workspace_items: Vec::new(),
            retired_session_ids: Vec::new(),
            removed_workspace_ids: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct Snapshot {
    revision: u64,
    projection: CatalogProjection,
    workspace_scanned_at: std::time::Instant,
}

struct ScopeState {
    token: String,
    latest_started: u64,
    last_touch: u64,
    next_revision: u64,
    snapshots: std::collections::VecDeque<Snapshot>,
}

impl ScopeState {
    fn new(token: String, latest_started: u64, last_touch: u64) -> Self {
        Self {
            token,
            latest_started,
            last_touch,
            next_revision: 1,
            snapshots: std::collections::VecDeque::new(),
        }
    }

    fn latest(&self) -> Option<&Snapshot> {
        self.snapshots.back()
    }

    fn cursor(&self, revision: u64) -> String {
        format!("{CURSOR_PREFIX}.{}.{}", self.token, revision)
    }

    fn response(&self, cursor: Option<&str>) -> CatalogResult {
        let Some(latest) = self.latest() else {
            return CatalogResult::incomplete();
        };
        let Some(requested) = cursor.and_then(|value| self.parse_cursor(value)) else {
            return self.full(latest);
        };
        let Some(previous) = self
            .snapshots
            .iter()
            .find(|snapshot| snapshot.revision == requested)
        else {
            return self.full(latest);
        };

        let previous_sessions = rows_by_id(&previous.projection.sessions, "sessionId");
        let latest_sessions = rows_by_id(&latest.projection.sessions, "sessionId");
        let items = latest
            .projection
            .sessions
            .iter()
            .filter(|row| {
                row_id(row, "sessionId")
                    .is_some_and(|id| previous_sessions.get(id).copied() != Some(*row))
            })
            .cloned()
            .collect();
        let retired_session_ids = previous
            .projection
            .sessions
            .iter()
            .filter_map(|row| row_id(row, "sessionId"))
            .filter(|id| !latest_sessions.contains_key(*id))
            .map(str::to_string)
            .collect();
        let previous_workspaces = rows_by_id(&previous.projection.workspaces, "workspaceId");
        let latest_workspaces = rows_by_id(&latest.projection.workspaces, "workspaceId");
        let workspace_items = latest
            .projection
            .workspaces
            .iter()
            .filter(|row| {
                row_id(row, "workspaceId")
                    .is_some_and(|id| previous_workspaces.get(id).copied() != Some(*row))
            })
            .cloned()
            .collect();
        let removed_workspace_ids = previous
            .projection
            .workspaces
            .iter()
            .filter_map(|row| row_id(row, "workspaceId"))
            .filter(|id| !latest_workspaces.contains_key(*id))
            .map(str::to_string)
            .collect();

        CatalogResult {
            cursor: Some(self.cursor(latest.revision)),
            complete: true,
            reset: false,
            items,
            workspace_items,
            retired_session_ids,
            removed_workspace_ids,
        }
    }

    fn full(&self, snapshot: &Snapshot) -> CatalogResult {
        CatalogResult {
            cursor: Some(self.cursor(snapshot.revision)),
            complete: true,
            reset: true,
            items: snapshot.projection.sessions.clone(),
            workspace_items: snapshot.projection.workspaces.clone(),
            retired_session_ids: Vec::new(),
            removed_workspace_ids: Vec::new(),
        }
    }

    fn parse_cursor(&self, cursor: &str) -> Option<u64> {
        let (scope, revision) = cursor.rsplit_once('.')?;
        let expected = format!("{CURSOR_PREFIX}.{}", self.token);
        (scope == expected).then(|| revision.parse().ok()).flatten()
    }

    fn push(
        &mut self,
        projection: CatalogProjection,
        last_touch: u64,
        workspace_scanned_at: std::time::Instant,
    ) -> &Snapshot {
        self.last_touch = last_touch;
        if self.latest().map(|snapshot| &snapshot.projection) != Some(&projection) {
            let revision = self.next_revision;
            self.next_revision += 1;
            self.snapshots.push_back(Snapshot {
                revision,
                projection,
                workspace_scanned_at,
            });
            while self.snapshots.len() > MAX_SNAPSHOTS {
                self.snapshots.pop_front();
            }
        } else if let Some(latest) = self.snapshots.back_mut() {
            latest.workspace_scanned_at = workspace_scanned_at;
        }
        self.latest()
            .expect("a catalog projection was just inserted or was already present")
    }
}

fn row_id<'a>(row: &'a Value, key: &str) -> Option<&'a str> {
    row.get(key).and_then(Value::as_str)
}

fn rows_by_id<'a>(rows: &'a [Value], key: &str) -> HashMap<&'a str, &'a Value> {
    rows.iter()
        .filter_map(|row| Some((row_id(row, key)?, row)))
        .collect()
}

fn workspace_cache_signature(rows: &[Value]) -> BTreeSet<(String, String)> {
    rows.iter()
        .filter_map(|row| {
            Some((
                row_id(row, "sessionId")?.to_string(),
                row_id(row, "cwd").unwrap_or_default().to_string(),
            ))
        })
        .collect()
}

/// Bounded catalog state shared by every socket on this host.
#[derive(Default)]
pub struct SessionCatalog {
    inner: Mutex<CatalogState>,
    next_ticket: AtomicU64,
}

#[derive(Default)]
struct CatalogState {
    next_touch: u64,
    scopes: HashMap<CatalogScope, ScopeState>,
}

impl SessionCatalog {
    /// Reserve this read's place in the ordering for one scope.
    pub fn begin(&self, scope: &CatalogScope) -> u64 {
        let ticket = self.next_ticket.fetch_add(1, Ordering::Relaxed) + 1;
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.next_touch += 1;
        let touch = state.next_touch;
        state
            .scopes
            .entry(scope.clone())
            .and_modify(|entry| {
                entry.latest_started = entry.latest_started.max(ticket);
                entry.last_touch = touch;
            })
            .or_insert_with(|| {
                ScopeState::new(uuid::Uuid::new_v4().simple().to_string(), ticket, touch)
            });
        while state.scopes.len() > MAX_SCOPES {
            let Some(oldest) = state
                .scopes
                .iter()
                .min_by_key(|(_, entry)| entry.last_touch)
                .map(|(scope, _)| scope.clone())
            else {
                break;
            };
            state.scopes.remove(&oldest);
        }
        ticket
    }

    /// Reuse a recent workspace scan only when the authorized session view is
    /// unchanged. Workspace membership can otherwise be a snapshot behind an
    /// archive or a peer ownership change.
    pub fn reusable_workspaces(
        &self,
        scope: &CatalogScope,
        cursor: Option<&str>,
        sessions: &[Value],
        max_age: std::time::Duration,
    ) -> Option<(Vec<Value>, std::time::Instant)> {
        let state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let current = state.scopes.get(scope)?;
        let latest = current.latest()?;
        let retained_cursor = cursor
            .and_then(|value| current.parse_cursor(value))
            .is_some_and(|revision| {
                current
                    .snapshots
                    .iter()
                    .any(|snapshot| snapshot.revision == revision)
            });
        if workspace_cache_signature(&latest.projection.sessions)
            != workspace_cache_signature(sessions)
            || !retained_cursor
            || latest.workspace_scanned_at.elapsed() > max_age
        {
            return None;
        }
        Some((
            latest.projection.workspaces.clone(),
            latest.workspace_scanned_at,
        ))
    }

    /// Publish a complete projection unless a newer read for this scope began.
    ///
    /// Returning the newest retained projection for a stale completion keeps
    /// that client's applied state monotonic as well.
    pub fn commit(
        &self,
        scope: &CatalogScope,
        ticket: u64,
        cursor: Option<&str>,
        projection: CatalogProjection,
        workspace_scanned_at: std::time::Instant,
    ) -> CatalogResult {
        let mut state = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.next_touch += 1;
        let touch = state.next_touch;
        let entry = state.scopes.entry(scope.clone()).or_insert_with(|| {
            ScopeState::new(uuid::Uuid::new_v4().simple().to_string(), ticket, touch)
        });
        entry.last_touch = touch;
        if ticket < entry.latest_started {
            return entry.response(cursor);
        }
        entry.latest_started = entry.latest_started.max(ticket);
        entry.push(projection, touch, workspace_scanned_at);
        entry.response(cursor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn scope(engine: EngineId, subject: &str) -> CatalogScope {
        CatalogScope {
            engine: Some(engine),
            subject: subject.to_string(),
        }
    }

    fn projection(sessions: &[(&str, i64)], workspaces: &[&str]) -> CatalogProjection {
        CatalogProjection::new(
            sessions.iter().map(
                |(id, updated)| json!({ "sessionId": format!("dsh:{id}"), "updatedAt": updated }),
            ),
            workspaces
                .iter()
                .map(|id| json!({ "workspaceId": format!("dsh:{id}") })),
        )
        .unwrap()
    }

    fn commit(
        catalog: &SessionCatalog,
        scope: &CatalogScope,
        ticket: u64,
        cursor: Option<&str>,
        projection: CatalogProjection,
    ) -> CatalogResult {
        catalog.commit(scope, ticket, cursor, projection, std::time::Instant::now())
    }

    #[test]
    fn a_cursor_returns_only_changes_and_retires_absence_from_a_complete_projection() {
        let catalog = SessionCatalog::default();
        let scope = scope(EngineId::Dsh, "device-a");
        let first_ticket = catalog.begin(&scope);
        let first = commit(
            &catalog,
            &scope,
            first_ticket,
            None,
            projection(&[("one", 1), ("two", 1)], &["alpha", "old"]),
        );
        assert!(first.complete && first.reset);
        assert_eq!(first.items.len(), 2);

        let second_ticket = catalog.begin(&scope);
        let second = commit(
            &catalog,
            &scope,
            second_ticket,
            first.cursor.as_deref(),
            projection(&[("one", 2)], &["alpha", "new"]),
        );
        assert!(second.complete && !second.reset);
        assert_eq!(second.items.len(), 1);
        assert_eq!(second.items[0]["sessionId"], "dsh:one");
        assert_eq!(second.retired_session_ids, ["dsh:two"]);
        assert_eq!(second.workspace_items.len(), 1);
        assert_eq!(second.workspace_items[0]["workspaceId"], "dsh:new");
        assert_eq!(second.removed_workspace_ids, ["dsh:old"]);
    }

    #[test]
    fn foreign_or_expired_cursors_reset_instead_of_reading_another_scope() {
        let catalog = SessionCatalog::default();
        let first_scope = scope(EngineId::Dsh, "device-a");
        let first = commit(
            &catalog,
            &first_scope,
            catalog.begin(&first_scope),
            None,
            projection(&[("one", 1)], &[]),
        );
        let second_scope = scope(EngineId::Dsh, "device-b");
        let foreign = commit(
            &catalog,
            &second_scope,
            catalog.begin(&second_scope),
            first.cursor.as_deref(),
            projection(&[("two", 1)], &[]),
        );
        assert!(foreign.complete && foreign.reset);
        assert_eq!(foreign.items[0]["sessionId"], "dsh:two");

        let original_cursor = first.cursor.clone();
        let mut cursor = first.cursor;
        for updated in 2..=(MAX_SNAPSHOTS + 2) {
            let result = commit(
                &catalog,
                &first_scope,
                catalog.begin(&first_scope),
                cursor.as_deref(),
                projection(&[("one", updated as i64)], &[]),
            );
            assert!(result.complete);
            cursor = result.cursor;
        }
        let expired = commit(
            &catalog,
            &first_scope,
            catalog.begin(&first_scope),
            original_cursor.as_deref(),
            projection(&[("one", 99)], &[]),
        );
        assert!(expired.complete && expired.reset);
    }

    #[test]
    fn an_older_concurrent_completion_cannot_replace_a_newer_one() {
        let catalog = SessionCatalog::default();
        let scope = scope(EngineId::Codex, "device-a");
        let older = catalog.begin(&scope);
        let newer = catalog.begin(&scope);
        let newest = commit(
            &catalog,
            &scope,
            newer,
            None,
            projection(&[("new", 2)], &[]),
        );
        assert_eq!(newest.items[0]["sessionId"], "dsh:new");

        let stale = commit(
            &catalog,
            &scope,
            older,
            None,
            projection(&[("old", 1)], &[]),
        );
        assert_eq!(stale.items[0]["sessionId"], "dsh:new");
    }

    #[test]
    fn incomplete_answers_have_no_cursor_and_no_removals() {
        let result = CatalogResult::incomplete();
        assert!(!result.complete);
        assert!(!result.reset);
        assert!(result.cursor.is_none());
        assert!(result.retired_session_ids.is_empty());
        assert!(result.removed_workspace_ids.is_empty());
    }

    #[test]
    fn full_snapshots_keep_registry_order() {
        let catalog = SessionCatalog::default();
        let scope = scope(EngineId::Dsh, "device-a");
        let result = commit(
            &catalog,
            &scope,
            catalog.begin(&scope),
            None,
            projection(&[], &["z-last", "a-first"]),
        );
        let ids: Vec<&str> = result
            .workspace_items
            .iter()
            .filter_map(|row| row["workspaceId"].as_str())
            .collect();
        assert_eq!(ids, ["dsh:z-last", "dsh:a-first"]);
    }

    #[test]
    fn workspace_reuse_requires_the_same_session_identities_and_cwd() {
        let catalog = SessionCatalog::default();
        let scope = scope(EngineId::Dsh, "device-a");
        let first = projection(&[("one", 1)], &["alpha"]);
        let sessions = first.sessions.clone();
        commit(&catalog, &scope, catalog.begin(&scope), None, first);
        let cursor = catalog.commit(
            &scope,
            catalog.begin(&scope),
            None,
            projection(&[("one", 1)], &["alpha"]),
            std::time::Instant::now(),
        );
        assert!(catalog
            .reusable_workspaces(
                &scope,
                cursor.cursor.as_deref(),
                &sessions,
                std::time::Duration::from_secs(15),
            )
            .is_some());
        assert!(catalog
            .reusable_workspaces(&scope, None, &sessions, std::time::Duration::from_secs(15),)
            .is_none());

        let running_update = projection(&[("one", 2)], &[]).sessions;
        assert!(catalog
            .reusable_workspaces(
                &scope,
                cursor.cursor.as_deref(),
                &running_update,
                std::time::Duration::from_secs(15),
            )
            .is_some());

        let changed_sessions = projection(&[("two", 1)], &[]).sessions;
        assert!(catalog
            .reusable_workspaces(
                &scope,
                cursor.cursor.as_deref(),
                &changed_sessions,
                std::time::Duration::from_secs(15),
            )
            .is_none());
    }
}
