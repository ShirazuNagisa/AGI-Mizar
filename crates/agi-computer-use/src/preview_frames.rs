//! In-memory preview frames.
//!
//! A frame is admitted only after the broker has checked the grant, the window,
//! the encoding and the size. Nothing here is written to disk, the audit log,
//! or a model-visible tool result. Pause, takeover, stop and disconnect clear
//! the session.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;

use crate::protocol::FrameEvent;
use crate::state::ClientSessionKey;

pub const MAX_FRAME_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_FRAME_EDGE: u32 = 640;
pub const MAX_FRAMES_PER_SESSION: usize = 4;
pub const MAX_FRAME_STORE_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreviewGrant {
    pub owner: ClientSessionKey,
    /// The bridge request id, kept for older event paths.
    pub request_id: String,
    /// The correlation id the sidecar actually tags frames with.
    pub event_correlation_id: String,
    pub window_id: String,
    pub generation: u64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PreviewFrameView {
    pub client_id: String,
    pub session_id: String,
    pub window_id: String,
    pub width: u32,
    pub height: u32,
    pub scale: f64,
    pub jpeg_base64: String,
    pub captured_at_unix_ms: u64,
}

#[derive(Debug, Clone)]
struct StoredFrame {
    width: u32,
    height: u32,
    scale: f64,
    jpeg: Vec<u8>,
    captured_at_unix_ms: u64,
    sequence: u64,
}

#[derive(Debug, Default)]
pub struct PreviewFrameStore {
    frames: HashMap<(ClientSessionKey, String), StoredFrame>,
    next_sequence: u64,
    dropped: u64,
    dropped_reason: Option<String>,
}

impl PreviewFrameStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn dropped(&self) -> u64 {
        self.dropped
    }

    pub fn note_dropped(&mut self) {
        self.note_dropped_because("unknown");
    }

    pub fn note_dropped_with(&mut self, reason: String) {
        self.dropped = self.dropped.saturating_add(1);
        self.dropped_reason = Some(reason);
    }

    /// Record why the last frame was refused. One string, not a log: the card
    /// endpoint reports it so "nothing is produced" and "everything is dropped"
    /// stop looking the same from outside.
    pub fn note_dropped_because(&mut self, reason: &'static str) {
        self.dropped = self.dropped.saturating_add(1);
        self.dropped_reason = Some(reason.to_string());
    }

    pub fn dropped_reason(&self) -> Option<String> {
        self.dropped_reason.clone()
    }

    pub fn clear_session(&mut self, owner: &ClientSessionKey) {
        self.frames.retain(|(session, _), _| session != owner);
    }

    pub fn insert(
        &mut self,
        owner: ClientSessionKey,
        frame: &FrameEvent,
        captured_at_unix_ms: u64,
    ) {
        let key = (owner, frame.window_id.clone());
        let sequence = self.next_sequence;
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.frames.insert(
            key,
            StoredFrame {
                width: frame.width,
                height: frame.height,
                scale: frame.scale,
                jpeg: frame.data.clone(),
                captured_at_unix_ms,
                sequence,
            },
        );
        self.evict();
    }

    pub fn session_frames(&self, owner: &ClientSessionKey) -> Vec<PreviewFrameView> {
        let mut frames: Vec<_> = self
            .frames
            .iter()
            .filter(|((key, _), _)| key == owner)
            .map(|((_, window_id), frame)| (window_id.clone(), frame))
            .collect();
        frames.sort_by(|left, right| {
            right
                .1
                .captured_at_unix_ms
                .cmp(&left.1.captured_at_unix_ms)
                .then_with(|| right.1.sequence.cmp(&left.1.sequence))
        });
        frames
            .into_iter()
            .map(|(window_id, frame)| PreviewFrameView {
                client_id: owner.client_id.clone(),
                session_id: owner.session_id.clone(),
                window_id,
                width: frame.width,
                height: frame.height,
                scale: frame.scale,
                jpeg_base64: encode_base64(&frame.jpeg),
                captured_at_unix_ms: frame.captured_at_unix_ms,
            })
            .collect()
    }

    fn evict(&mut self) {
        let owners: Vec<ClientSessionKey> = self
            .frames
            .keys()
            .map(|(owner, _)| owner.clone())
            .collect::<std::collections::HashSet<_>>()
            .into_iter()
            .collect();
        for owner in owners {
            let mut keys: Vec<_> = self
                .frames
                .iter()
                .filter(|((key, _), _)| key == &owner)
                .map(|((key, window_id), frame)| (key.clone(), window_id.clone(), frame.sequence))
                .collect();
            if keys.len() <= MAX_FRAMES_PER_SESSION {
                continue;
            }
            keys.sort_by_key(|(_, _, sequence)| *sequence);
            let overflow = keys.len() - MAX_FRAMES_PER_SESSION;
            for (owner, window_id, _) in keys.into_iter().take(overflow) {
                self.frames.remove(&(owner, window_id));
            }
        }
        while self.payload_bytes() > MAX_FRAME_STORE_BYTES && self.frames.len() > 1 {
            let oldest = self
                .frames
                .iter()
                .min_by_key(|(_, frame)| frame.sequence)
                .map(|(key, _)| key.clone());
            if let Some(key) = oldest {
                self.frames.remove(&key);
            } else {
                break;
            }
        }
    }

    fn payload_bytes(&self) -> usize {
        self.frames.values().map(|frame| frame.jpeg.len()).sum()
    }
}

