//! Bounded in-memory evidence of the pixels the broker most recently admitted.
//!
//! `get_app_state` answers with a real PNG as an MCP image block on `content`,
//! but the broker's snapshot is metadata-only: `ApprovalView` "deliberately
//! excludes the Agent request payload and any text copied from the target
//! application". The floating indicator is allowed to draw the frame the broker
//! actually verified and nothing else, so the broker keeps one bounded copy per
//! client session here, and only while that session is being looked at.
//!
//! ### What this store refuses
//!
//! Pixels are written only by [`record`](ThumbnailStore::record), and that
//! function fails closed: an empty payload, or anything that is not a base64
//! PNG (the only MIME type the broker admits as evidence), is not stored at
//! all. A frame larger than [`MAX_THUMBNAIL_PNG_BYTES`] is never truncated or
//! re-encoded; it is recorded without pixels and marked `stale`, which the
//! indicator draws as its placeholder.
//!
//! Nothing here is written to disk, and [`ThumbnailView`]'s `Debug` redacts the
//! payload, so a stray `{:?}` cannot spill a screenshot into a log.
//!
//! ### Why the store is process-wide
//!
//! The floating indicator is a second webview of the same process: it reaches
//! the broker only through `ComputerUseHost`, whose `snapshot()` returns
//! `BrokerSnapshot`. That type is frozen for this change — another module
//! constructs it exhaustively, so a new field there would break that module —
//! and a second Tauri command is not allowed. A process-wide store the broker
//! writes and the HUD command reads keeps one copy of the pixels, reachable
//! without widening the snapshot or the command surface.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};

use serde::{Deserialize, Serialize};

use crate::protocol::DshCallIdentity;
use crate::state::ClientSessionKey;

/// Largest frame the store keeps, measured in decoded PNG bytes. A bigger
/// frame is recorded as metadata only and marked `stale`.
pub const MAX_THUMBNAIL_PNG_BYTES: usize = 2 * 1024 * 1024;

/// How many sessions may hold a frame at once. The indicator draws four cards;
/// the headroom covers a pending approval that is not itself a frame.
pub const MAX_THUMBNAILS: usize = 8;

/// Total base64 bytes held across all sessions, whatever the per-frame cap.
pub const MAX_THUMBNAIL_BASE64_BYTES: usize = 12 * 1024 * 1024;

/// The eight bytes every PNG starts with, base64-encoded (padded form drops the
/// last character).
const PNG_SIGNATURE_BASE64: &str = "iVBORw0KGgo";

/// One captured frame, as the broker validated it against the approved window.
#[derive(Debug, Clone, PartialEq)]
pub struct ThumbnailCapture {
    pub snapshot_id: String,
    pub app_bundle_id: String,
    /// The app's display name, when the sidecar reported one.
    pub app_name: String,
    pub window_id: String,
    /// The window's title, when the sidecar reported one.
    pub window_title: Option<String>,
    pub width: u64,
    pub height: u64,
    pub scale: f64,
    pub png_base64: String,
    pub captured_at_unix_ms: u64,
}

/// What a reader may draw: the frame plus the window it is evidence of.
///
/// `png_base64` is `None` exactly when `stale` is true, which means the frame
/// existed but was too large to keep. A reader without pixels draws the
/// placeholder; it never invents a picture.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ThumbnailView {
    pub client_id: String,
    pub session_id: String,
    pub snapshot_id: String,
    pub app_bundle_id: String,
    #[serde(default)]
    pub app_name: String,
    pub window_id: String,
    #[serde(default)]
    pub window_title: Option<String>,
    pub width: u64,
    pub height: u64,
    pub scale: f64,
    pub png_base64: Option<String>,
    pub captured_at_unix_ms: u64,
    pub stale: bool,
    /// Present only when the frame came from a DSH-scoped call whose proof the
    /// broker verified. The UI uses it to attach pixels to that exact turn.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub identity: Option<DshCallIdentity>,
}

impl fmt::Debug for ThumbnailView {
    /// Prints the shape of the record, never the pixels.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailView")
            .field("client_id", &self.client_id)
            .field("session_id", &self.session_id)
            .field("snapshot_id", &self.snapshot_id)
            .field("app_bundle_id", &self.app_bundle_id)
            .field("window_id", &self.window_id)
            .field("width", &self.width)
            .field("height", &self.height)
            .field("scale", &self.scale)
            .field(
                "png_base64_bytes",
                &self.png_base64.as_ref().map(String::len),
            )
            .field("captured_at_unix_ms", &self.captured_at_unix_ms)
            .field("stale", &self.stale)
            .field("identity", &self.identity)
            .finish()
    }
}

