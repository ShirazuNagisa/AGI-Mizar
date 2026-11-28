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
//! ### Why the switch owns its visibility
//!
//! A panel that reports on a tool nobody turned on can only say "不可用" (or, on
//! a bad day, "读取失败"): it is noise that reads as a fault. So
//! [`HudVisibility`] maps the toolbox switch `tools.computer_use` to exactly one
//! of two states, the launch path presents the window only when it is `Shown`,
//! and the switch's setup/teardown hooks call [`show`]/[`hide`] as it changes.
//!
//! ### Why it joins every Space and full-screen applications
//!
//! Raising the window level keeps it above ordinary windows, but AppKit also
//! has to put it in the *space* of whatever is in front: an application in full
//! screen gets its own space, and a window that does not join it is simply not
//! there. [`follow_every_space_and_full_screen`] adds the three collection
//! behavior bits that make the panel follow the person — which is also what
//! every "always visible" overlay on macOS does.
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use agi_computer_use::{
    ClientSessionKey, DshCallActivity, DshCallIdentity, DshCallPhase, ThumbnailView,
};
use objc2_app_kit::NSWindowCollectionBehavior;
use tauri::{
    AppHandle, Manager, PhysicalPosition, WebviewUrl, WebviewWindow, WebviewWindowBuilder,
};

use crate::computer_use_control::{
    computer_use_control_snapshot, project_activity_control_view, select_snapshot_activity,
    ComputerUseActivityView,
};
use crate::computer_use_dsh::{
    main_active_computer_use_owner, verify_hud_snapshot_webview, verify_main_snapshot_webview,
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

/// Whether the indicator belongs on screen right now.
///
/// A value, not an action: the switch owns this decision, and everything below
/// only turns it into the one AppKit call that matches. Keeping the two apart is
/// what lets the launch path — which can finish its build seconds after a person
/// already flipped the switch back off — agree with the switch instead of
/// overriding it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HudVisibility {
    Hidden,
    Shown,
}

impl HudVisibility {
    /// The only mapping from the toolbox switch to the panel.
    ///
    /// There is deliberately no third state (no "attached but idle"): a HUD that
    /// outlives the switch is exactly the empty, "读取失败" window this replaces.
    pub fn from_enabled(enabled: bool) -> Self {
        if enabled {
            Self::Shown
        } else {
            Self::Hidden
        }
    }

    /// Whether this intent calls for ordering the window front.
    pub fn is_shown(self) -> bool {
        matches!(self, Self::Shown)
    }
}

/// The panel's current intent, shared by the launch thread and the switch hooks.
///
/// The launch thread waits for the kernel origin for up to [`ORIGIN_WAIT`], and
/// the result of that wait is applied whenever it arrives. Reading this at the
/// moment of the build — rather than capturing the switch's state when the wait
/// started — is what keeps a slow launch from re-showing a panel the switch has
/// since hidden.
#[derive(Debug)]
struct DesiredVisibility(AtomicBool);

impl DesiredVisibility {
    const fn new(enabled: bool) -> Self {
        Self(AtomicBool::new(enabled))
    }

    fn get(&self) -> HudVisibility {
        HudVisibility::from_enabled(self.0.load(Ordering::SeqCst))
    }

    /// Record an intent and hand it back, so a caller can act on the same value.
    fn set(&self, visibility: HudVisibility) -> HudVisibility {
        self.0.store(visibility.is_shown(), Ordering::SeqCst);
        visibility
    }

    fn set_enabled(&self, enabled: bool) -> HudVisibility {
        self.set(HudVisibility::from_enabled(enabled))
    }
}

