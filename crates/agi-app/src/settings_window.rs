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
pub fn open(app: &AppHandle, tab: Option<&str>) -> Result<(), String> {
    let tab = tab.filter(|tab| TABS.contains(tab));

    if let Some(window) = app.get_webview_window(LABEL) {
        let _ = window.unminimize();
        window.show().map_err(|error| error.to_string())?;
        window.set_focus().map_err(|error| error.to_string())?;
        if let Some(tab) = tab {
            let _ = window.eval(&format!(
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