/// Is this a well-formed base64 payload carrying a PNG signature?
///
/// This is the whole admission test: the broker only trusts pixels it can see
/// are a PNG, so neither `record` nor the indicator accepts anything else.
pub fn is_png_base64(payload: &str) -> bool {
    if !payload.starts_with(PNG_SIGNATURE_BASE64) || !payload.len().is_multiple_of(4) {
        return false;
    }
    let padding = payload
        .as_bytes()
        .iter()
        .rev()
        .take_while(|byte| **byte == b'=')
        .count();
    if padding > 2 {
        return false;
    }
    let body_len = payload.len() - padding;
    payload
        .as_bytes()
        .iter()
        .take(body_len)
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
}

/// Decoded size of a well-formed base64 string, without decoding it.
pub fn decoded_base64_len(payload: &str) -> Option<usize> {
    if payload.is_empty() || !payload.len().is_multiple_of(4) {
        return None;
    }
    let padding = payload
        .as_bytes()
        .iter()
        .rev()
        .take_while(|byte| **byte == b'=')
        .count();
    if padding > 2 {
        return None;
    }
    Some(payload.len() / 4 * 3 - padding)
}

/// The most recent admitted frame per client session, with hard caps.
#[derive(Debug, Default)]
pub struct ThumbnailStore {
    entries: HashMap<ClientSessionKey, ThumbnailView>,
    /// Insertion order, used to evict the oldest evidence first.
    order: HashMap<ClientSessionKey, u64>,
    sequence: u64,
    /// How many times the broker offered pixels, and why the last offer was
    /// refused. `0` means the broker never reached this store at all.
    attempt_count: u64,
    last_reject_code: Option<&'static str>,
}

impl ThumbnailStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// How many times the broker offered pixels to this store.
    pub fn attempts(&self) -> u64 {
        self.attempt_count
    }

    /// Why the last offer was refused, if it was.
    pub fn last_reject(&self) -> Option<&'static str> {
        self.last_reject_code
    }

    /// Keep `capture` as the session's latest frame, or drop it outright when it
    /// is not a PNG. One frame per session; the previous one is replaced.
    pub fn record(&mut self, key: ClientSessionKey, capture: ThumbnailCapture) -> bool {
        self.record_scoped(key, capture, None)
    }

    /// Record a frame together with the DSH identity that owns it. Only the
    /// broker calls this, and only after the call's proof verified.
    pub fn record_scoped(
        &mut self,
        key: ClientSessionKey,
        capture: ThumbnailCapture,
        identity: Option<DshCallIdentity>,
    ) -> bool {
        self.attempt_count = self.attempt_count.saturating_add(1);
        if !is_png_base64(&capture.png_base64) {
            self.last_reject_code = Some("not_png");
            return false;
        }
        let too_large =
            decoded_base64_len(&capture.png_base64).is_none_or(|len| len > MAX_THUMBNAIL_PNG_BYTES);
        self.last_reject_code = if too_large { Some("too_large") } else { None };
        self.sequence = self.sequence.saturating_add(1);
        let view = ThumbnailView {
            client_id: key.client_id.clone(),
            session_id: key.session_id.clone(),
            snapshot_id: capture.snapshot_id,
            app_bundle_id: capture.app_bundle_id,
            app_name: capture.app_name,
            window_id: capture.window_id,
            window_title: capture.window_title,
            width: capture.width,
            height: capture.height,
            scale: capture.scale,
            png_base64: (!too_large).then_some(capture.png_base64),
            captured_at_unix_ms: capture.captured_at_unix_ms,
            stale: too_large,
            identity,
        };
        self.entries.insert(key.clone(), view);
        self.order.insert(key, self.sequence);
        self.trim();
        true
    }

    /// Oldest capture first; ties break on the session ids so two snapshots of
    /// unchanged state do not reorder the indicator's stack.
    pub fn snapshot(&self) -> Vec<ThumbnailView> {
        let mut views: Vec<ThumbnailView> = self.entries.values().cloned().collect();
        views.sort_by(|left, right| {
            left.captured_at_unix_ms
                .cmp(&right.captured_at_unix_ms)
                .then_with(|| left.client_id.cmp(&right.client_id))
                .then_with(|| left.session_id.cmp(&right.session_id))
        });
        views
    }

    pub fn remove_session(&mut self, key: &ClientSessionKey) -> Option<ThumbnailView> {
        self.order.remove(key);
        self.entries.remove(key)
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
        self.sequence = 0;
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total base64 bytes held, which is the memory this store is bounded by.
    pub fn payload_bytes(&self) -> usize {
        self.entries
            .values()
            .filter_map(|view| view.png_base64.as_ref())
            .map(String::len)
            .sum()
    }

    fn trim(&mut self) {
        while self.entries.len() > MAX_THUMBNAILS {
            self.evict_oldest();
        }
        // Keep the newest frame even if the total cap is somehow below it: the
        // cap bounds memory, and dropping the just-recorded frame would mean
        // reporting an empty indicator for a screenshot that exists.
        while self.payload_bytes() > MAX_THUMBNAIL_BASE64_BYTES && self.entries.len() > 1 {
            self.evict_oldest();
        }
    }

    fn evict_oldest(&mut self) {
        let oldest = self
            .order
            .iter()
            .min_by_key(|(_, sequence)| **sequence)
            .map(|(key, _)| key.clone());
        if let Some(key) = oldest {
            self.order.remove(&key);
            self.entries.remove(&key);
        }
    }
}

