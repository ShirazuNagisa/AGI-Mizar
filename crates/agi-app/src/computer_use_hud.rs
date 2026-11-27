#![cfg(target_os = "macos")]

//! The Computer Use floating indicator.
//!
//! A small window that stays above everything else and says which windows the
//! computer-use broker is looking at right now. It is deliberately not part of
//! the main window: a person watching an agent drive their desktop usually has
//! another application in front, and a status line inside a window they cannot
//! see is not an indicator.
//!
//! ### Why it is a second webview of the same page
//!
//! The HUD draws the same React bundle the main window draws, with `?hud=1`:
//! the entry point in `ui/src/main.tsx` switches on that parameter. Reading the
//! broker through a Tauri command is the only route to that data — it is not on
//! the kernel's HTTP surface — so the page needs the same shell it always has.
//! The page itself comes from the kernel's loopback origin, which is where the
//! main window already lives; no port is assumed here, and a missing origin is
//! an error rather than a guess.
//!
//! ### Why it must never steal focus
//!
//! Clicking a status window that brings the application forward would interrupt
//! exactly the work it is reporting on. Three things keep that from happening:
//! the window is built unfocused and unfocusable (`tao` overrides
//! `canBecomeKeyWindow` with that flag), its `NSWindow.level` is raised to
//! `.floating` so it stays above ordinary windows, and every command it can
//! call only shows, hides or reads — none of them activate anything.
//!
//! ### Why the window is built from a helper thread
//!
//! [`attach`](crate::computer_use_hud::attach) runs while the main window is
//! still navigating to the kernel. Its URL is therefore not readable yet, and
//! blocking the main thread until it is would freeze the launch: reading the URL
//! itself dispatches to the event loop, so waiting here would wait on the very
//! loop that is blocked. A helper thread does the waiting, and hands the actual
//! creation to the main thread, where the AppKit calls that follow it are safe.
//! That is the whole reason this module needs no second hook in the launch code.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use agi_computer_use::ThumbnailView;
use tauri::{
    AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

/// The HUD's window label, and the one the capability file names.
const HUD_LABEL: &str = "computer-use-hud";

/// The main window, whose URL is the only trustworthy source of the origin.
const MAIN_LABEL: &str = "main";

/// Wide enough for an application name and a window title, short enough that it
/// never covers the window being described.
const HUD_WIDTH: f64 = 320.0;

/// Four cards and the header, which is the stack the UI draws before folding.
const HUD_HEIGHT: f64 = 360.0;

/// Distance from the work area's top and right edges, in logical pixels.
const HUD_MARGIN: f64 = 16.0;

/// How long to wait for the main window to reach the kernel.
const ORIGIN_WAIT: Duration = Duration::from_secs(20);

/// How often that wait looks again.
const ORIGIN_POLL: Duration = Duration::from_millis(100);

// A status panel, not a page: big enough to hold four cards and small enough to
// sit over the window it describes. Checked at compile time so a later tweak
// cannot quietly turn it into a second main window.
const _: () = assert!(HUD_WIDTH >= 280.0 && HUD_WIDTH <= 400.0);
const _: () = assert!(HUD_HEIGHT >= 300.0 && HUD_HEIGHT <= 480.0);
const _: () = assert!(HUD_MARGIN > 0.0 && HUD_MARGIN < 64.0);

/// The one thing the HUD needs from the launch URL.
///
/// Only `scheme://host:port` is kept. The launch token rides in the query of the
/// main window's URL and has no business being copied into a second webview: the
/// kernel serves `/` and `/assets/*` without it, and the HUD talks to the shell
/// through Tauri commands, not through the kernel's API.
#[derive(Debug, Clone, PartialEq, Eq)]
struct KernelOrigin {
    port: u16,
}

impl KernelOrigin {
    /// The exact loopback origin the main window was attached to, or `None`.
    ///
    /// Mirrors `computer_use_dsh::KernelOrigin`: the same strictness is what
    /// keeps a HUD from being pointed at a page that merely looks local.
    fn parse(url: &tauri::Url) -> Option<Self> {
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        url.port().map(|port| Self { port })
    }

    /// The page the HUD loads: the kernel's own entry point, marked as the HUD.
    ///
    /// The profile rides along because the HUD has no settings UI to choose
    /// one: it reports the profile the shell resolved, which is the one this
    /// machine would enroll with (an explicit `DSH_PROFILE`, the `desktop`
    /// profile, else the most recently edited one). A machine with no DSH
    /// profile at all gets no parameter, and the HUD says "未连接".
    fn hud_url(&self, profile: Option<&str>) -> String {
        match profile {
            Some(profile) if !profile.is_empty() => {
                format!(
                    "http://127.0.0.1:{}/?hud=1&profile={}",
                    self.port,
                    encode_query_value(profile)
                )
            }
            _ => format!("http://127.0.0.1:{}/?hud=1", self.port),
        }
    }
}

/// Percent-encode a query value, leaving only the RFC 3986 unreserved set.
///
/// A profile name is a directory name: anything the filesystem allows can be in
/// it, including `&` and spaces. The URL is built here and parsed by
/// `URLSearchParams` in the page, so only the two ends have to agree.
fn encode_query_value(value: &str) -> String {
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        let unreserved = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~');
        if unreserved {
            encoded.push(byte as char);
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// The profile the HUD reports on: the same resolution the enrollment path uses.
fn resolved_profile() -> Option<String> {
    let home = agi_platform::dsh_home();
    let directory = agi_core::computer_use_enrollment::resolve_dsh_profile(&home, None).ok()?;
    directory
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_string)
}

/// Create the HUD window, once the main window knows its kernel origin.
///
/// Safe to call once per launch from `attach_kernel`; a second call finds the
/// window and returns without building another.
pub fn attach(app: &tauri::AppHandle) -> tauri::Result<()> {
    if app.get_webview_window(HUD_LABEL).is_some() {
        return Ok(());
    }
    let Some(main) = app.get_webview_window(MAIN_LABEL) else {
        return Err(tauri::Error::InvalidWebviewUrl(
            "the main window is gone, so the kernel origin is unknown",
        ));
    };

    // The usual launch order reaches here before the navigation has landed, but
    // a caller that runs later (or a future explicit "show the HUD") should not
    // pay for a helper thread it does not need.
    let origin = main.url().ok().and_then(|url| KernelOrigin::parse(&url));
    if let Some(origin) = origin {
        return build(app, &origin).map(|_| ());
    }

    let app = app.clone();
    std::thread::spawn(move || {
        let deadline = Instant::now() + ORIGIN_WAIT;
        loop {
            // Reading a webview's URL dispatches to the event loop, which is
            // exactly why this wait lives on its own thread: blocking the main
            // thread here would stop the event loop and deadlock on itself.
            let origin = app
                .get_webview_window(MAIN_LABEL)
                .and_then(|window| window.url().ok())
                .and_then(|url| KernelOrigin::parse(&url));
            if let Some(origin) = origin {
                // The window is built on the main thread: the AppKit calls that
                // follow creation (`ns_window`) are main-thread APIs, and the
                // event loop answers inline dispatch from here.
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || match build(&handle, &origin) {
                    Ok(_) => crate::startup::note("hud: Computer Use 悬浮指示器已创建"),
                    Err(error) => {
                        crate::startup::note(&format!("hud: 悬浮指示器创建失败 — {error}"));
                    }
                });
                return;
            }
            if Instant::now() >= deadline {
                crate::startup::note("hud: 等待内核 origin 超时，悬浮指示器未创建");
                return;
            }
            std::thread::sleep(ORIGIN_POLL);
        }
    });
    Ok(())
}

/// The window itself: borderless, transparent, always on top, never focused.
///
/// Main thread only: the AppKit calls right after `build` read the window's
/// `NSWindow`, which is not safe from anywhere else.
fn build(app: &AppHandle, origin: &KernelOrigin) -> tauri::Result<WebviewWindow> {
    if let Some(existing) = app.get_webview_window(HUD_LABEL) {
        return Ok(existing);
    }
    let profile = resolved_profile();
    let url: tauri::Url = origin
        .hud_url(profile.as_deref())
        .parse()
        .map_err(tauri::Error::InvalidUrl)?;
    let window = WebviewWindowBuilder::new(app, HUD_LABEL, WebviewUrl::External(url))
        .title("AGI Mizar — Computer Use")
        .inner_size(HUD_WIDTH, HUD_HEIGHT)
        .resizable(false)
        .decorations(false)
        // The page paints a rounded card and leaves the rest of the window
        // unpainted; an opaque window would draw a rectangle around it.
        .transparent(true)
        .always_on_top(true)
        .skip_taskbar(true)
        // No native shadow either: the transparent window would cast a
        // rectangle's shadow around a rounded card.
        .shadow(false)
        .focused(false)
        // tao overrides `canBecomeKeyWindow` with this flag on macOS, which is
        // how a click on the HUD is answered without bringing the app forward.
        .focusable(false)
        .visible(false)
        .build()?;
    place(app, &window)?;
    float_above_windows(&window);
    window.set_focusable(false)?;
    // `show()` is `makeKeyAndOrderFront`, which is a request to become the key
    // window and, on some macOS versions, activates the application with it.
    // `orderFrontRegardless` is the AppKit call that means "put this above the
    // others and leave the active application alone".
    order_front(&window);
    Ok(window)
}

/// Park the window in the top-right corner of the work area.
///
/// The work area, not the screen: the menu bar is not somewhere a status card
/// may sit. `HUD_MARGIN` and both edges are logical, so the window keeps the
/// same distance at any scale factor.
fn place(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    let Some(monitor) = app.primary_monitor()? else {
        return Ok(());
    };
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let width = HUD_WIDTH * scale;
    let margin = HUD_MARGIN * scale;
    let x = f64::from(area.position.x) + f64::from(area.size.width) - width - margin;
    let y = f64::from(area.position.y) + margin;
    window.set_position(PhysicalPosition::new(x.round() as i32, y.round() as i32))
}

/// Bring the panel forward without activating the application.
fn order_front(window: &WebviewWindow) {
    use objc2_app_kit::NSWindow;

    let Ok(handle) = window.ns_window() else {
        return;
    };
    if handle.is_null() {
        return;
    }
    // SAFETY: this is the window's own `NSWindow`, and every caller runs on the
    // main thread through the event loop.
    unsafe {
        let ns_window = &*handle.cast::<NSWindow>();
        ns_window.orderFrontRegardless();
    }
}

/// Put the window at AppKit's floating level.
///
/// `always_on_top` already asks tao for exactly this level on macOS, so this is
/// not a second mechanism: it is the same one, applied again at the two moments
/// the level could be lost — right after creation and every time the window is
/// ordered front. Being explicit here is what makes the requirement ("float
/// above ordinary windows") a line of code instead of an implementation detail
/// of another crate.
fn float_above_windows(window: &WebviewWindow) {
    use objc2_app_kit::{NSFloatingWindowLevel, NSWindow};

    let Ok(handle) = window.ns_window() else {
        return;
    };
    if handle.is_null() {
        return;
    }
    // SAFETY: `ns_window` returns this window's own `NSWindow`, and the caller
    // is on the main thread (the window was just built by the event loop).
    unsafe {
        let ns_window = &*handle.cast::<NSWindow>();
        ns_window.setLevel(NSFloatingWindowLevel);
    }
}

/// The window this command family acts on, or the reason there is none.
fn hud(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window(HUD_LABEL)
        .ok_or_else(|| "悬浮指示器尚未创建：主窗口还没有到达内核 origin".to_string())
}

#[tauri::command]
pub fn computer_use_hud_show(app: AppHandle) -> Result<(), String> {
    let window = hud(&app)?;
    // Ordered front, not shown: showing would ask to become the key window.
    order_front(&window);
    // Ordering an AppKit window front may put it back at the ordinary level;
    // re-raising the level is cheap and this is the place that would drift.
    float_above_windows(&window);
    Ok(())
}

#[tauri::command]
pub fn computer_use_hud_hide(app: AppHandle) -> Result<(), String> {
    let window = hud(&app)?;
    window.hide().map_err(|error| error.to_string())
}

#[tauri::command]
pub fn computer_use_hud_toggle(app: AppHandle) -> Result<(), String> {
    let window = hud(&app)?;
    let visible = window.is_visible().map_err(|error| error.to_string())?;
    if visible {
        window.hide().map_err(|error| error.to_string())?;
    } else {
        order_front(&window);
        float_above_windows(&window);
    }
    Ok(())
}

/// What the HUD draws: the broker view the main window may read, plus the
/// frames the broker itself admitted for the sessions in that view.
///
/// `view` is flattened into the JSON, so the page sees exactly the fields
/// `computer_use_control_snapshot` returns plus `thumbnails`. The indicator can
/// therefore never be told something the main window would not be told; the
/// frames are an addition to that answer, not a second source of truth.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseHudSnapshot {
    #[serde(flatten)]
    view: crate::computer_use_control::ComputerUseControlView,
    thumbnails: Vec<ThumbnailView>,
}

