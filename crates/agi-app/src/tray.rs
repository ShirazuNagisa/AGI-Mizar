//! The tray icon: the menu bar item on macOS, the notification-area icon on
//! Windows.
//!
//! The window is the whole product, but it is not the whole app: closing it must
//! leave the kernel (and the phone's connection) running, and the only way back
//! in is a tray icon. These things belong together — the tray, the window's close
//! behaviour, the panel under the icon — so they live in one file.
//!
//! The two desktops ask for different shapes. macOS draws the icon in the menu
//! bar, where a template image, no menu and a panel hanging from the status
//! item's own rectangle are the native vocabulary. Windows draws it in the
//! notification area, where a right-click menu and a flyout above the pointer
//! are. Both end at the same three places: the window, its settings, and a quit
//! that actually quits.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tauri::tray::{MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewWindow, Wry};

use crate::shell;

/// The window's id, as the shell builds it.
const WINDOW: &str = "main";

/// The tray page's window id.
const PANEL: &str = "tray-panel";

/// The panel's width in logical pixels, shared with the page.
///
/// 288 rather than the old 232: the page puts a second line under each agent
/// ("空闲 · 共 3 个会话") beside a status dot and a chevron, and 232 cut that
/// line off. The page draws the whole window — no gutter around the card — so
/// the window *is* the card on every desktop; macOS rounds it with the
/// vibrancy view's own radius and the window's shadow follows that shape.
pub(crate) const PANEL_WIDTH: f64 = 288.0;

/// The tray, so a refresh can replace its menu or repaint its icon.
static TRAY: Mutex<Option<TrayIcon<Wry>>> = Mutex::new(None);

/// Whether the panel's dismiss-on-blur handler is already attached. The panel
/// is created after [`install`] has run, so the handler is attached once the
/// window exists; this keeps a second call from attaching it twice.
static PANEL_DISMISS_WATCHED: AtomicBool = AtomicBool::new(false);

/// When the panel last hid itself because it lost focus.
///
/// A tray click is an outside click as far as the window server is concerned:
/// the click that dismisses the panel can therefore also be the click that
/// reaches the tray icon, and without this mark the same click would hide the
/// panel and immediately reopen it — the toggle would be dead. [`toggle_panel`]
/// reads this mark to recognise that second half of one click.
static LAST_AUTO_HIDE: Mutex<Option<Instant>> = Mutex::new(None);

/// How long after an automatic hide a tray click is still treated as the click
/// that closed the panel rather than a new "open" request.
const AUTO_HIDE_ECHO: Duration = Duration::from_millis(300);

/// The point a Windows panel was opened from (the pointer), kept so the resize
/// that follows the first measurement can put the panel back under the icon
/// instead of leaving it floating mid-screen.
#[cfg(windows)]
static PANEL_ANCHOR: Mutex<Option<tauri::PhysicalPosition<f64>>> = Mutex::new(None);

/// Whether the taskbar is currently light, so the two-second poll only repaints
/// the icon when the answer actually changed.
#[cfg(windows)]
static TASKBAR_IS_LIGHT: AtomicBool = AtomicBool::new(true);