/// The broker's process-wide store, shared with the indicator's read path.
static LIVE: OnceLock<Arc<Mutex<ThumbnailStore>>> = OnceLock::new();

pub(crate) fn lock(store: &Arc<Mutex<ThumbnailStore>>) -> MutexGuard<'_, ThumbnailStore> {
    // A poisoned lock still holds the evidence; the broker's own snapshot is
    // never partially written, only replaced, so reading it is sound.
    store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The store every broker in this process publishes to.
pub fn live_thumbnail_store() -> Arc<Mutex<ThumbnailStore>> {
    LIVE.get_or_init(|| Arc::new(Mutex::new(ThumbnailStore::new())))
        .clone()
}

/// Read the frames the broker most recently admitted. Empty is a normal answer:
/// it means no screenshot evidence exists, not that one should be invented.
pub fn live_thumbnails() -> Vec<ThumbnailView> {
    let store = live_thumbnail_store();
    let guard = lock(&store);
    guard.snapshot()
}

/// How many pixels were offered to the store, and why the last offer failed.
pub fn live_thumbnail_stats() -> (u64, Option<&'static str>) {
    let store = live_thumbnail_store();
    let guard = lock(&store);
    (guard.attempts(), guard.last_reject())
}

/// Drop all live evidence. Used on broker shutdown and by tests.
pub fn clear_live_thumbnails() {
    let store = live_thumbnail_store();
    let mut guard = lock(&store);
    guard.clear();
}

/// A minimal, well-formed PNG payload: the signature followed by one empty
/// IEND chunk. Used by tests on both sides of the cap.
#[cfg(test)]
pub(crate) fn png_base64(payload_len: usize) -> String {
    const SIGNATURE: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    let mut bytes = SIGNATURE.to_vec();
    while bytes.len() < payload_len.saturating_sub(3) {
        bytes.push(0);
    }
    bytes.resize(payload_len, 0);
    base64_encode(&bytes)
}

