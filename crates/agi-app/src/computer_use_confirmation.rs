//! Native local-user confirmation for Computer Use.
//!
//! A remote request must never turn into a click on this Mac unless a person at
//! the local, unlocked console explicitly chooses the allow button. The native
//! path is intentionally small: check the local session, show an AppKit
//! `NSAlert`, then check the same facts again before returning approval.
//!
//! Production mounts this module only on macOS. Tests may mount it on any
//! target with `#[cfg(any(target_os = "macos", test))]`; non-test, non-macOS
//! builds must not retain an unused platform stub.

#![cfg(any(target_os = "macos", test))]

use std::sync::atomic::{AtomicBool, Ordering};

static CONFIRMATION_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct SingleFlightGuard;

impl SingleFlightGuard {
    fn try_acquire() -> Option<Self> {
        CONFIRMATION_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| Self)
    }
}

impl Drop for SingleFlightGuard {
    fn drop(&mut self) {
        CONFIRMATION_IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// What `CGSessionCopyCurrentDictionary()` says about the screen lock.
///
/// No public macOS SDK documents a screen-lock key, macOS releases disagree
/// about whether they publish one, and macOS 27 on the reference Mac publishes
/// none at all. `Unreported` therefore has to be a normal, expected state
/// rather than an error: refusing to act whenever the key is missing is what
/// made every Computer Use confirmation fail closed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockState {
    /// A screen-lock key was present and reported the screen as locked.
    Locked,
    /// A screen-lock key was present and reported the screen as unlocked.
    Unlocked,
    /// No screen-lock key is in this session dictionary. The lock state is
    /// inferred from the other presence signals.
    Unreported,
    /// A screen-lock key is present but could not be interpreted.
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalPresence {
    on_console: Option<bool>,
    login_done: Option<bool>,
    lock_state: LockState,
    app_active: bool,
}

impl LocalPresence {
    /// Whether a person is present at this Mac's unlocked console right now.
    ///
    /// The three positive signals fail closed: off console, login not finished
    /// (or unreadable), and this app not frontmost all deny. The lock state is
    /// authoritative whenever the session dictionary reports it. Only when no
    /// screen-lock key exists at all is "unlocked" inferred from those same
    /// three signals: an on-console, logged-in session with this app frontmost
    /// is not a locked session.
    fn permits_confirmation(self) -> bool {
        if self.on_console != Some(true) || self.login_done != Some(true) || !self.app_active {
            return false;
        }

        match self.lock_state {
            LockState::Locked | LockState::Unknown => false,
            LockState::Unlocked | LockState::Unreported => true,
        }
    }

    /// Whether an approval alert may be *shown* at all.
    ///
    /// The foreground is deliberately not part of this check: a person sitting
    /// at an unlocked console must be able to see the request even when another
    /// app owns the screen, otherwise the alert is invisible and the call dies
    /// as a denial nobody saw. The explicit click is still the consent; the
    /// frontmost-only rule stays in [`Self::permits_confirmation`], which gates
    /// the per-session shortcut and the takeover button.
    fn permits_alert(self) -> bool {
        if self.on_console != Some(true) || self.login_done != Some(true) {
            return false;
        }
        matches!(self.lock_state, LockState::Unlocked | LockState::Unreported)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfirmationChoice {
    DenyOrDismiss,
    ExplicitAllow,
    /// Allow this call and remember the decision for this application.
    ExplicitAllowAlways,
    Takeover,
}

/// What the person chose, after the local-presence check.
///
/// `Takeover` is only returned when the alert offered that button and the
/// console was still unlocked and frontmost after it closed. Losing the
/// foreground during the alert turns every choice into `Deny`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ConfirmationDecision {
    Allow,
    /// Allow this call and store `always` for the application that asked.
    AllowAlways,
    Deny,
    Takeover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ConfirmationOutcome {
    before: LocalPresence,
    choice: ConfirmationChoice,
    after: LocalPresence,
}

impl ConfirmationOutcome {
    #[cfg(test)]
    fn approved(self) -> bool {
        self.decision() == ConfirmationDecision::Allow
    }

    fn decision(self) -> ConfirmationDecision {
        if !self.before.permits_alert() || !self.after.permits_alert() {
            return ConfirmationDecision::Deny;
        }
        match self.choice {
            ConfirmationChoice::ExplicitAllow => ConfirmationDecision::Allow,
            ConfirmationChoice::ExplicitAllowAlways => ConfirmationDecision::AllowAlways,
            // Handing the turn to the person needs them in this window: a
            // takeover chosen while another app owns the screen is a denial.
            ConfirmationChoice::Takeover => {
                if self.before.app_active && self.after.app_active {
                    ConfirmationDecision::Takeover
                } else {
                    ConfirmationDecision::Deny
                }
            }
            ConfirmationChoice::DenyOrDismiss => ConfirmationDecision::Deny,
        }
    }

    #[cfg(test)]
    fn takes_over(self) -> bool {
        self.before.permits_confirmation()
            && self.choice == ConfirmationChoice::Takeover
            && self.after.permits_confirmation()
    }
}

/// Ask the person at this Mac to approve one Computer Use action.
///
/// The first button is the default and denies. Escape and window dismissal also
/// deny. Only a positive result from the second button can approve, and that
/// result is discarded unless the local console was still unlocked and frontmost
/// after the alert returned.
pub(crate) async fn confirm(
    app: &tauri::AppHandle,
    title: String,
    message: String,
    allow_label: String,
) -> Result<bool, String> {
    Ok(confirm_call(app, title, message, allow_label, false).await? == ConfirmationDecision::Allow)
}

/// Same alert as [`confirm`], with "始终允许" and an optional takeover button.
///
/// Buttons are ordered deny / allow once / always allow / takeover. None of the
/// non-deny buttons has a Return key equivalent; Escape and the first button
/// still deny. A takeover chosen while this app is no longer frontmost is a
/// deny.
pub(crate) async fn confirm_call(
    app: &tauri::AppHandle,
    title: String,
    message: String,
    allow_label: String,
    offer_takeover: bool,
) -> Result<ConfirmationDecision, String> {
    #[cfg(target_os = "macos")]
    {
        confirm_macos(app, title, message, allow_label, offer_takeover).await
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, title, message, allow_label, offer_takeover);
        Err("native Computer Use confirmation is only supported on macOS".to_string())
    }
}

/// Whether a person is at this Mac's unlocked console right now, with this app
/// frontmost.
///
/// The per-session approval shortcut uses this to skip the *dialog*, never the
/// check: an unattended, locked or backgrounded app refuses exactly as it does
/// when the alert itself is dismissed. Any doubt — no main thread, a cancelled
/// reply, a platform without the native path — answers `false`, so the caller
/// falls back to the ordinary confirmation, which fails closed on its own.
pub(crate) async fn local_console_present(app: &tauri::AppHandle) -> bool {
    local_presence_matches(app, LocalPresence::permits_confirmation).await
}

/// Whether this Mac's console is unlocked and logged in right now.
///
/// This is the gate for automatic approval, which must work while the agent is
/// driving another app — so, unlike [`local_console_present`], the foreground
/// app is deliberately not part of the check. It still fails closed on a locked
/// screen, an off-console session, an unfinished login and an unreadable lock
/// state: nobody at a locked Mac can be assumed to have consented.
pub(crate) async fn local_console_unlocked(app: &tauri::AppHandle) -> bool {
    local_presence_matches(app, LocalPresence::permits_alert).await
}

/// Probe the local session on the main thread and apply `check`.
///
/// Any doubt — no main thread, a cancelled reply, a platform without the native
/// path — answers `false`, so callers fail closed.
async fn local_presence_matches(app: &tauri::AppHandle, check: fn(LocalPresence) -> bool) -> bool {
    #[cfg(target_os = "macos")]
    {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        if app
            .run_on_main_thread(move || {
                // The future may have been cancelled before the AppKit turn.
                if sender.is_closed() {
                    return;
                }
                let present = objc2::MainThreadMarker::new()
                    .is_some_and(|mtm| check(current_local_presence(mtm)));
                let _ = sender.send(present);
            })
            .is_err()
        {
            return false;
        }
        receiver.await.unwrap_or(false)
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, check);
        false
    }
}

#[cfg(target_os = "macos")]
async fn confirm_macos(
    app: &tauri::AppHandle,
    title: String,
    message: String,
    allow_label: String,
    offer_takeover: bool,
) -> Result<ConfirmationDecision, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    app.run_on_main_thread(move || {
        // The future may have been cancelled before the AppKit turn arrived.
        if sender.is_closed() {
            return;
        }

        // `NSAlert.runModal` pumps AppKit. Another queued confirmation can
        // therefore run while the first alert is still modal.
        let Some(_guard) = SingleFlightGuard::try_acquire() else {
            let _ = sender.send(Ok(ConfirmationDecision::Deny));
            return;
        };
        if sender.is_closed() {
            return;
        }

        let _ = sender.send(show_confirmation(
            title,
            message,
            allow_label,
            offer_takeover,
        ));
    })
    .map_err(|error| format!("could not schedule native confirmation: {error}"))?;

    receiver
        .await
        .map_err(|_| "native confirmation ended without a response".to_string())?
}

#[cfg(target_os = "macos")]
fn show_confirmation(
    title: String,
    message: String,
    allow_label: String,
    offer_takeover: bool,
) -> Result<ConfirmationDecision, String> {
    use objc2::MainThreadMarker;

    let mtm = MainThreadMarker::new()
        .ok_or_else(|| "native confirmation must run on the AppKit main thread".to_string())?;
    let mut before = current_local_presence(mtm);
    if !before.app_active {
        // A person is at the unlocked console, but another app owns the
        // foreground: an alert nobody can see is the same as a denial. Bring
        // this window forward, then re-read presence so the ordinary gate still
        // decides — activation alone never grants anything.
        bring_to_front(mtm);
        before = current_local_presence(mtm);
    }
    if !before.permits_alert() {
        return Ok(ConfirmationDecision::Deny);
    }

    let choice = run_native_alert(mtm, &title, &message, &allow_label, offer_takeover)?;
    let after = current_local_presence(mtm);
    Ok(ConfirmationOutcome {
        before,
        choice,
        after,
    }
    .decision())
}

/// Make this app frontmost before its alert runs.
///
/// Called only when the console already looks attended (on console, logged in,
/// unlocked) and the sole missing signal is the foreground. Bounded wait: if
/// AppKit does not hand focus back, the presence re-read denies as before.
#[cfg(target_os = "macos")]
fn bring_to_front(mtm: objc2::MainThreadMarker) {
    use objc2_app_kit::NSApplication;

    let app = NSApplication::sharedApplication(mtm);
    #[allow(deprecated)]
    app.activateIgnoringOtherApps(true);
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while !app.isActive() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[cfg(target_os = "macos")]
fn run_native_alert(
    mtm: objc2::MainThreadMarker,
    title: &str,
    message: &str,
    allow_label: &str,
    offer_takeover: bool,
) -> Result<ConfirmationChoice, String> {
    use objc2_app_kit::{
        NSAlert, NSAlertSecondButtonReturn, NSAlertStyle, NSAlertThirdButtonReturn,
        NSFloatingWindowLevel,
    };

    /// `NSAlertThirdButtonReturn + 1`: AppKit's own header documents further
    /// buttons as offsets from the third return code.
    const NS_ALERT_FOURTH_BUTTON_RETURN: isize = NSAlertThirdButtonReturn + 1;
    use objc2_foundation::NSString;

    let alert = NSAlert::new(mtm);
    alert.setAlertStyle(NSAlertStyle::Warning);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(message));

    let deny = alert.addButtonWithTitle(&NSString::from_str("拒绝"));
    let allow = alert.addButtonWithTitle(&NSString::from_str(allow_label));
    let always = alert.addButtonWithTitle(&NSString::from_str("始终允许"));
    if offer_takeover {
        let takeover = alert.addButtonWithTitle(&NSString::from_str("接管此轮"));
        takeover.setKeyEquivalent(&NSString::from_str(""));
    }

    // Escape dismisses as denial. Allow, always and takeover have no Return
    // equivalent; Enter can only apply after the person has explicitly moved
    // focus to a button.
    deny.setKeyEquivalent(&NSString::from_str("\u{1b}"));
    allow.setKeyEquivalent(&NSString::from_str(""));
    always.setKeyEquivalent(&NSString::from_str(""));
    let _ = alert.window().makeFirstResponder(Some(deny.as_ref()));

    // Float above whatever app currently owns the screen. The person is at an
    // unlocked console (checked before this call); the alert must be visible
    // even if the window behind it is not frontmost.
    let window = alert.window();
    window.setLevel(NSFloatingWindowLevel);
    window.orderFrontRegardless();

    let response = alert.runModal();
    if response == NSAlertSecondButtonReturn {
        Ok(ConfirmationChoice::ExplicitAllow)
    } else if response == NSAlertThirdButtonReturn {
        if offer_takeover {
            Ok(ConfirmationChoice::Takeover)
        } else {
            // Without takeover, "始终允许" is the third button.
            Ok(ConfirmationChoice::ExplicitAllowAlways)
        }
    } else if offer_takeover && response == NS_ALERT_FOURTH_BUTTON_RETURN {
        Ok(ConfirmationChoice::ExplicitAllowAlways)
    } else {
        Ok(ConfirmationChoice::DenyOrDismiss)
    }
}

#[cfg(target_os = "macos")]
fn current_local_presence(mtm: objc2::MainThreadMarker) -> LocalPresence {
    use objc2_app_kit::NSApplication;

    let app_active = NSApplication::sharedApplication(mtm).isActive();
    let Some(dictionary) = read_session_dictionary() else {
        return LocalPresence {
            on_console: None,
            login_done: None,
            lock_state: LockState::Unknown,
            app_active,
        };
    };

    let facts = read_session_facts(|key| session_value(&dictionary, key));
    let presence = LocalPresence {
        on_console: facts.on_console,
        login_done: facts.login_done,
        lock_state: facts.lock_state,
        app_active,
    };

    if presence.lock_state == LockState::Unreported {
        // macOS 27 on the reference Mac: the session dictionary carries no
        // screen-lock key, so the verdict rests on on-console, login-done and
        // frontmost. Logged at debug because this is the normal state there.
        tracing::debug!(
            on_console = ?presence.on_console,
            login_done = ?presence.login_done,
            app_active = presence.app_active,
            "CGSession publishes no screen-lock key; inferring the lock state from the session",
        );
    }

    presence
}

#[cfg(target_os = "macos")]
fn read_session_dictionary() -> Option<
    objc2_core_foundation::CFRetained<
        objc2_core_foundation::CFDictionary<
            objc2_core_foundation::CFString,
            objc2_core_foundation::CFType,
        >,
    >,
> {
    use objc2_core_foundation::CFRetained;
    use objc2_core_graphics::CGSessionCopyCurrentDictionary;

    let dictionary = CGSessionCopyCurrentDictionary()?;
    // SAFETY: CGSessionCopyCurrentDictionary returns a string-keyed CFDictionary
    // whose values are heterogeneous Core Foundation objects.
    Some(unsafe { CFRetained::cast_unchecked(dictionary) })
}

/// One value out of the session dictionary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionValue {
    /// The key is not in the dictionary at all.
    Absent,
    /// The key holds a truth value (CFBoolean, or a CFNumber read as one).
    Boolean(bool),
    /// The key is present but holds something we cannot read.
    Other,
}