/// Install the tray icon and the close-to-tray behaviour.
pub fn install(app: &AppHandle, window: &WebviewWindow) -> tauri::Result<()> {
    // The mark's white cut-out, not the coloured bundle icon: a status item is
    // drawn in the menu bar's own light, and a coloured square next to the
    // system's glyphs is the one place this app looks like a guest.
    #[cfg(target_os = "macos")]
    let builder = TrayIconBuilder::with_id("main")
        .icon(tauri::image::Image::from_bytes(include_bytes!(
            "../icons/tray-white.png"
        ))?)
        // A template image is the menu bar's own vocabulary: macOS uses only
        // the alpha channel and paints the glyph in the bar's foreground
        // colour, so the ring is black on a light menu bar and white on a dark
        // one — legible in both, with no second asset and no polling.
        .icon_as_template(true)
        // A left click is "show me the window" — unless the operator asked for
        // the menu instead, which is the menu-bar-only way to work. The flag is
        // read now and re-applied whenever it changes.
        .show_menu_on_left_click(shell::tray_menu_only());

    // The notification area draws its own theme, not the app's: the icon is the
    // same white ring as the menu bar's, but tray-icon cannot template-recolour
    // it, so the glyph is painted black or white from the taskbar's light/dark
    // switch (see `follow_taskbar_theme`). The icon itself has no tile or
    // background — at 16pt a coloured square is a smudge, not a mark. A
    // right-click menu is where Windows puts the two actions the flyout does
    // not carry (show the window, quit). The menu is the *right* button's here:
    // a left click is the shell's own action (`left_click`), because leaving it
    // to the platform meant that whenever that menu did not come up, the page
    // it replaced was suppressed too and the icon answered nothing at all.
    #[cfg(windows)]
    let builder = {
        let light = read_taskbar_is_light();
        TASKBAR_IS_LIGHT.store(light, Ordering::Relaxed);
        TrayIconBuilder::with_id("main")
            .icon(tray_icon(light)?)
            .menu(&tray_menu(app)?)
            .on_menu_event(|app, event| match event.id().as_ref() {
                "open" => show_window(app),
                "settings" => show_settings(app),
                "quit" => app.exit(0),
                _ => {}
            })
            .show_menu_on_left_click(false)
    };

    // Tauri's tray also exists on the Unix desktops, where the panel simply
    // follows the pointer; nothing there needs a menu of its own.
    #[cfg(not(any(target_os = "macos", windows)))]
    let builder = TrayIconBuilder::with_id("main")
        .icon(tauri::image::Image::from_bytes(include_bytes!(
            "../icons/32x32.png"
        ))?)
        .show_menu_on_left_click(shell::tray_menu_only());

    let tray = builder
        .tooltip("AGI Mizar")
        .on_tray_icon_event(move |tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                // The switch chooses *which* surface the click opens, never
                // whether one opens. A tray icon that answers with nothing is
                // the one failure this must not have, so the shell draws the
                // outcome itself instead of asking the platform to open a menu
                // on the left button.
                match left_click(shell::tray_menu_only()) {
                    TrayClick::Panel => toggle_panel(tray.app_handle()),
                    TrayClick::Window => show_window(tray.app_handle()),
                }
            }
        })
        .build(app)?;

    *TRAY.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(tray);

    // The taskbar's theme can change while the app runs (Settings, a theme
    // switch, a scheduled dark mode), and the notification area does not tell
    // anyone. Poll it the way the Dock icon already polls the window theme:
    // every two seconds, on the main thread, and repaint only on a change.
    #[cfg(windows)]
    {
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let handle = handle.clone();
                let for_thread = handle.clone();
                let _ = handle.run_on_main_thread(move || follow_taskbar_theme(&for_thread));
            }
        });
    }

    // Closing the window hides it. The kernel keeps running, the tray keeps the
    // way back, and the only thing that ends the process is Quit.
    let handle = app.clone();
    window.on_window_event(move |event| {
        if let tauri::WindowEvent::CloseRequested { api, .. } = event {
            api.prevent_close();
            if let Some(window) = handle.get_webview_window(WINDOW) {
                let _ = window.hide();
            }
        }
    });

    // The panel is created later (it needs the kernel URL), so its handler is
    // attached then: `watch_panel_dismiss` is called from `attach_kernel` right
    // after the window exists, and again from `toggle_panel` in case a build
    // ever shows the panel through another path. Attaching it here could only
    // fail — at this point `get_webview_window("tray-panel")` is None, which is
    // exactly why clicks outside the panel never dismissed it.

    Ok(())
}