/// The one process-wide intent. `false` until the launch has read the switch,
/// which is the safe answer: nothing is shown before the switch has spoken.
static DESIRED: DesiredVisibility = DesiredVisibility::new(false);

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
/// `enabled` is the toolbox switch at launch (`tools.computerUse`). It decides
/// whether the window that gets built is presented: a launch with the switch off
/// creates nothing on screen, and no later step of this module can override that
/// on its own — only [`show`] can, and only when the switch has actually been
/// turned on.
///
/// Safe to call once per launch from `attach_kernel`; a second call finds the
/// window and returns without building another.
pub fn attach(app: &tauri::AppHandle, enabled: bool) -> tauri::Result<()> {
    // The switch speaks before anything is built: a helper thread that finishes
    // its wait later reads this value, not the one the launch started with.
    DESIRED.set_enabled(enabled);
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
    follow_every_space_and_full_screen(&window);
    window.set_focusable(false)?;
    // `show()` is `makeKeyAndOrderFront`, which is a request to become the key
    // window and, on some macOS versions, activates the application with it.
    // `orderFrontRegardless` is the AppKit call that means "put this above the
    // others and leave the active application alone".
    //
    // It is also the call that overrides `visible(false)` in the builder, so the
    // switch — not the launch — decides whether it happens. With the switch off
    // the window stays hidden and unclickable; `hide` is belt and braces for a
    // window that was already ordered front by someone else.
    match DESIRED.get() {
        HudVisibility::Shown => order_front(&window),
        HudVisibility::Hidden => window.hide()?,
    }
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

/// The collection behavior the panel needs: every Space, and above a full-screen
/// application.
///
/// `always_on_top` raises the window level but says nothing about Spaces; a
/// window that does not join all of them simply is not on the Space a
/// full-screen application creates, so it disappears behind that application
/// even while the broker is working. The three bits say:
///
/// - `CanJoinAllSpaces`: present on every Space, not just the one it was opened on;
/// - `FullScreenAuxiliary`: allowed to be shown alongside a full-screen app;
/// - `Stationary`: not swept aside by Mission Control or a Space switch.
///
/// Tauri's `set_visible_on_all_workspaces` covers only the first of the three, so
/// this goes through AppKit directly — the same route as [`float_above_windows`].
/// The bits already present are kept rather than replaced: tao owns the rest of
/// the mask, and dropping one it set could cost behavior this module does not
/// know about.
fn hud_collection_behavior(current: NSWindowCollectionBehavior) -> NSWindowCollectionBehavior {
    current
        | NSWindowCollectionBehavior::CanJoinAllSpaces
        | NSWindowCollectionBehavior::FullScreenAuxiliary
        | NSWindowCollectionBehavior::Stationary
}

/// Let the panel follow the person to every Space and onto a full-screen app.
///
/// Applied at the same two moments as [`float_above_windows`] — right after
/// creation and on every explicit show — because both are window properties an
/// order-front can leave behind.
fn follow_every_space_and_full_screen(window: &WebviewWindow) {
    use objc2_app_kit::NSWindow;

    let Ok(handle) = window.ns_window() else {
        return;
    };
    if handle.is_null() {
        return;
    }
    // SAFETY: `ns_window` returns this window's own `NSWindow`, and the caller is
    // on the main thread (build and show both dispatch here through the event
    // loop).
    unsafe {
        let ns_window = &*handle.cast::<NSWindow>();
        let current = ns_window.collectionBehavior();
        ns_window.setCollectionBehavior(hud_collection_behavior(current));
    }
}

/// The window this command family acts on, or the reason there is none.
fn hud(app: &AppHandle) -> Result<WebviewWindow, String> {
    app.get_webview_window(HUD_LABEL)
        .ok_or_else(|| "悬浮指示器尚未创建：主窗口还没有到达内核 origin".to_string())
}

/// Show the panel because the switch is on.
///
/// Best effort: the toolbox transaction that calls this must not fail because
/// the launch never found the kernel origin. The intent is recorded first, so a
/// window built after this call (the origin wait can still be running) comes up
/// visible instead of quietly contradicting the switch.
pub fn show(app: &AppHandle) {
    DESIRED.set_enabled(true);
    let Some(window) = app.get_webview_window(HUD_LABEL) else {
        crate::startup::note("hud: Computer Use 已开启，但悬浮指示器窗口尚未创建");
        return;
    };
    let panel = window.clone();
    let _ = window.run_on_main_thread(move || {
        // Ordered front, not shown: showing would ask to become the key window.
        order_front(&panel);
        // Ordering an AppKit window front may put it back at the ordinary level;
        // re-raising it is cheap and this is the place that would drift.
        float_above_windows(&panel);
        follow_every_space_and_full_screen(&panel);
    });
}

/// Hide the panel because the switch is off.
///
/// The intent is recorded before the window is touched, so a build still waiting
/// for the kernel origin cannot bring the panel back. A missing window is not an
/// error: it means the panel was never on screen to begin with.
pub fn hide(app: &AppHandle) {
    DESIRED.set_enabled(false);
    let Some(window) = app.get_webview_window(HUD_LABEL) else {
        return;
    };
    let panel = window.clone();
    let _ = window.run_on_main_thread(move || {
        let _ = panel.hide();
    });
}

#[tauri::command]
pub fn computer_use_hud_show(app: AppHandle) -> Result<(), String> {
    // Kept for the page: a request to show a panel that does not exist is still
    // worth reporting, unlike the switch hook, which must not fail on it.
    hud(&app)?;
    show(&app);
    Ok(())
}

#[tauri::command]
pub fn computer_use_hud_hide(app: AppHandle) -> Result<(), String> {
    hud(&app)?;
    hide(&app);
    Ok(())
}

#[tauri::command]
pub fn computer_use_hud_toggle(app: AppHandle) -> Result<(), String> {
    let window = hud(&app)?;
    let visible = window.is_visible().map_err(|error| error.to_string())?;
    if visible {
        hide(&app);
    } else {
        show(&app);
    }
    Ok(())
}

/// What the HUD draws: the broker view the main window may read, plus the
/// frames the broker itself admitted for the sessions in that view.
///
/// `view` is flattened into the JSON, so the page sees the existing control-view
/// fields plus `thumbnails` and, for the main Agent page, one optional scoped
/// `activity`. The floating indicator never receives an activity projection.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseHudSnapshot {
    #[serde(flatten)]
    view: crate::computer_use_control::ComputerUseControlView,
    thumbnails: Vec<ThumbnailView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<ComputerUseActivityView>,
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

fn thumbnail_matches_round(thumbnail: &ThumbnailView, activity: &DshCallIdentity) -> bool {
    thumbnail.identity.as_ref().is_some_and(|identity| {
        identity.session_id == activity.session_id && identity.turn == activity.turn
    })
}

const fn activity_can_carry_thumbnail(phase: DshCallPhase) -> bool {
    matches!(
        phase,
        DshCallPhase::AwaitingApproval | DshCallPhase::Running | DshCallPhase::Completed
    )
}

fn latest_activity_thumbnail<'a>(
    owner: &ClientSessionKey,
    activity: &DshCallIdentity,
    thumbnails: &'a [ThumbnailView],
) -> Option<&'a ThumbnailView> {
    thumbnails
        .iter()
        .filter(|thumbnail| {
            thumbnail.client_id == owner.client_id
                && thumbnail.session_id == owner.session_id
                && thumbnail_matches_round(thumbnail, activity)
                && !thumbnail.stale
                && thumbnail.png_base64.is_some()
        })
        .max_by_key(|thumbnail| thumbnail.captured_at_unix_ms)
}

