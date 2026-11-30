//! Application icons for the in-page Computer Use surfaces.
//!
//! The activity card shows which application a Computer Use call is touching.
//! A name alone reads as a label; the application's own icon is what makes the
//! row recognisable at a glance (Safari's compass, Xcode's hammer). The page is
//! served by the kernel over loopback and cannot read the file system, so it
//! asks the shell for the PNG bytes.
//!
//! macOS keeps application icons inside the bundle as TIFF-backed `NSImage`s.
//! There is no public API that hands back PNG bytes, so the image is asked for
//! its TIFF representation and `sips` — present on every macOS install — does
//! the one conversion. That costs two temporary files per uncached bundle id;
//! [`CACHE`] makes the steady state an in-memory clone.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Answers "one `data:image/png` URI for this bundle id" from wherever the
/// caller can legally reach AppKit.
///
/// The icon pipeline touches `NSWorkspace`, which the window instantiates on
/// the main thread; the loopback API runs on Tokio workers. The app therefore
/// installs a provider that hops to the main thread, and the API asks through
/// it instead of assuming a thread.
pub type IconDataUriProvider = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// One entry per bundle id, in memory for the process lifetime.
///
/// A successful lookup is cached; a miss is not. An application can be
/// installed while the window is running, and caching the absence would keep
/// its icon dark until the next launch.
static CACHE: OnceLock<Mutex<HashMap<String, Option<Vec<u8>>>>> = OnceLock::new();

/// PNG bytes for the application identified by `bundle_id`.
///
/// Returns `Ok(None)` when the bundle id is empty, unknown, or its image
/// carries no TIFF representation — all ordinary answers for a page that may
/// have recorded a name after the application was removed. A failure of the
/// conversion pipeline itself is reported as `Err` so the page can decide
/// whether to retry rather than silently showing nothing forever.
pub fn computer_use_app_icon(bundle_id: &str) -> Result<Option<Vec<u8>>, String> {
    if bundle_id.is_empty() {
        return Ok(None);
    }

    if let Some(cached) = cache_get(bundle_id) {
        return Ok(cached);
    }

    let icon = resolve_icon(bundle_id)?;
    if icon.is_some() {
        cache_insert(bundle_id.to_string(), icon.clone());
    }
    Ok(icon)
}

/// The same PNG as a `data:` URI, for the loopback API.
///
/// The page cannot read files, and the desktop endpoint must not hand out
/// arbitrary paths: a bundle id in, one self-contained image out. `None` covers
/// every ordinary miss (unknown bundle id, no TIFF backing) so callers can
/// render their own placeholder without branching on an error string.
pub fn computer_use_app_icon_data_uri(bundle_id: &str) -> Option<String> {
    let bytes = computer_use_app_icon(bundle_id).ok().flatten()?;
    let encoded = base64_encode(&bytes);
    Some(format!("data:image/png;base64,{encoded}"))
}

fn base64_encode(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn cache_get(bundle_id: &str) -> Option<Option<Vec<u8>>> {
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.get(bundle_id).cloned()
}

fn cache_insert(bundle_id: String, icon: Option<Vec<u8>>) {
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    cache.insert(bundle_id, icon);
}

#[cfg(target_os = "macos")]
fn resolve_icon(bundle_id: &str) -> Result<Option<Vec<u8>>, String> {
    use std::time::{SystemTime, UNIX_EPOCH};

    use objc2_app_kit::NSWorkspace;
    use objc2_foundation::NSString;

    // `sharedWorkspace` and `iconForFile` do not touch a window, but AppKit is
    // still happiest on the main thread. Tauri runs a synchronous command there
    // (only `async` commands are moved to the runtime), and the command is
    // synchronous on purpose: the cache lookup and a 64 px `sips` call are
    // short, and an actor would only add a hop.
    let workspace = NSWorkspace::sharedWorkspace();
    let bundle = NSString::from_str(bundle_id);
    let Some(url) = workspace.URLForApplicationWithBundleIdentifier(&bundle) else {
        return Ok(None);
    };
    let Some(path) = url.path() else {
        return Ok(None);
    };

    let path = NSString::from_str(&path.to_string());
    let image = workspace.iconForFile(&path);
    let Some(tiff) = image.TIFFRepresentation() else {
        return Ok(None);
    };
    let tiff_bytes = tiff.to_vec();

    // `pid` plus the clock keeps two windows — or two calls in the same
    // millisecond — from writing over each other's temporary TIFF.
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_nanos())
        .unwrap_or(0);
    let temporary = std::env::temp_dir();
    let suffix = format!("agi-mizar-icon-{}-{nonce}", std::process::id());
    let tiff_path = temporary.join(format!("{suffix}.tiff"));
    let png_path = temporary.join(format!("{suffix}.png"));

    let outcome = convert_icon(&tiff_path, &png_path, &tiff_bytes);

    let _ = std::fs::remove_file(&tiff_path);
    let _ = std::fs::remove_file(&png_path);

    outcome.map(Some)
}

/// Write `tiff_bytes` out and ask `sips` for a 64 px PNG.
///
/// Kept apart from the AppKit lookup so the temporary-file contract — both
/// paths are the caller's to remove, success or failure — stays visible in one
/// place.
#[cfg(target_os = "macos")]
fn convert_icon(
    tiff_path: &std::path::Path,
    png_path: &std::path::Path,
    tiff_bytes: &[u8],
) -> Result<Vec<u8>, String> {
    std::fs::write(tiff_path, tiff_bytes).map_err(|error| format!("write icon TIFF: {error}"))?;

    let output = std::process::Command::new("sips")
        .args(["-s", "format", "png", "-Z", "64"])
        .arg(tiff_path)
        .arg("--out")
        .arg(png_path)
        .output()
        .map_err(|error| format!("run sips: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "sips exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }

    std::fs::read(png_path).map_err(|error| format!("read icon PNG: {error}"))
}

#[cfg(not(target_os = "macos"))]
fn resolve_icon(_bundle_id: &str) -> Result<Option<Vec<u8>>, String> {
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An empty id is answered before AppKit or `sips` is touched, on every
    /// platform. This is the branch a page hits when it saved a row without a
    /// bundle id, so it must stay cheap and side-effect free.
    #[test]
    fn empty_bundle_id_has_no_icon() {
        assert_eq!(computer_use_app_icon(""), Ok(None));
    }

    /// Only macOS has an icon pipeline; the other targets answer `Ok(None)`
    /// instead of failing the invoke.
    #[cfg(not(target_os = "macos"))]
    #[test]
    fn non_macos_has_no_icon() {
        assert_eq!(computer_use_app_icon("com.apple.Safari"), Ok(None));
    }
}

#[cfg(test)]
mod data_uri_tests {
    use super::*;

    /// An empty id answers `None` before AppKit or `sips` is touched.
    #[test]
    fn empty_bundle_id_has_no_data_uri() {
        assert_eq!(computer_use_app_icon_data_uri(""), None);
    }

    /// A miss must not fabricate a URI: the card falls back to its own glyph.
    #[test]
    fn unknown_bundle_id_has_no_data_uri() {
        assert_eq!(
            computer_use_app_icon_data_uri("com.example.definitely-not-installed"),
            None
        );
    }
}