/// Make the tray page hide itself when it stops being the focused window.
///
/// Called once the `tray-panel` window exists. Clicking another app, the
/// desktop, or another menu-bar item takes focus away from the panel, and the
/// window server reports that as `WindowEvent::Focused(false)` on every desktop;
/// no global mouse listener is needed. Idempotent, and safe to call from the
/// main thread only (window events and the tray callbacks both run there).
pub fn watch_panel_dismiss(app: &AppHandle) {
    if PANEL_DISMISS_WATCHED.swap(true, Ordering::Relaxed) {
        return;
    }
    let Some(panel) = app.get_webview_window(PANEL) else {
        // No panel yet: leave the flag off so a later call can attach it.
        PANEL_DISMISS_WATCHED.store(false, Ordering::Relaxed);
        return;
    };
    let handle = panel.clone();
    panel.on_window_event(move |event| {
        if let tauri::WindowEvent::Focused(false) = event {
            // A panel hidden by the toggle itself also resigns focus; only a
            // hide that this handler performs is an "outside click" worth
            // remembering, or a quick reopen would look like a repeat of the
            // click that just closed it.
            if handle.is_visible().unwrap_or(false) {
                let _ = handle.hide();
                *LAST_AUTO_HIDE
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(Instant::now());
            }
        }
    });
}

/// Whether the panel hid itself (rather than being toggled shut) a moment ago.
///
/// Reads and clears the mark: exactly one tray click can be the closing half of
/// an outside click.
fn panel_just_auto_hid() -> bool {
    let mut last = LAST_AUTO_HIDE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let earlier = last.take();
    earlier.is_some_and(|at| at.elapsed() <= AUTO_HIDE_ECHO)
}

/// The notification-area menu.
///
/// Three rows in the order Windows puts them: the thing the icon is for, the
/// place to change how it behaves, and the way to end the process.
#[cfg(windows)]
fn tray_menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<Wry>> {
    tauri::menu::MenuBuilder::new(app)
        .text("open", "打开 AGI Mizar")
        .separator()
        .text("settings", "设置…")
        .text("quit", "退出 AGI Mizar")
        .build()
}

/// What a left click on the tray icon opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code)] // `Window` is the Windows branch; see `left_click`.
pub(crate) enum TrayClick {
    /// The page under the icon: the quick menu with the agents and phones.
    Panel,
    /// The window, on whatever it was showing.
    Window,
}

/// Which surface a left click opens.
///
/// The switch says what it means — on, the quick menu; off, the window (its
/// own detail text has always promised the window). Windows honoured neither:
/// it suppressed the page and left the click to the platform's native menu,
/// which belongs to the right button; when that menu did not come up on a left
/// click the page was already gone, so the icon answered with nothing. The
/// click is the shell's action on both desktops now, and the native menu stays
/// where Windows puts its menus.
///
/// macOS has no menu on its status item (the page replaced it), so its click
/// has only ever been the page; the switch is remembered but chooses nothing
/// there.
pub(crate) fn left_click(menu_only: bool) -> TrayClick {
    #[cfg(windows)]
    {
        if menu_only {
            TrayClick::Panel
        } else {
            TrayClick::Window
        }
    }
    #[cfg(not(windows))]
    {
        let _ = menu_only;
        TrayClick::Panel
    }
}