/// Add a target only when the broker left real evidence for the same round.
///
/// Brokers that later include `appBundleId`/`windowId` on the activity itself
/// keep those values. Older ones may only have the DSH-scoped thumbnail, which
/// is still exact session/turn evidence rather than a guessed window.
fn enrich_activity_target(
    mut activity: ComputerUseActivityView,
    owner: &ClientSessionKey,
    source: &DshCallActivity,
    thumbnails: &[ThumbnailView],
) -> ComputerUseActivityView {
    if activity.app_bundle_id.is_some() && activity.window_id.is_some() {
        return activity;
    }
    let Some(thumbnail) = latest_activity_thumbnail(owner, &source.identity, thumbnails) else {
        return activity;
    };
    if activity.app_bundle_id.is_none() {
        let app = thumbnail.app_bundle_id.trim();
        if !app.is_empty() {
            activity.app_bundle_id = Some(app.to_string());
        }
    }
    if activity.window_id.is_none() {
        let window = thumbnail.window_id.trim();
        if !window.is_empty() {
            activity.window_id = Some(window.to_string());
        }
    }
    activity
}

/// Frames the main Agent activity may draw.
///
/// Bound to the active enrollment, the same bare DSH session and turn, the
/// selected activity's known app/window, a real PNG, and a non-stale broker
/// record. A raw `ClientSessionKey` alone is never enough.
fn activity_thumbnails(
    owner: &ClientSessionKey,
    activity: &ComputerUseActivityView,
    thumbnails: &[ThumbnailView],
) -> Vec<ThumbnailView> {
    if !activity_can_carry_thumbnail(activity.phase) {
        return Vec::new();
    }
    thumbnails
        .iter()
        .filter(|thumbnail| {
            thumbnail.client_id == owner.client_id
                && thumbnail.session_id == owner.session_id
                && thumbnail_matches_round(thumbnail, &activity.identity)
                && !thumbnail.stale
                && thumbnail.png_base64.is_some()
                && activity
                    .app_bundle_id
                    .as_deref()
                    .is_none_or(|app| thumbnail.app_bundle_id == app)
                && activity
                    .window_id
                    .as_deref()
                    .is_none_or(|window| thumbnail.window_id == window)
        })
        .cloned()
        .collect()
}