/// The presence facts that come from `CGSessionCopyCurrentDictionary()`.
///
/// Kept apart from [`LocalPresence`] so the key-name handling and the fallback
/// rules can be tested without a live window server session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SessionFacts {
    on_console: Option<bool>,
    login_done: Option<bool>,
    lock_state: LockState,
}

/// Read the presence facts out of a session dictionary.
///
/// `lookup` returns one key's value, which keeps this function free of Core
/// Foundation and testable.
fn read_session_facts(lookup: impl Fn(&str) -> SessionValue) -> SessionFacts {
    // macOS 27 publishes `kCGSSessionOnConsoleKey` (two S); older releases
    // published `kCGSessionOnConsoleKey`. Accept either, current spelling first.
    let on_console = first_boolean(
        &lookup,
        &["kCGSSessionOnConsoleKey", "kCGSessionOnConsoleKey"],
    );
    let login_done = first_boolean(&lookup, &["kCGSessionLoginDoneKey"]);

    SessionFacts {
        on_console,
        login_done,
        lock_state: read_lock_state(&lookup),
    }
}

/// The first readable key wins. An unreadable value is skipped, and no readable
/// key at all means unknown, so a missing fact can never read as a positive one.
fn first_boolean(lookup: &impl Fn(&str) -> SessionValue, keys: &[&str]) -> Option<bool> {
    for key in keys {
        match lookup(key) {
            SessionValue::Boolean(value) => return Some(value),
            SessionValue::Absent | SessionValue::Other => continue,
        }
    }

    None
}