/// Show the page under the tray icon, or hide it if it is already open.
pub fn toggle_panel(app: &AppHandle) {
    let Some(panel) = app.get_webview_window(PANEL) else {
        // No panel in this process (a build without the tray page, or a window
        // that failed to create): the click must still land somewhere, so the
        // window is the answer rather than nothing.
        show_window(app);
        return;
    };
    // The window is created after `install`; attach the dismiss handler on the
    // first click that can reach it, in case a build never ran the attach path.
    watch_panel_dismiss(app);
    if panel.is_visible().unwrap_or(false) {
        let _ = panel.hide();
        return;
    }
    // The same click that dismissed the panel can arrive here as a click on
    // the tray icon (the panel lost focus first). In that case the person just
    // closed the panel, so do not open it again — the toggle would otherwise
    // be unable to close anything.
    if panel_just_auto_hid() {
        return;
    }

    // macOS anchors to the status item's own rectangle, so the panel sits under
    // the icon wherever the person has dragged it.
    #[cfg(target_os = "macos")]
    {
        if let Some((x, y)) = tray_anchor(app) {
            let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
        }
    }

    // Windows has no rectangle to ask for: the notification area is drawn by
    // Explorer, and the pointer's position at the click is the honest anchor.
    // The pointer's monitor decides the work area, which is what keeps the
    // flyout off the taskbar and off the screen edge it is pinned to.
    #[cfg(windows)]
    {
        let anchor = app.cursor_position().ok();
        *PANEL_ANCHOR
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = anchor;
        let position = match (anchor, panel.outer_size()) {
            (Some(cursor), Ok(size)) => window_anchor(app, size, cursor),
            _ => None,
        };
        if let Some((x, y)) = position {
            let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
        }
    }

    // The Unix fallback has no status-item rectangle either; the pointer is the
    // anchor the desktop itself would use.
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        if let (Some(cursor), Ok(size)) = (app.cursor_position().ok(), panel.outer_size()) {
            let x = cursor.x as i32 - size.width as i32;
            let y = cursor.y as i32 - size.height as i32;
            let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
        }
    }

    let _ = panel.show();
    let _ = panel.set_focus();
}

/// Where the panel's top-left corner goes on Windows: above the pointer,
/// right-aligned to it, inside the monitor's work area.
///
/// The notification area can sit on any edge of any monitor, so the corner is
/// placed and then clamped: the panel opens above the pointer when there is
/// room and below it when there is not, and never past the work area's edge —
/// that is already the taskbar. Only the shell knows which monitor the click
/// landed on, which is why this is computed here and not in the page.
#[cfg(windows)]
fn window_anchor(
    app: &AppHandle,
    size: tauri::PhysicalSize<u32>,
    cursor: tauri::PhysicalPosition<f64>,
) -> Option<(i32, i32)> {
    let monitor = app
        .monitor_from_point(cursor.x, cursor.y)
        .ok()
        .flatten()
        .or_else(|| app.primary_monitor().ok().flatten())?;
    let work = monitor.work_area();
    let margin = (8.0 * monitor.scale_factor()).round() as i32;
    let width = i32::try_from(size.width).ok()?;
    let height = i32::try_from(size.height).ok()?;

    let left = work.position.x + margin;
    let top = work.position.y + margin;
    let right = work.position.x + i32::try_from(work.size.width).ok()? - width - margin;
    let bottom = work.position.y + i32::try_from(work.size.height).ok()? - height - margin;
    // A panel larger than the work area cannot be placed inside it; keeping its
    // top-left corner on screen is better than a panicking clamp.
    let max_x = right.max(left);
    let max_y = bottom.max(top);

    let x = (cursor.x as i32 - width + margin).clamp(left, max_x);
    let above = cursor.y as i32 - height - margin;
    let y = if above < top {
        (cursor.y as i32 + margin).clamp(top, max_y)
    } else {
        above.clamp(top, max_y)
    };
    Some((x, y))
}

/// Re-place the panel after the tray page reports its real height.
///
/// The page is created at a placeholder size and measures itself on its first
/// frame. On Windows the panel opens from the notification area, so shrinking
/// it while leaving the top-left corner alone would lift it off the icon;
/// recomputing from the pointer keeps the bottom edge where the click put it.
#[cfg(windows)]
pub fn reposition_panel(app: &AppHandle, height: f64) {
    let Some(panel) = app.get_webview_window(PANEL) else {
        return;
    };
    if !panel.is_visible().unwrap_or(false) {
        return;
    }
    let anchor = *PANEL_ANCHOR
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(cursor) = anchor else {
        return;
    };
    let scale = panel.scale_factor().unwrap_or(1.0);
    let width = (PANEL_WIDTH * scale).round() as u32;
    let height = (height.max(120.0) * scale).round() as u32;
    if let Some((x, y)) = window_anchor(app, tauri::PhysicalSize::new(width, height), cursor) {
        let _ = panel.set_position(tauri::PhysicalPosition::new(x, y));
    }
}