async fn main_agent_snapshot(
    webview: WebviewWindow,
) -> Result<Option<ComputerUseHudSnapshot>, String> {
    let Some(owner) = main_active_computer_use_owner(&webview).await? else {
        return Ok(None);
    };
    let core = owner.core();
    let Some(snapshot) = core
        .computer_use()
        .activity_snapshot()
        .map_err(|error| error.to_string())?
    else {
        return Ok(None);
    };
    let Some(selected) = select_snapshot_activity(&snapshot).cloned() else {
        return Ok(None);
    };
    if selected.bridge_owner.client_id != owner.enrollment_id() {
        return Ok(None);
    }

    let live = agi_computer_use::live_thumbnails();
    let activity = enrich_activity_target(
        ComputerUseActivityView::from_broker(&selected),
        &selected.bridge_owner,
        &selected,
        &live,
    );
    let thumbnails = activity_thumbnails(&selected.bridge_owner, &activity, &live);
    let host = core.computer_use().status();
    let view = project_activity_control_view(
        owner.profile(),
        owner.enrollment_id(),
        Some(&host),
        &snapshot,
        Some(&selected),
    );
    Ok(Some(ComputerUseHudSnapshot {
        view,
        thumbnails,
        activity: Some(activity),
    }))
}

async fn hud_snapshot(
    webview: WebviewWindow,
    app: AppHandle,
    profile: String,
    audit_limit: Option<usize>,
) -> Result<Option<ComputerUseHudSnapshot>, String> {
    verify_hud_snapshot_webview(&webview)?;
    let main = app
        .get_webview_window(MAIN_LABEL)
        .ok_or_else(|| "主窗口不存在，Computer Use 状态不可读".to_string())?;
    verify_main_snapshot_webview(&main)?;
    let view = computer_use_control_snapshot(main, profile, audit_limit).await?;
    let thumbnails = hud_thumbnails(&view);
    Ok(Some(ComputerUseHudSnapshot {
        view,
        thumbnails,
        activity: None,
    }))
}

