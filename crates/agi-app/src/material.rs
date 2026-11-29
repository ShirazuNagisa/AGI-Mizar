//! Which system material the main window's sidebar shows through.
//!
//! The page cannot ask the window what it got, so the shell decides once and
//! says so in the page's URL (`&material=`): the sidebar is transparent only
//! when something is behind it.

/// The material the main window is built with on this machine.
pub fn main_window_material() -> &'static str {
    #[cfg(target_os = "macos")]
    {
        "vibrancy"
    }
    #[cfg(windows)]
    {
        if windows_supports_mica() {
            "mica"
        } else {
            "none"
        }
    }
    #[cfg(all(not(target_os = "macos"), not(windows)))]
    {
        "none"
    }
}

/// Mica exists from Windows 11 (build 22000). Returning `false` here is the one
/// switch that turns the Windows material off if it misbehaves on a device.
#[cfg(windows)]
fn windows_supports_mica() -> bool {
    use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber"))
        .ok()
        .and_then(|build| build.trim().parse::<u32>().ok())
        .is_some_and(|build| build >= 22000)
}