/// Where the macOS panel's top-left corner goes: the status item, right-aligned.
#[cfg(target_os = "macos")]
fn tray_anchor(app: &AppHandle) -> Option<(i32, i32)> {
    let tray = TRAY
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()?;
    let rect = tray.rect().ok().flatten()?;
    let position = rect.position.to_physical::<i32>(1.0);
    let size = rect.size.to_physical::<u32>(1.0);
    let scale = app
        .get_webview_window(PANEL)
        .and_then(|panel| panel.scale_factor().ok())
        .unwrap_or(1.0);
    let width = (PANEL_WIDTH * scale) as i32;
    Some((
        position.x + size.width as i32 - width,
        position.y + size.height as i32 + (4.0 * scale) as i32,
    ))
}

/// Open the settings window, from the tray or the tray panel.
pub fn show_settings(app: &AppHandle) {
    let _ = crate::settings_window::open(app, None);
}

/// Bring the window back, from the tray or from a second launch.
pub fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window(WINDOW) {
        // Hidden and minimized are two different states, and a window that was
        // minimized before it was hidden comes back minimized unless it is
        // restored first — `show` alone leaves a taskbar button and no window.
        let _ = window.unminimize();
        let _ = window.show();
        let _ = window.set_focus();
    }
}

/// Whether `SystemUsesLightTheme` says the taskbar is light.
///
/// The registry value is a DWORD where 1 is light; 0 is dark. Windows treats
/// the switch as a boolean, so any other non-zero value is light as well.
///
/// `None` means the value could not be read: no `Personalize` key, a profile
/// that has never opened Settings, or a policy that removed it. The fallback
/// is light, because that is the out-of-the-box Windows taskbar and it keeps
/// the answer predictable: an unreadable registry and a fresh profile both
/// paint the black glyph, never a colour that depends on when the read failed.
#[cfg(any(windows, test))]
fn taskbar_is_light(system_uses_light_theme: Option<u32>) -> bool {
    match system_uses_light_theme {
        Some(0) => false,
        Some(_) => true,
        None => true,
    }
}

/// Read the taskbar's light/dark switch from the current user's settings.
///
/// `SystemUsesLightTheme` (not `AppsUseLightTheme`) is the one Explorer uses for
/// the taskbar and notification area, which is the surface the icon sits on.
#[cfg(windows)]
fn read_taskbar_is_light() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let value = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .and_then(|key| key.get_value::<u32, _>("SystemUsesLightTheme"))
        .ok();
    taskbar_is_light(value)
}

/// The tray image for a taskbar whose light/dark switch is `light`.
///
/// One asset, painted per theme: white as drawn for a dark taskbar, the same
/// glyph with its RGB zeroed (alpha untouched) for a light one. Doing this in
/// memory keeps the icon set to one file, exactly as macOS keeps one template.
#[cfg(windows)]
fn tray_icon(light: bool) -> tauri::Result<tauri::image::Image<'static>> {
    let white = tauri::image::Image::from_bytes(include_bytes!("../icons/tray-white.png"))?;
    Ok(if light {
        blackened_icon(white)
    } else {
        white.to_owned()
    })
}

/// Zero every pixel's RGB while keeping its alpha: white glyph to black glyph.
#[cfg(any(windows, test))]
fn blackened_icon(icon: tauri::image::Image<'_>) -> tauri::image::Image<'static> {
    let mut rgba = icon.rgba().to_vec();
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel[0] = 0;
        pixel[1] = 0;
        pixel[2] = 0;
    }
    tauri::image::Image::new_owned(rgba, icon.width(), icon.height())
}