/// A frame the broker may keep. The grant and control checks stay with the caller.
pub fn frame_is_admissible(frame: &FrameEvent) -> bool {
    frame.encoding == "jpeg"
        && !frame.window_id.is_empty()
        && frame.width > 0
        && frame.height > 0
        && frame.width.max(frame.height) <= MAX_FRAME_EDGE
        && frame.scale.is_finite()
        && frame.scale > 0.0
        && !frame.data.is_empty()
        && frame.data.len() <= MAX_FRAME_BYTES
        && frame.data.first().copied() == Some(0xFF)
        && frame.data.get(1).copied() == Some(0xD8)
}

pub fn unix_ms_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

static LIVE: OnceLock<Arc<Mutex<PreviewFrameStore>>> = OnceLock::new();

pub fn live_preview_store() -> Arc<Mutex<PreviewFrameStore>> {
    LIVE.get_or_init(|| Arc::new(Mutex::new(PreviewFrameStore::new())))
        .clone()
}

pub fn lock_preview(
    store: &Arc<Mutex<PreviewFrameStore>>,
) -> std::sync::MutexGuard<'_, PreviewFrameStore> {
    store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn encode_base64(data: &[u8]) -> String {
    const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    let mut index = 0;
    while index + 3 <= data.len() {
        let value = (u32::from(data[index]) << 16)
            | (u32::from(data[index + 1]) << 8)
            | u32::from(data[index + 2]);
        out.push(TABLE[((value >> 18) & 63) as usize] as char);
        out.push(TABLE[((value >> 12) & 63) as usize] as char);
        out.push(TABLE[((value >> 6) & 63) as usize] as char);
        out.push(TABLE[(value & 63) as usize] as char);
        index += 3;
    }
    match data.len() - index {
        1 => {
            let value = u32::from(data[index]) << 16;
            out.push(TABLE[((value >> 18) & 63) as usize] as char);
            out.push(TABLE[((value >> 12) & 63) as usize] as char);
            out.push('=');
            out.push('=');
        }
        2 => {
            let value = (u32::from(data[index]) << 16) | (u32::from(data[index + 1]) << 8);
            out.push(TABLE[((value >> 18) & 63) as usize] as char);
            out.push(TABLE[((value >> 12) & 63) as usize] as char);
            out.push(TABLE[((value >> 6) & 63) as usize] as char);
            out.push('=');
        }
        _ => {}
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owner() -> ClientSessionKey {
        ClientSessionKey::new("client", "session")
    }

    fn jpeg(window_id: &str, bytes: usize) -> FrameEvent {
        let mut data = vec![0xFF, 0xD8, 0xFF];
        data.resize(bytes, 1);
        FrameEvent {
            window_id: window_id.to_string(),
            width: 480,
            height: 312,
            scale: 2.0,
            encoding: "jpeg".to_string(),
            data,
        }
    }

    #[test]
    fn the_same_window_keeps_only_the_latest_frame() {
        let mut store = PreviewFrameStore::new();
        let owner = owner();
        store.insert(owner.clone(), &jpeg("1", 8), 1);
        store.insert(owner.clone(), &jpeg("1", 9), 2);
        let frames = store.session_frames(&owner);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].captured_at_unix_ms, 2);
    }

    #[test]
    fn a_fifth_window_drops_the_oldest() {
        let mut store = PreviewFrameStore::new();
        let owner = owner();
        for window in 1..=5 {
            store.insert(owner.clone(), &jpeg(&window.to_string(), 8), window);
        }
        let frames = store.session_frames(&owner);
        assert_eq!(frames.len(), 4);
        assert!(frames.iter().all(|frame| frame.window_id != "1"));
    }

    #[test]
    fn clearing_a_session_removes_only_that_session() {
        let mut store = PreviewFrameStore::new();
        let owner = owner();
        let other = ClientSessionKey::new("other", "session");
        store.insert(owner.clone(), &jpeg("1", 8), 1);
        store.insert(other.clone(), &jpeg("1", 8), 1);
        store.clear_session(&owner);
        assert!(store.session_frames(&owner).is_empty());
        assert_eq!(store.session_frames(&other).len(), 1);
    }

    #[test]
    fn admissible_frames_are_jpeg_under_the_caps() {
        assert!(frame_is_admissible(&jpeg("1", 8)));
        let mut png = jpeg("1", 8);
        png.encoding = "png".to_string();
        assert!(!frame_is_admissible(&png));
        let mut huge = jpeg("1", MAX_FRAME_BYTES + 1);
        assert!(!frame_is_admissible(&huge));
        huge.data.truncate(8);
        huge.width = 641;
        assert!(!frame_is_admissible(&huge));
        let mut missing = jpeg("", 8);
        assert!(!frame_is_admissible(&missing));
        missing.window_id = "1".to_string();
        missing.data = vec![1, 2, 3];
        assert!(!frame_is_admissible(&missing));
    }
}
