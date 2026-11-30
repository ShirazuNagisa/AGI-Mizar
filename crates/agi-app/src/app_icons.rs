//! Tauri command for the in-page Computer Use surfaces.
//!
//! The pipeline itself (NSWorkspace lookup, `sips` conversion, per-bundle
//! cache) moved to `agi_core::app_icons` when the loopback API needed the same
//! icons for the DSH card. This module is the command surface only.

/// PNG bytes for the application identified by `bundle_id`.
#[tauri::command]
pub fn computer_use_app_icon(bundle_id: String) -> Result<Option<Vec<u8>>, String> {
    agi_core::app_icons::computer_use_app_icon(&bundle_id)
}