/// Repaint the notification-area icon if the taskbar switched light/dark.
///
/// Runs on the main thread; the poller in [`install`] wakes it every two
/// seconds. Reading the registry is cheap, but the icon is only replaced when
/// the answer changes, so the tray is not asked to redraw on every tick.
#[cfg(windows)]
fn follow_taskbar_theme(app: &AppHandle) {
    let light = read_taskbar_is_light();
    if TASKBAR_IS_LIGHT.swap(light, Ordering::Relaxed) == light {
        return;
    }
    let Some(tray) = app.tray_by_id("main") else {
        return;
    };
    match tray_icon(light) {
        Ok(icon) => {
            if let Err(error) = tray.set_icon(Some(icon)) {
                tracing::warn!("tray: icon repaint failed — {error}");
            }
        }
        Err(error) => tracing::warn!("tray: icon could not be decoded — {error}"),
    }
}

/// The native appearance a window should start with, from the stored theme.
///
/// The page paints itself from the same preference; this only makes the
/// window's first frame — and its scrollbars and native controls — agree with
/// it. `system` and any unknown value follow the system, which is the default
/// the window server already uses.
pub(crate) fn window_theme(theme: &str) -> Option<tauri::Theme> {
    match theme {
        "dark" | "oled" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The three stored choices map to the native appearance, and a value this
    /// version does not know follows the system rather than guessing.
    #[test]
    fn the_stored_theme_maps_to_the_native_appearance() {
        assert_eq!(window_theme("system"), None);
        assert_eq!(window_theme("light"), Some(tauri::Theme::Light));
        assert_eq!(window_theme("dark"), Some(tauri::Theme::Dark));
        // The retired 1-Bit choice was a dark window.
        assert_eq!(window_theme("oled"), Some(tauri::Theme::Dark));
        assert_eq!(window_theme("sepia"), None);
    }

    /// The switch's off state is the window and its on state is the page on
    /// Windows; neither may be "nothing", which is the bug this replaced.
    #[cfg(windows)]
    #[test]
    fn the_switch_opens_the_page_or_the_window() {
        assert_eq!(left_click(true), TrayClick::Panel);
        assert_eq!(left_click(false), TrayClick::Window);
    }

    /// macOS attaches no menu to its status item; a click has always been the
    /// page, whatever the (remembered) switch says.
    #[cfg(not(windows))]
    #[test]
    fn a_click_is_the_page_where_there_is_no_native_menu() {
        assert_eq!(left_click(true), TrayClick::Panel);
        assert_eq!(left_click(false), TrayClick::Panel);
    }

    /// `SystemUsesLightTheme` is "1 = light, 0 = dark", any other non-zero is
    /// light (Windows reads it as a boolean), and unreadable means light — the
    /// out-of-the-box taskbar, and the documented fallback.
    #[test]
    fn the_taskbar_switch_maps_to_light() {
        assert!(taskbar_is_light(Some(1)));
        assert!(!taskbar_is_light(Some(0)));
        assert!(taskbar_is_light(Some(2)));
        assert!(taskbar_is_light(None));
    }

    /// Turning the white glyph black must touch only RGB: the alpha channel is
    /// the whole shape of a template-like mark, and a zeroed alpha would erase
    /// the icon on a dark taskbar instead of recolouring it.
    #[test]
    fn blackening_keeps_the_glyph_alpha() {
        let white = tauri::image::Image::new(&[255, 255, 255, 200, 12, 34, 56, 0], 2, 1);
        let black = blackened_icon(white);
        assert_eq!(black.rgba(), &[0, 0, 0, 200, 0, 0, 0, 0]);
        assert_eq!((black.width(), black.height()), (2, 1));
    }
}
