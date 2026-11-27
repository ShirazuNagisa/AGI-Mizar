//! The thumbnail evidence the floating indicator is allowed to draw.
//!
//! These tests pin the public contract of [`agi_computer_use::thumbnails`]:
//! the wire shape a reader parses, the caps that bound it, and the refusal to
//! keep anything that is not a real PNG. They never touch the process-wide
//! store, so they cannot see another test's broker.

use agi_computer_use::thumbnails::{
    live_thumbnails, ThumbnailCapture, ThumbnailStore, ThumbnailView, MAX_THUMBNAILS,
    MAX_THUMBNAIL_PNG_BYTES,
};
use agi_computer_use::ClientSessionKey;

/// A well-formed PNG: the 8-byte signature, then zero padding, base64-encoded.
fn png_base64(decoded_len: usize) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut bytes = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    bytes.resize(decoded_len.max(8), 0);
    let mut encoded = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = u32::from(chunk.get(1).copied().unwrap_or(0u8));
        let third = u32::from(chunk.get(2).copied().unwrap_or(0u8));
        let group = first << 16 | second << 8 | third;
        encoded.push(TABLE[(group >> 18) as usize & 0x3f] as char);
        encoded.push(TABLE[(group >> 12) as usize & 0x3f] as char);
        encoded.push(if chunk.len() > 1 {
            TABLE[(group >> 6) as usize & 0x3f] as char
        } else {
            '='
        });
        encoded.push(if chunk.len() > 2 {
            TABLE[group as usize & 0x3f] as char
        } else {
            '='
        });
    }
    encoded
}

fn capture(session: &str, decoded_len: usize, at_ms: u64) -> (ClientSessionKey, ThumbnailCapture) {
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
            png_base64: png_base64(decoded_len),
            captured_at_unix_ms: at_ms,
        },
    )
}

#[test]
fn a_reader_parses_the_wire_shape_of_a_real_frame() {
    let mut store = ThumbnailStore::new();
    let (key, frame) = capture("session-a", 640, 1_700_000_000_000);
    let payload = frame.png_base64.clone();
    assert!(store.record(key, frame));

    let views = store.snapshot();
    assert_eq!(views.len(), 1);
    let json = serde_json::to_value(&views[0]).expect("wire form");
    assert_eq!(json["clientId"], "client");
    assert_eq!(json["sessionId"], "session-a");
    assert_eq!(json["snapshotId"], "snapshot-session-a");
    assert_eq!(json["appBundleId"], "com.example.editor");
    assert_eq!(json["windowId"], "42");
    assert_eq!(json["width"], 1600);
    assert_eq!(json["height"], 1200);
    assert_eq!(json["scale"], 2.0);
    assert_eq!(json["pngBase64"], payload);
    assert_eq!(json["capturedAtUnixMs"], 1_700_000_000_000u64);
    assert_eq!(json["stale"], false);
    assert!(json["pngBase64"]
        .as_str()
        .expect("payload")
        .starts_with("iVBORw0KGgo"));
}

#[test]
fn the_session_cap_drops_the_oldest_and_never_panics() {
    let mut store = ThumbnailStore::new();
    for index in 0..MAX_THUMBNAILS * 3 {
        let (key, frame) = capture(&format!("session-{index}"), 640, index as u64);
        assert!(store.record(key, frame));
        assert!(store.len() <= MAX_THUMBNAILS);
    }
    let sessions: Vec<String> = store
        .snapshot()
        .into_iter()
        .map(|view| view.session_id)
        .collect();
    assert_eq!(sessions.len(), MAX_THUMBNAILS);
    assert!(!sessions.contains(&"session-0".to_string()));
    assert!(sessions.contains(&format!("session-{}", MAX_THUMBNAILS * 3 - 1)));
}

#[test]
fn a_frame_above_the_byte_cap_is_metadata_without_pixels() {
    let mut store = ThumbnailStore::new();
    let (key, frame) = capture("session-a", MAX_THUMBNAIL_PNG_BYTES + 1, 1);
    assert!(store.record(key, frame));

    let view: ThumbnailView = store.snapshot().into_iter().next().expect("stale frame");
    assert!(view.stale);
    assert_eq!(view.png_base64, None);
    assert_eq!(store.payload_bytes(), 0);
}

#[test]
fn no_evidence_means_an_empty_answer_not_a_placeholder_image() {
    // Nothing was ever recorded in this process by this test binary.
    assert!(live_thumbnails().is_empty());

    let mut store = ThumbnailStore::new();
    let (key, mut frame) = capture("session-a", 640, 1);
    frame.png_base64 = "iVBORw0KGgo".to_string();
    assert!(!store.record(key, frame));
    assert!(store.is_empty());
    assert!(store.snapshot().is_empty());
}