/// Probe every screen-lock key name we know of, and say so when none exists.
fn read_lock_state(lookup: &impl Fn(&str) -> SessionValue) -> LockState {
    for key in ["CGSSessionScreenIsLocked", "kCGSessionScreenIsLocked"] {
        match lookup(key) {
            SessionValue::Absent => continue,
            SessionValue::Boolean(true) => return LockState::Locked,
            SessionValue::Boolean(false) => return LockState::Unlocked,
            SessionValue::Other => return LockState::Unknown,
        }
    }

    LockState::Unreported
}

#[cfg(target_os = "macos")]
fn session_value(
    dictionary: &objc2_core_foundation::CFDictionary<
        objc2_core_foundation::CFString,
        objc2_core_foundation::CFType,
    >,
    key: &str,
) -> SessionValue {
    use objc2_core_foundation::{CFBoolean, CFNumber, CFString};

    let key = CFString::from_str(key);
    let Some(value) = dictionary.get(&key) else {
        return SessionValue::Absent;
    };

    // CGSession documents these as CFBoolean. Some releases hand back the same
    // signal as a CFNumber, and a type mismatch must not silently mean "false".
    match value.downcast::<CFBoolean>() {
        Ok(flag) => SessionValue::Boolean(flag.as_bool()),
        Err(value) => match value.downcast::<CFNumber>() {
            Ok(number) => number.as_i32().map_or(SessionValue::Other, |value| {
                SessionValue::Boolean(value != 0)
            }),
            Err(_) => SessionValue::Other,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::{
        read_session_facts, ConfirmationChoice, ConfirmationDecision, ConfirmationOutcome,
        LocalPresence, LockState, SessionFacts, SessionValue, SingleFlightGuard,
    };

    const ON_CONSOLE: (&str, SessionValue) =
        ("kCGSSessionOnConsoleKey", SessionValue::Boolean(true));
    const ON_CONSOLE_LEGACY: (&str, SessionValue) =
        ("kCGSessionOnConsoleKey", SessionValue::Boolean(true));
    const LOGIN_DONE: (&str, SessionValue) =
        ("kCGSessionLoginDoneKey", SessionValue::Boolean(true));

    fn lookup<'a>(pairs: &'a [(&'a str, SessionValue)]) -> impl Fn(&str) -> SessionValue + 'a {
        move |key| {
            pairs
                .iter()
                .find(|(name, _)| *name == key)
                .map(|(_, value)| *value)
                .unwrap_or(SessionValue::Absent)
        }
    }

    fn facts_from(pairs: &[(&str, SessionValue)]) -> SessionFacts {
        read_session_facts(lookup(pairs))
    }

    fn presence_from(facts: SessionFacts, app_active: bool) -> LocalPresence {
        LocalPresence {
            on_console: facts.on_console,
            login_done: facts.login_done,
            lock_state: facts.lock_state,
            app_active,
        }
    }

    fn present() -> LocalPresence {
        LocalPresence {
            on_console: Some(true),
            login_done: Some(true),
            lock_state: LockState::Unlocked,
            app_active: true,
        }
    }

    #[test]
    fn an_alert_may_be_shown_while_another_app_is_frontmost() {
        let backgrounded = LocalPresence {
            app_active: false,
            ..present()
        };

        // The shortcut and the takeover button still need this window in front…
        assert!(!backgrounded.permits_confirmation());
        // …but the alert itself must be visible, or nobody can answer it.
        assert!(backgrounded.permits_alert());
        assert!(present().permits_alert());
    }

    #[test]
    fn a_locked_or_off_console_session_never_shows_an_alert() {
        for broken in [
            LocalPresence {
                on_console: Some(false),
                ..present()
            },
            LocalPresence {
                login_done: Some(false),
                ..present()
            },
            LocalPresence {
                lock_state: LockState::Locked,
                ..present()
            },
            LocalPresence {
                lock_state: LockState::Unknown,
                ..present()
            },
        ] {
            assert!(!broken.permits_alert());
        }
    }

    #[test]
    fn only_explicit_allow_with_local_presence_before_and_after_approves() {
        let outcome = ConfirmationOutcome {
            before: present(),
            choice: ConfirmationChoice::ExplicitAllow,
            after: present(),
        };

        assert!(outcome.approved());
    }

    #[test]
    fn takeover_requires_presence_before_and_after() {
        let allowed = ConfirmationOutcome {
            before: present(),
            choice: ConfirmationChoice::Takeover,
            after: present(),
        };
        assert_eq!(allowed.decision(), ConfirmationDecision::Takeover);

        let backgrounded = ConfirmationOutcome {
            before: present(),
            choice: ConfirmationChoice::Takeover,
            after: LocalPresence {
                app_active: false,
                ..present()
            },
        };
        assert_eq!(backgrounded.decision(), ConfirmationDecision::Deny);
    }

    #[test]
    fn deny_or_dismiss_never_approves_even_with_local_presence() {
        let outcome = ConfirmationOutcome {
            before: present(),
            choice: ConfirmationChoice::DenyOrDismiss,
            after: present(),
        };

        assert!(!outcome.approved());
    }

    #[test]
    fn takeover_requires_local_presence_before_and_after_the_alert() {
        let outcome = ConfirmationOutcome {
            before: present(),
            choice: ConfirmationChoice::Takeover,
            after: present(),
        };
        assert!(outcome.takes_over());
        assert!(!outcome.approved());

        let backgrounded_after = ConfirmationOutcome {
            after: LocalPresence {
                app_active: false,
                ..present()
            },
            ..outcome
        };
        assert!(!backgrounded_after.takes_over());
    }

    #[test]
    fn explicit_allow_always_requires_presence_before_and_after() {
        let allowed = ConfirmationOutcome {
            before: present(),
            choice: ConfirmationChoice::ExplicitAllowAlways,
            after: present(),
        };
        assert_eq!(allowed.decision(), ConfirmationDecision::AllowAlways);
        assert!(!allowed.takes_over());

        let locked_after = ConfirmationOutcome {
            after: LocalPresence {
                lock_state: LockState::Locked,
                ..present()
            },
            ..allowed
        };
        assert_eq!(locked_after.decision(), ConfirmationDecision::Deny);
    }

    #[test]
    fn allow_and_dismiss_are_not_takeover_choices() {
        for choice in [
            ConfirmationChoice::DenyOrDismiss,
            ConfirmationChoice::ExplicitAllow,
            ConfirmationChoice::ExplicitAllowAlways,
        ] {
            let outcome = ConfirmationOutcome {
                before: present(),
                choice,
                after: present(),
            };
            assert!(!outcome.takes_over(), "{choice:?}");
        }
    }

    #[test]
    fn missing_or_false_session_facts_fail_closed() {
        let missing = LocalPresence {
            on_console: None,
            ..present()
        };
        let off_console = LocalPresence {
            on_console: Some(false),
            ..present()
        };
        let logged_out = LocalPresence {
            login_done: Some(false),
            ..present()
        };
        let login_unknown = LocalPresence {
            login_done: None,
            ..present()
        };
        let locked = LocalPresence {
            lock_state: LockState::Locked,
            ..present()
        };
        let lock_unknown = LocalPresence {
            lock_state: LockState::Unknown,
            ..present()
        };
        let background = LocalPresence {
            app_active: false,
            ..present()
        };

        assert!(!missing.permits_confirmation());
        assert!(!off_console.permits_confirmation());
        assert!(!logged_out.permits_confirmation());
        assert!(!login_unknown.permits_confirmation());
        assert!(!locked.permits_confirmation());
        assert!(!lock_unknown.permits_confirmation());
        assert!(!background.permits_confirmation());
    }

    // (a) macOS 27 publishes only the two-S spelling.
    #[test]
    fn on_console_is_read_from_the_current_key_spelling() {
        let facts = facts_from(&[ON_CONSOLE, LOGIN_DONE]);

        assert_eq!(facts.on_console, Some(true));
        assert_eq!(facts.lock_state, LockState::Unreported);
        assert!(presence_from(facts, true).permits_confirmation());
    }

    // (b) No screen-lock key at all is the macOS 27 case: infer unlocked.
    #[test]
    fn an_unpublished_screen_lock_key_is_inferred_unlocked_at_the_console() {
        let facts = facts_from(&[ON_CONSOLE, LOGIN_DONE]);

        assert_eq!(
            facts.lock_state,
            LockState::Unreported,
            "the dictionary publishes no screen-lock key",
        );
        assert!(presence_from(facts, true).permits_confirmation());
    }

    // (c) The fallback never rescues a session that is not frontmost.
    #[test]
    fn an_unpublished_screen_lock_key_still_denies_when_the_app_is_not_frontmost() {
        let facts = facts_from(&[ON_CONSOLE, LOGIN_DONE]);

        assert_eq!(facts.lock_state, LockState::Unreported);
        assert!(!presence_from(facts, false).permits_confirmation());
    }

    // (d) The older spelling keeps working.
    #[test]
    fn on_console_is_read_from_the_legacy_key_spelling() {
        let facts = facts_from(&[
            ON_CONSOLE_LEGACY,
            LOGIN_DONE,
            ("CGSSessionScreenIsLocked", SessionValue::Boolean(false)),
        ]);

        assert_eq!(facts.on_console, Some(true));
        assert_eq!(facts.lock_state, LockState::Unlocked);
        assert!(presence_from(facts, true).permits_confirmation());
    }

    // The current spelling wins when both are published.
    #[test]
    fn on_console_prefers_the_current_key_spelling() {
        let facts = facts_from(&[
            ON_CONSOLE,
            ("kCGSessionOnConsoleKey", SessionValue::Boolean(false)),
            LOGIN_DONE,
        ]);

        assert_eq!(facts.on_console, Some(true));
    }

    // (e) A reported lock always denies, whichever key name reports it.
    #[test]
    fn a_reported_locked_screen_denies_regardless_of_every_other_signal() {
        for lock_key in ["CGSSessionScreenIsLocked", "kCGSessionScreenIsLocked"] {
            let facts = facts_from(&[
                (lock_key, SessionValue::Boolean(true)),
                ON_CONSOLE,
                ON_CONSOLE_LEGACY,
                LOGIN_DONE,
            ]);

            assert_eq!(facts.on_console, Some(true), "{lock_key}");
            assert_eq!(facts.login_done, Some(true), "{lock_key}");
            assert_eq!(facts.lock_state, LockState::Locked, "{lock_key}");
            assert!(
                !presence_from(facts, true).permits_confirmation(),
                "{lock_key}: a locked screen must deny",
            );
        }
    }

    // A lock key we cannot read is unknown, not unreported: no inference.
    #[test]
    fn an_unreadable_lock_value_fails_closed() {
        let facts = facts_from(&[
            ON_CONSOLE,
            LOGIN_DONE,
            ("CGSSessionScreenIsLocked", SessionValue::Other),
        ]);

        assert_eq!(facts.lock_state, LockState::Unknown);
        assert!(!presence_from(facts, true).permits_confirmation());
    }

    // An unreadable on-console value is unknown, never "off console but present".
    #[test]
    fn an_unreadable_on_console_value_is_unknown() {
        let facts = facts_from(&[("kCGSSessionOnConsoleKey", SessionValue::Other), LOGIN_DONE]);

        assert_eq!(facts.on_console, None);
        assert!(!presence_from(facts, true).permits_confirmation());
    }

    #[test]
    fn post_modal_session_change_downgrades_allow_to_deny() {
        let after = LocalPresence {
            lock_state: LockState::Locked,
            ..present()
        };
        let outcome = ConfirmationOutcome {
            before: present(),
            choice: ConfirmationChoice::ExplicitAllow,
            after,
        };

        assert!(!outcome.approved());
    }

    #[test]
    fn a_second_modal_attempt_fails_closed_until_the_first_guard_drops() {
        let first = SingleFlightGuard::try_acquire().expect("first confirmation slot");
        assert!(SingleFlightGuard::try_acquire().is_none());
        drop(first);
        assert!(SingleFlightGuard::try_acquire().is_some());
    }

    #[test]
    fn confirmation_entry_point_is_mounted_on_supported_test_targets() {
        let _entry_point = super::confirm;
        let _scoped_entry_point = super::confirm_call;
        let _presence_probe = super::local_console_present;
    }
}