#[cfg(test)]
fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        encoded.push(TABLE[usize::from(first >> 2)] as char);
        encoded.push(TABLE[usize::from((first & 0x03) << 4 | second >> 4)] as char);
        if chunk.len() > 1 {
            encoded.push(TABLE[usize::from((second & 0x0f) << 2 | third >> 6)] as char);
        } else {
            encoded.push('=');
        }
        if chunk.len() > 2 {
            encoded.push(TABLE[usize::from(third & 0x3f)] as char);
        } else {
            encoded.push('=');
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(
        session: &str,
        payload_len: usize,
        at_ms: u64,
    ) -> (ClientSessionKey, ThumbnailCapture) {
        (
            ClientSessionKey::new("client", session),
            ThumbnailCapture {
                snapshot_id: format!("snapshot-{session}"),
                app_bundle_id: "com.example.editor".to_string(),
                app_name: "TextEdit".to_string(),
                window_id: "42".to_string(),
                window_title: Some("Untitled".to_string()),
                width: 1600,
                height: 1200,
                scale: 2.0,
                png_base64: png_base64(payload_len),
                captured_at_unix_ms: at_ms,
            },
        )
    }

    #[test]
    fn a_recorded_frame_is_readable_with_its_window_metadata() {
        let mut store = ThumbnailStore::new();
        let (key, capture) = capture("session-a", 640, 1_700_000_000_000);
        let expected = capture.png_base64.clone();
        assert!(store.record(key.clone(), capture));

        let views = store.snapshot();
        assert_eq!(views.len(), 1);
        let view = &views[0];
        assert_eq!(view.client_id, "client");
        assert_eq!(view.session_id, "session-a");
        assert_eq!(view.snapshot_id, "snapshot-session-a");
        assert_eq!(view.app_bundle_id, "com.example.editor");
        assert_eq!(view.window_id, "42");
        assert_eq!(view.width, 1600);
        assert_eq!(view.height, 1200);
        assert_eq!(view.scale, 2.0);
        assert_eq!(view.png_base64.as_deref(), Some(expected.as_str()));
        assert_eq!(view.captured_at_unix_ms, 1_700_000_000_000);
        assert!(!view.stale);
    }

    #[test]
    fn one_session_keeps_only_its_latest_frame() {
        let mut store = ThumbnailStore::new();
        let (key, first) = capture("session-a", 640, 10);
        store.record(key.clone(), first);
        let (_, second) = capture("session-a", 900, 20);
        store.record(key, second);

        assert_eq!(store.len(), 1);
        let views = store.snapshot();
        assert_eq!(views[0].captured_at_unix_ms, 20);
        assert_eq!(
            views[0].png_base64.as_ref().map(String::len),
            Some(png_base64(900).len())
        );
    }

    #[test]
    fn a_frame_that_is_not_a_png_is_never_stored() {
        let mut store = ThumbnailStore::new();
        for payload in [
            String::new(),
            "not-base64".to_string(),
            "aGVsbG8gd29ybGQ=".to_string(),
            // A PNG signature with a byte that is not base64.
            "iVBORw0KGgo!!!=".to_string(),
        ] {
            let (key, mut capture) = capture("session-a", 640, 1);
            capture.png_base64 = payload;
            assert!(!store.record(key, capture));
        }
        assert!(store.is_empty());
        assert!(store.snapshot().is_empty());
    }

    #[test]
    fn an_oversized_frame_is_kept_as_stale_metadata_without_pixels() {
        let mut store = ThumbnailStore::new();
        let (key, capture) = capture("session-a", MAX_THUMBNAIL_PNG_BYTES + 3, 7);
        assert!(store.record(key, capture));

        let views = store.snapshot();
        assert_eq!(views.len(), 1);
        assert!(views[0].stale);
        assert_eq!(views[0].png_base64, None);
        assert_eq!(views[0].window_id, "42");
        assert_eq!(store.payload_bytes(), 0);
    }

    #[test]
    fn the_oldest_session_is_evicted_past_the_session_cap() {
        let mut store = ThumbnailStore::new();
        for index in 0..MAX_THUMBNAILS {
            let (key, capture) = capture(&format!("session-{index}"), 300, 1_000 + index as u64);
            assert!(store.record(key, capture));
        }
        assert_eq!(store.len(), MAX_THUMBNAILS);

        let (newest_key, newest) = capture("session-newest", 300, 9_999);
        assert!(store.record(newest_key, newest));
        assert_eq!(store.len(), MAX_THUMBNAILS);
        let sessions: Vec<String> = store
            .snapshot()
            .into_iter()
            .map(|view| view.session_id)
            .collect();
        assert!(!sessions.contains(&"session-0".to_string()));
        assert!(sessions.contains(&"session-newest".to_string()));
        assert!(store.snapshot().len() <= MAX_THUMBNAILS);
    }

    #[test]
    fn the_total_payload_cap_evicts_the_oldest_but_keeps_the_newest() {
        let mut store = ThumbnailStore::new();
        // Two frames just under the per-frame cap overflow the total cap.
        let per_frame = MAX_THUMBNAIL_PNG_BYTES - 16;
        for index in 0..7 {
            let (key, capture) = capture(&format!("session-{index}"), per_frame, 1_000 + index);
            assert!(store.record(key, capture));
        }
        assert!(store.payload_bytes() <= MAX_THUMBNAIL_BASE64_BYTES);
        assert!(!store.is_empty());
        let newest = store.snapshot().last().cloned().expect("newest frame");
        assert_eq!(newest.captured_at_unix_ms, 1_006);
    }

    #[test]
    fn removing_a_session_and_clearing_leave_nothing_behind() {
        let mut store = ThumbnailStore::new();
        let (key, first) = capture("session-a", 640, 1);
        store.record(key.clone(), first);
        let (other_key, other) = capture("session-b", 640, 2);
        store.record(other_key.clone(), other);

        assert!(store.remove_session(&key).is_some());
        assert!(store.remove_session(&key).is_none());
        assert_eq!(store.snapshot().len(), 1);

        store.clear();
        assert!(store.is_empty());
        assert_eq!(store.payload_bytes(), 0);
    }

    #[test]
    fn the_debug_form_never_prints_pixels() {
        let mut store = ThumbnailStore::new();
        let (key, capture) = capture("session-a", 900, 1);
        let payload = capture.png_base64.clone();
        store.record(key, capture);

        let view = store.snapshot().remove(0);
        let printed = format!("{view:?}");
        assert!(!printed.contains(&payload));
        assert!(printed.contains("png_base64_bytes"));
        assert!(printed.contains("session-a"));
    }

    #[test]
    fn the_live_store_clears() {
        clear_live_thumbnails();
        assert!(live_thumbnails().is_empty());
    }
}
