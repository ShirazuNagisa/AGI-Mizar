//! The settings window: one per app, opened from the menu (⌘,), the tray, the
//! tray panel and the page. It loads the same kernel page as the main window,
//! with `&window=settings`, so it shares the page's origin, storage and
//! broadcast channel.

use std::sync::OnceLock;

use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder};

/// The window's label, which the capabilities name.
pub const LABEL: &str = "settings";

/// The tabs a caller may ask for. Anything else is dropped, never put in a URL
/// or a script.
const TABS: [&str; 8] = [
    "account",
    "server",
    "devices",
    "approval",
    "appearance",
    "startup",
    "privacy",
    "about",
];

/// The kernel page's URL (token, theme and platform included), known once the
/// kernel is up. Written by `attach_kernel`, read here.
static PAGE_URL: OnceLock<String> = OnceLock::new();

/// Remember where the kernel page is, for windows opened later.
pub fn remember_url(url: &str) {
    let _ = PAGE_URL.set(url.to_string());
}

/// Open the settings window on `tab`, or bring the open one forward and switch
/// it there.
///
/// Creating the window is split out and, on Windows, moved to its own thread:
/// `WebviewWindowBuilder::build` deadlocks when it runs on the thread that
/// dispatches the WebView2 message (`tauri`'s own "Known issues" note on that
/// builder). Both callers here are exactly that thread — `settings_window_open`
/// is a synchronous command, and the tray/menu handlers run inside the event
/// loop — so the window used to appear empty and never paint, with the main
/// thread stuck in the WebView2 wait. Everything in the "already open" branch
/// is a message to an existing window, which is safe from any thread.
pub fn open(app: &AppHandle, tab: Option<&str>) -> Result<(), String> {
    let tab = tab.filter(|tab| TABS.contains(tab));

    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.unminimize();
        window.show().map_err(|error| error.to_string())?;
        window.set_focus().map_err(|error| error.to_string())?;
        if let Some(tab) = tab {
            let _ = window.eval(format!(
                "window.dispatchEvent(new CustomEvent('mizar:settings-tab', {{ detail: '{tab}' }}))"
            ));
        }
        return Ok(());
    }

    let base = PAGE_URL.get().ok_or("the kernel page is not up yet")?;
    let mut url = format!("{base}&window=settings");
    if let Some(tab) = tab {
        url.push_str("&tab=");
        url.push_str(tab);
    }

    #[cfg(windows)]
    {
        // The URL is built here (so "not up yet" still fails the command), but
        // the build has to leave this thread before it touches WebView2.
        let app = app.clone();
        std::thread::Builder::new()
            .name("settings-window".to_string())
            .spawn(move || {
                // A second click while the first thread is still building would
                // otherwise fail with "window already exists"; the first one is
                // what the person wanted either way.
                if app.get_webview_window(LABEL).is_some() {
                    return;
                }
                if let Err(error) = build_window(&app, &url) {
                    crate::startup::note(&format!("settings: {error}"));
                }
            })
            .map_err(|error| error.to_string())?;
        Ok(())
    }

    #[cfg(not(windows))]
    {
        build_window(app, &url)
    }
}

/// The actual creation, on whatever thread `open` chose for this platform.
fn build_window(app: &AppHandle, url: &str) -> Result<(), String> {
    let parsed: tauri::Url = url.parse().map_err(|error| format!("{error}"))?;

    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(parsed))
        .title("设置")
        .inner_size(720.0, 640.0)
        .min_inner_size(640.0, 480.0)
        .resizable(true);

    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        // Same gaps as the main window's lights. This window's previous
        // (14, 10) put them against the top edge.
        .traffic_light_position(tauri::LogicalPosition::new(21.4, 23.6));

    builder.build().map_err(|error| error.to_string())?;
    Ok(())
}