/// The frames that belong to the sessions this view just listed.
///
/// Fail closed twice: no broker snapshot means no frames at all, and a frame is
/// returned only for a client/session the broker named in that same snapshot. A
/// session whose evidence was dropped (paused, disconnected, evicted) therefore
/// draws the placeholder, never a picture from a window nobody is looking at.
fn hud_thumbnails(
    view: &crate::computer_use_control::ComputerUseControlView,
) -> Vec<ThumbnailView> {
    let Some(snapshot) = view.snapshot.as_ref() else {
        return Vec::new();
    };
    let live: HashSet<(&str, &str)> = snapshot
        .sessions
        .iter()
        .map(|session| {
            (
                session.key.client_id.as_str(),
                session.key.session_id.as_str(),
            )
        })
        .collect();
    agi_computer_use::live_thumbnails()
        .into_iter()
        .filter(|thumbnail| {
            live.contains(&(thumbnail.client_id.as_str(), thumbnail.session_id.as_str()))
        })
        .collect()
}

/// Read the broker for the HUD.
///
/// `computer_use_control_snapshot` only answers the main window — that check is
/// the point of it and is not relaxed here. The HUD is a different window, so it
/// asks this proxy, which calls that exact command with the main window as the
/// caller. The HUD can therefore never see a broker view the main window would
/// not be allowed to see.
///
/// ### Where the pixels come from
///
/// The broker keeps the last PNG it actually admitted per client session in a
/// bounded process-wide store (`agi_computer_use::thumbnails`). The broker and
/// this webview are the same process, so the frames are read here and handed
/// back with the view — no new command, and no pixels stored on disk.
#[tauri::command]
pub async fn computer_use_hud_snapshot(
    webview: WebviewWindow,
    app: AppHandle,
    profile: String,
    audit_limit: Option<usize>,
) -> Result<ComputerUseHudSnapshot, String> {
    if webview.label() != HUD_LABEL {
        return Err("只允许 Computer Use 悬浮指示器读取快照".to_string());
    }
    let main = app
        .get_webview_window(MAIN_LABEL)
        .ok_or_else(|| "主窗口不存在，Computer Use 状态不可读".to_string())?;
    let view =
        crate::computer_use_control::computer_use_control_snapshot(main, profile, audit_limit)
            .await?;
    let thumbnails = hud_thumbnails(&view);
    Ok(ComputerUseHudSnapshot { view, thumbnails })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(value: &str) -> tauri::Url {
        value.parse().unwrap()
    }

    #[test]
    fn the_origin_comes_from_the_launch_url_without_its_token() {
        let origin = KernelOrigin::parse(&url(
            "http://127.0.0.1:4312/?token=secret&theme=dark&platform=macos",
        ))
        .unwrap();
        assert_eq!(origin.port, 4312);
        assert_eq!(origin.hud_url(None), "http://127.0.0.1:4312/?hud=1");
        assert_eq!(
            origin.hud_url(Some("desktop")),
            "http://127.0.0.1:4312/?hud=1&profile=desktop"
        );
        assert!(!origin.hud_url(None).contains("secret"));
    }

    #[test]
    fn a_profile_name_survives_the_trip_through_the_query() {
        assert_eq!(encode_query_value("desktop"), "desktop");
        assert_eq!(encode_query_value("a b&c=d#e"), "a%20b%26c%3Dd%23e");
        assert_eq!(
            encode_query_value("дневной"),
            "%D0%B4%D0%BD%D0%B5%D0%B2%D0%BD%D0%BE%D0%B9"
        );
        assert!(KernelOrigin { port: 1 }
            .hud_url(Some("a b"))
            .ends_with("&profile=a%20b"));
    }

    #[test]
    fn only_the_exact_loopback_origin_is_accepted() {
        for value in [
            "tauri://localhost/index.html",
            "https://127.0.0.1:4312/",
            "http://localhost:4312/",
            "http://127.0.0.1:4312.evil/",
            "http://127.0.0.1/",
            "http://user:pass@127.0.0.1:4312/",
        ] {
            let rejected = value
                .parse::<tauri::Url>()
                .map(|url| KernelOrigin::parse(&url).is_none())
                .unwrap_or(true);
            assert!(rejected, "{value} must be rejected");
        }
    }

    fn png_base64() -> String {
        // The PNG signature alone, base64-encoded, padded to a full group.
        "iVBORw0KGgo=".to_string()
    }

    fn view_with_sessions(
        sessions: Vec<(&str, &str)>,
        with_snapshot: bool,
    ) -> crate::computer_use_control::ComputerUseControlView {
        use agi_computer_use::{
            AuditSnapshot, BrokerSnapshot, ClientSession, ClientSessionKey, ControlState,
        };
        let sessions: Vec<ClientSession> = sessions
            .into_iter()
            .map(|(client_id, session_id)| ClientSession {
                key: ClientSessionKey::new(client_id, session_id),
                registered_epoch: 1,
            })
            .collect();
        let snapshot = with_snapshot.then(|| BrokerSnapshot {
            state: ControlState::Running,
            state_epoch: 3,
            snapshot_id: Some("snapshot-3".to_string()),
            sessions: sessions.clone(),
            approval_count: 0,
            approvals: Vec::new(),
            audit: AuditSnapshot::disabled(),
            control_owner: None,
            input_lease: None,
            active_frames: 0,
        });
        crate::computer_use_control::ComputerUseControlView {
            profile: Some("desktop".to_string()),
            status: crate::computer_use_control::ComputerUseControlStatus {
                available: true,
                enrolled: true,
                running: true,
                detail: "ready".to_string(),
                execution_available: true,
                unavailable_reason: None,
            },
            phase: Some(ControlState::Running),
            snapshot,
            sessions,
            pending_approvals: Vec::new(),
            audit_tail: None,
            audit_error: None,
        }
    }

    fn record_frame(client_id: &str, session_id: &str) -> agi_computer_use::ClientSessionKey {
        use agi_computer_use::ThumbnailCapture;
        let key = agi_computer_use::ClientSessionKey::new(client_id, session_id);
        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.record(
            key.clone(),
            ThumbnailCapture {
                snapshot_id: "snapshot-swift-1".to_string(),
                app_bundle_id: "com.example.editor".to_string(),
                app_name: "TextEdit".into(),
                window_title: None,
                window_id: "1".to_string(),
                width: 1600,
                height: 1200,
                scale: 2.0,
                png_base64: png_base64(),
                captured_at_unix_ms: 1_700_000_000_000,
            },
        );
        key
    }

    #[test]
    fn hud_frames_follow_the_sessions_the_broker_lists() {
        let listed = record_frame("hud-test-client", "hud-test-session");
        let other = record_frame("hud-test-other", "hud-test-other");

        let view = view_with_sessions(vec![("hud-test-client", "hud-test-session")], true);
        let frames = hud_thumbnails(&view);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].client_id, listed.client_id);
        assert_eq!(frames[0].session_id, listed.session_id);
        assert_eq!(frames[0].png_base64.as_deref(), Some(png_base64().as_str()));

        // The page reads one flattened object: the control view's own fields,
        // plus the frames, exactly as `computer_use_hud_snapshot` answers.
        let answer = ComputerUseHudSnapshot {
            view,
            thumbnails: frames,
        };
        let json = serde_json::to_value(&answer).expect("wire form");
        assert_eq!(json["profile"], "desktop");
        assert_eq!(json["phase"], "running");
        assert_eq!(json["sessions"][0]["key"]["clientId"], "hud-test-client");
        assert_eq!(json["thumbnails"][0]["clientId"], "hud-test-client");
        assert_eq!(json["thumbnails"][0]["pngBase64"], png_base64());
        assert_eq!(json["thumbnails"][0]["stale"], false);
        assert!(json.get("view").is_none());

        // Fail closed: no broker snapshot, no frames.
        let without = view_with_sessions(vec![("hud-test-client", "hud-test-session")], false);
        assert!(hud_thumbnails(&without).is_empty());

        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove_session(&listed);
        guard.remove_session(&other);
        // Other tests may be holding their own sessions in the same store;
        // only these two are this test's business.
        let remaining = guard.snapshot();
        assert!(remaining.iter().all(
            |frame| frame.client_id != "hud-test-client" && frame.client_id != "hud-test-other"
        ));
    }

    #[test]
    fn a_frame_for_a_session_the_broker_did_not_list_is_not_shown() {
        let recorded = record_frame("hud-test-stale", "hud-test-stale");
        let view = view_with_sessions(vec![], true);
        assert!(hud_thumbnails(&view).is_empty());

        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove_session(&recorded);
        let remaining = guard.snapshot();
        assert!(remaining
            .iter()
            .all(|frame| frame.client_id != "hud-test-stale"));
    }
}