/// Read the broker for the HUD or the main-window Agent page.
///
/// `computer_use_control_snapshot` only answers the main window — that check is
/// the point of it and is not relaxed here. The HUD is a different window, so it
/// asks this proxy, which calls that exact command with the main window as the
/// caller. The HUD can therefore never see a broker view the main window would
/// not be allowed to see.
///
/// The main window must omit `profile`; in that case this uses the registered
/// active DSH owner and answers `None` unless that profile still owns the active
/// control view. Explicit HUD calls keep their original strictness.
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
    profile: Option<String>,
    audit_limit: Option<usize>,
) -> Result<Option<ComputerUseHudSnapshot>, String> {
    match (webview.label(), profile) {
        (MAIN_LABEL, None) => main_agent_snapshot(webview).await,
        (HUD_LABEL, Some(profile)) if !profile.trim().is_empty() => {
            hud_snapshot(webview, app, profile, audit_limit).await
        }
        (MAIN_LABEL, Some(_)) => Err("主窗口读取 Computer Use 快照时不能指定 profile".to_string()),
        (HUD_LABEL, _) => Err("Computer Use 悬浮指示器缺少 DSH profile".to_string()),
        _ => Err("只允许主窗口或 Computer Use 悬浮指示器读取快照".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::computer_use_control::select_activity;
    use agi_computer_use::{
        AuditSnapshot, BrokerSnapshot, ClientSession, ClientSessionKey, ControlState,
        DshCallActivity, DshCallIdentity, DshCallPhase,
    };

    fn url(value: &str) -> tauri::Url {
        value.parse().unwrap()
    }

    #[test]
    fn the_switch_is_the_only_thing_that_shows_the_panel() {
        assert_eq!(HudVisibility::from_enabled(false), HudVisibility::Hidden);
        assert!(!HudVisibility::from_enabled(false).is_shown());
        assert_eq!(HudVisibility::from_enabled(true), HudVisibility::Shown);
        assert!(HudVisibility::from_enabled(true).is_shown());
    }

    #[test]
    fn a_launch_with_the_switch_off_leaves_the_panel_hidden() {
        // What `attach(app, false)` records, and what `build` then reads: the
        // hidden branch, which never calls `orderFrontRegardless`.
        let launch = DesiredVisibility::new(false);
        assert_eq!(launch.get(), HudVisibility::Hidden);
        assert!(!launch.get().is_shown());

        // The same read with the switch on: the launch may present the window.
        let launch = DesiredVisibility::new(true);
        assert_eq!(launch.get(), HudVisibility::Shown);
    }

    #[test]
    fn turning_the_switch_off_hides_the_panel_immediately() {
        let desired = DesiredVisibility::new(false);

        // Switch on: the setup hook's `show` records it before touching a window,
        // so a build that finishes later already agrees.
        assert_eq!(desired.set_enabled(true), HudVisibility::Shown);
        assert!(desired.get().is_shown());

        // Switch off: the teardown hook's `hide` records it in one write, and the
        // next `build`/`show` decision sees the panel as hidden — no restart.
        assert_eq!(desired.set_enabled(false), HudVisibility::Hidden);
        assert_eq!(desired.get(), HudVisibility::Hidden);
        assert!(!desired.get().is_shown());
    }

    #[test]
    fn the_panel_joins_every_space_and_a_full_screen_app() {
        use objc2_app_kit::NSWindowCollectionBehavior;

        let behavior = hud_collection_behavior(NSWindowCollectionBehavior::Default);
        assert!(behavior.contains(NSWindowCollectionBehavior::CanJoinAllSpaces));
        assert!(behavior.contains(NSWindowCollectionBehavior::FullScreenAuxiliary));
        assert!(behavior.contains(NSWindowCollectionBehavior::Stationary));
        // Exactly those three bits: nothing extra, nothing missing.
        assert_eq!(behavior.bits(), (1 << 0) | (1 << 8) | (1 << 4));

        // Whatever tao already set survives — the panel adds to the mask instead
        // of replacing it.
        let existing =
            NSWindowCollectionBehavior::Managed | NSWindowCollectionBehavior::FullScreenPrimary;
        let merged = hud_collection_behavior(existing);
        assert!(merged.contains(NSWindowCollectionBehavior::Managed));
        assert!(merged.contains(NSWindowCollectionBehavior::FullScreenPrimary));
        assert!(merged.contains(NSWindowCollectionBehavior::CanJoinAllSpaces));
        assert!(merged.contains(NSWindowCollectionBehavior::FullScreenAuxiliary));
        assert!(merged.contains(NSWindowCollectionBehavior::Stationary));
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

    fn dsh_activity(phase: DshCallPhase, turn: u64, session: &str, call: &str) -> DshCallActivity {
        serde_json::from_value(serde_json::json!({
            "identity": {
                "sessionId": session,
                "turn": turn,
                "callId": call,
                "rootCallId": format!("root-{call}"),
            },
            "bridgeOwner": {
                "clientId": "enrollment-a",
                "sessionId": format!("connection-{session}"),
            },
            "tool": "computer-use.click",
            "phase": phase,
            "message": "progress",
            "percent": 40.0,
            "appBundleId": "com.example.editor",
            "windowId": "window-42",
        }))
        .expect("valid activity fixture")
    }

    #[test]
    fn scoped_activity_selection_prefers_running_then_keeps_settled_phases() {
        let activities = vec![
            dsh_activity(DshCallPhase::Completed, 9, "session-a", "completed"),
            dsh_activity(DshCallPhase::AwaitingApproval, 8, "session-a", "pending"),
            dsh_activity(DshCallPhase::Running, 1, "session-a", "running"),
        ];
        assert_eq!(
            select_activity(&activities).map(|activity| activity.phase),
            Some(DshCallPhase::Running)
        );

        let awaiting = vec![
            dsh_activity(DshCallPhase::Completed, 9, "session-a", "completed"),
            dsh_activity(DshCallPhase::AwaitingApproval, 4, "session-a", "pending"),
        ];
        assert_eq!(
            select_activity(&awaiting).map(|activity| activity.phase),
            Some(DshCallPhase::AwaitingApproval)
        );

        for phase in [
            DshCallPhase::Completed,
            DshCallPhase::Failed,
            DshCallPhase::Paused,
            DshCallPhase::Takeover,
        ] {
            let only = vec![dsh_activity(phase, 2, "session-a", "only")];
            assert_eq!(
                select_activity(&only).map(|activity| activity.phase),
                Some(phase)
            );
        }
    }

    #[test]
    fn activity_wire_shape_uses_snake_case_phase_and_bare_identity() {
        let activity = ComputerUseActivityView::from_broker(&dsh_activity(
            DshCallPhase::AwaitingApproval,
            3,
            "bare-session",
            "call-a",
        ));
        let json = serde_json::to_value(activity).unwrap();
        assert_eq!(json["phase"], "awaiting_approval");
        assert_eq!(json["identity"]["sessionId"], "bare-session");
        assert_eq!(json["identity"]["rootCallId"], "root-call-a");
    }

    fn png_base64() -> String {
        // The PNG signature alone, base64-encoded, padded to a full group.
        "iVBORw0KGgo=".to_string()
    }

    fn view_with_sessions(
        sessions: Vec<(&str, &str)>,
        with_snapshot: bool,
    ) -> crate::computer_use_control::ComputerUseControlView {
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

    fn record_activity_frame(
        client_id: &str,
        session_id: &str,
        identity: DshCallIdentity,
        app_bundle_id: &str,
        window_id: &str,
    ) -> agi_computer_use::ClientSessionKey {
        use agi_computer_use::ThumbnailCapture;
        let key = agi_computer_use::ClientSessionKey::new(client_id, session_id);
        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(guard.record_scoped(
            key.clone(),
            ThumbnailCapture {
                snapshot_id: "snapshot-swift-activity".to_string(),
                app_bundle_id: app_bundle_id.to_string(),
                app_name: "Editor".to_string(),
                window_title: Some("Draft".to_string()),
                window_id: window_id.to_string(),
                width: 1200,
                height: 800,
                scale: 2.0,
                png_base64: png_base64(),
                captured_at_unix_ms: 1_700_000_000_500,
            },
            Some(identity),
        ));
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
            activity: None,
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

    #[test]
    fn main_activity_frames_require_bound_session_turn_and_target() {
        let identity = DshCallIdentity {
            session_id: "dsh-activity-session".to_string(),
            turn: 7,
            call_id: "call-a".to_string(),
            root_call_id: "root-a".to_string(),
        };
        let recorded = record_activity_frame(
            "enrollment-a",
            "connection-session",
            identity.clone(),
            "com.example.editor",
            "window-42",
        );
        let activity = ComputerUseActivityView {
            identity,
            tool: "computer-use.click".to_string(),
            phase: DshCallPhase::Running,
            message: None,
            percent: None,
            app_bundle_id: Some("com.example.editor".to_string()),
            window_id: Some("window-42".to_string()),
        };
        let live = agi_computer_use::live_thumbnails();
        let owner = ClientSessionKey::new("enrollment-a", "connection-session");
        assert_eq!(activity_thumbnails(&owner, &activity, &live).len(), 1);
        assert!(activity_thumbnails(
            &ClientSessionKey::new("enrollment-b", "connection-session"),
            &activity,
            &live
        )
        .is_empty());
        assert!(activity_thumbnails(
            &ClientSessionKey::new("enrollment-a", "other-connection"),
            &activity,
            &live
        )
        .is_empty());

        let wrong_turn = ComputerUseActivityView {
            identity: DshCallIdentity {
                turn: 8,
                ..activity.identity.clone()
            },
            ..activity.clone()
        };
        assert!(activity_thumbnails(&owner, &wrong_turn, &live).is_empty());

        let wrong_window = ComputerUseActivityView {
            window_id: Some("window-99".to_string()),
            ..activity.clone()
        };
        assert!(activity_thumbnails(&owner, &wrong_window, &live).is_empty());

        let paused = ComputerUseActivityView {
            phase: DshCallPhase::Paused,
            ..activity
        };
        assert!(activity_thumbnails(&owner, &paused, &live).is_empty());

        let store = agi_computer_use::live_thumbnail_store();
        let mut guard = store
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove_session(&recorded);
    }
}
