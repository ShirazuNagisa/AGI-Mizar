#![cfg(target_os = "macos")]

//! DSH-managed Computer Use enrollment for the desktop window.
//!
//! The kernel page owns the settings UI, but only this process can prove which
//! webview is asking and can hold the broker subscription that answers approval
//! prompts. The module therefore keeps two pieces of process-local state:
//!
//! - the exact loopback origin attached by [`attach_kernel`](crate::attach_kernel),
//!   without the launch token;
//! - the one active enrollment this app started, so disable and exit revoke the
//!   broker before touching the DSH profile.
//!
//! Since the toolbox switch is the whole configuration surface, this module also
//! registers the shell's three lifecycle hooks with [`agi_core::Core`]:
//!
//! - `setup` performs diagnosis, asks macOS for the two grants, starts the
//!   broker, and writes the managed entry into the default DSH profile;
//! - `teardown` cancels the approval subscription, stops the broker, and removes
//!   the managed entry from every profile that still has one;
//! - `confirm` is the single native confirmation, shown by the kernel command
//!   only on the first enable.
//!
//! Approvals are per application. `computer_use_app_approvals` is the durable
//! map (`bundle id → "always" | "never"`): `always` skips the dialog for that
//! app, `never` refuses it without asking. Without an entry, the first call of a
//! `(session, app)` pair shows the dialog and later calls of that pair resume
//! the in-memory grant for the rest of this broker run. The memory-only grants
//! are cleared when a broker starts or stops; the local-presence gate (unlocked
//! console, app frontmost for the in-memory shortcut) still runs before every
//! automatic approval, and the broker's own approval and audit path is the only
//! way a call is ever released.
//!
//! The first-use rule is unconditional: a yes is always remembered for the rest
//! of the broker run, whether or not the legacy `computer_use_session_approval`
//! switch is on (that switch now only clears the grants when turned off). The
//! `computer_use_ask_each_call` preference outranks the in-memory grant and asks
//! on every call; with it off — the default — each app asks once per session
//! rather than every call silently allowing. A locked screen or a session
//! nobody is logged into still answers Deny without showing anything.
//!
//! Startup reconciliation runs the same setup without the confirmation, so a
//! machine that was left switched on is usable again after a restart.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};

use agi_computer_use::protocol::BridgeEventKind;
use agi_computer_use::{
    ApprovalView, ControlState, DshCallActivitySnapshot, DshCallIdentity, DshCallPhase,
};
use agi_core::computer_use::{ComputerUseHostStatus, StartOptions};
use agi_core::computer_use_enrollment::{
    current_dsh_enrollment_id, disable_all_dsh_computer_use, disable_dsh_computer_use,
    enable_dsh_computer_use, resolve_dsh_profile,
};
use agi_core::tools::{self, COMPUTER_USE};
use serde::Serialize;
use tauri::{AppHandle, WebviewWindow};
use tokio::sync::{watch, Mutex, OwnedMutexGuard};

const MAIN_WINDOW_LABEL: &str = "main";
const HUD_WINDOW_LABEL: &str = "computer-use-hud";

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseDshStatus {
    pub available: bool,
    pub profile: Option<String>,
    pub enrolled: bool,
    pub running: bool,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct KernelOrigin {
    scheme: String,
    host: String,
    port: u16,
}

impl KernelOrigin {
    fn parse(url: &tauri::Url) -> Result<Self, String> {
        if url.scheme() != "http"
            || url.host_str() != Some("127.0.0.1")
            || url.port().is_none()
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return Err("只接受本机内核的精确 loopback origin".to_string());
        }
        Ok(Self {
            scheme: url.scheme().to_string(),
            host: "127.0.0.1".to_string(),
            port: url.port().expect("checked above"),
        })
    }

    fn matches(&self, other: &Self) -> bool {
        self == other
    }

    fn display(&self) -> String {
        format!("{}://{}:{}", self.scheme, self.host, self.port)
    }
}

struct Attachment {
    origin: KernelOrigin,
    core: Arc<agi_core::Core>,
}

static ATTACHMENT: OnceLock<Attachment> = OnceLock::new();
static ACTIVE: OnceLock<Arc<Mutex<Option<ActiveEnrollment>>>> = OnceLock::new();
static OWNS_BROKER: AtomicBool = AtomicBool::new(false);

fn active() -> &'static Arc<Mutex<Option<ActiveEnrollment>>> {
    ACTIVE.get_or_init(|| Arc::new(Mutex::new(None)))
}

/// The broker client, session and application a native confirmation was about.
///
/// The triple is the unit the operator said yes to: a different DSH session, a
/// different enrollment, or a different application asks again. The bundle id
/// is optional because a call that names no application cannot be authorized
/// per app.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SessionKey {
    client_id: String,
    session_id: String,
    app_bundle_id: Option<String>,
}

impl SessionKey {
    fn new(client_id: &str, session_id: &str, app_bundle_id: Option<&str>) -> Self {
        Self {
            client_id: client_id.to_string(),
            session_id: session_id.to_string(),
            app_bundle_id: app_bundle_id.map(str::to_string),
        }
    }

    fn of(approval: &ApprovalView) -> Self {
        Self::new(
            &approval.client_id,
            &approval.session_id,
            approval.app_bundle_id.as_deref(),
        )
    }
}

/// The `(session, application)` pairs this broker run was already allowed to act
/// in.
///
/// Deliberately memory-only: it describes one running broker, so a restart, a
/// stopped broker, or the operator switching the setting off discards it. The
/// preference file records only *whether* the shortcut is wanted, never which
/// sessions were approved; the durable per-application `always` decision lives
/// in `computer_use_app_approvals` instead.
#[derive(Debug, Default)]
struct SessionApprovals {
    approved: HashSet<SessionKey>,
}

impl SessionApprovals {
    /// Forget every approval, restoring per-call confirmation immediately.
    fn clear(&mut self) {
        self.approved.clear();
    }

    /// Whether this call may skip the native confirmation for this
    /// `(session, application)` pair.
    ///
    /// The first use of an app always asks; this is how later calls learn the
    /// answer. Nothing durable is written for this, so the grant disappears with
    /// the broker run.
    fn skips_confirmation(&self, key: &SessionKey) -> bool {
        self.approved.contains(key)
    }

    /// Bank the operator's explicit yes. Returns whether it was recorded.
    fn remember(&mut self, key: SessionKey) -> bool {
        self.approved.insert(key)
    }
}

static SESSION_APPROVALS: OnceLock<StdMutex<SessionApprovals>> = OnceLock::new();

fn session_approvals() -> &'static StdMutex<SessionApprovals> {
    SESSION_APPROVALS.get_or_init(|| StdMutex::new(SessionApprovals::default()))
}

/// Run `f` with the process-local approval set. The critical sections here are
/// a hash lookup or an insert, so a plain mutex is enough and never held across
/// an await.
fn with_session_approvals<T>(f: impl FnOnce(&mut SessionApprovals) -> T) -> T {
    let mut guard = session_approvals()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    f(&mut guard)
}

/// Applications the approval task refuses before any preference is considered.
///
/// These are the desktop's own shell and security surfaces; driving them can
/// answer security prompts or dismiss alerts, so no `always` entry and no
/// operator dialog may release them. The broker keeps its own, wider deny list
/// on top of this; this one exists so such a request never even opens a dialog.
const HARD_DENIED_BUNDLES: &[&str] = &[
    "com.apple.securityagent",
    "com.apple.dock",
    "com.apple.controlcenter",
    "com.apple.windowmanager",
];

/// Whether `app_bundle_id` is the application itself or a hard-denied shell app.
fn is_hard_denied_app(app_bundle_id: Option<&str>, own_bundle_id: &str) -> bool {
    let Some(bundle_id) = app_bundle_id else {
        return false;
    };
    let bundle_id = bundle_id.trim().to_ascii_lowercase();
    if bundle_id.is_empty() {
        return false;
    }
    let own = own_bundle_id.trim().to_ascii_lowercase();
    if !own.is_empty() && bundle_id == own {
        return true;
    }
    HARD_DENIED_BUNDLES
        .iter()
        .any(|denied| bundle_id == *denied || bundle_id.starts_with(&format!("{denied}.")))
}

/// How one approval request is answered before the broker is told anything.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ApprovalRoute {
    /// Answer the broker with Allow without showing any window.
    AllowSilently,
    /// Answer the broker with Deny without showing any window.
    DenySilently,
    /// Show the ordinary native confirmation (window or floating alert).
    Confirm,
}

/// Pick the route for one request.
///
/// Priority, highest first:
///
/// 1. a locked, off-console or unreadable login state always denies;
/// 2. the app itself and the hard-denied shell apps always deny, even when an
///    `always` entry names them;
/// 3. an explicit `never` entry denies;
/// 4. an explicit `always` entry allows;
/// 5. `ask_each_call` confirms;
/// 6. otherwise the first call of this `(session, application)` pair confirms,
///    and later calls resume the granted approval;
/// 7. `start_audio_recording` short-circuits rules 3-6 and always confirms:
///    audio capture is a separate consent that no app grant may skip.
///
/// A request that names no application cannot be authorized per app, so it is
/// allowed once the console is attended; every tool that reaches this task
/// normally carries a bundle id.
fn approval_route(
    tool_name: &str,
    ask_each_call: bool,
    console_unlocked: bool,
    app_bundle_id: Option<&str>,
    app_approvals: &std::collections::BTreeMap<String, String>,
    own_bundle_id: &str,
    session_already_approved: bool,
) -> ApprovalRoute {
    if !console_unlocked {
        return ApprovalRoute::DenySilently;
    }
    if is_hard_denied_app(app_bundle_id, own_bundle_id) {
        return ApprovalRoute::DenySilently;
    }
    // Audio recording has its own consent, matching Codex: no per-app `always`
    // entry and no session grant can pre-authorize a microphone/system-audio
    // capture. Stopping is exempt at the tool gate and never reaches here.
    if tool_name == agi_computer_use::tools::TOOL_START_AUDIO_RECORDING {
        return ApprovalRoute::Confirm;
    }
    let Some(bundle_id) = app_bundle_id else {
        return ApprovalRoute::AllowSilently;
    };
    match app_approvals.get(bundle_id).map(String::as_str) {
        Some("never") => return ApprovalRoute::DenySilently,
        Some("always") => return ApprovalRoute::AllowSilently,
        _ => {}
    }
    if ask_each_call {
        return ApprovalRoute::Confirm;
    }
    if session_already_approved {
        ApprovalRoute::AllowSilently
    } else {
        ApprovalRoute::Confirm
    }
}

/// Register the exact kernel origin. The full URL is deliberately discarded so
/// the launch token never enters long-lived state.
pub(crate) fn attach_kernel(url: &tauri::Url, core: &Arc<agi_core::Core>) -> Result<(), String> {
    let origin = KernelOrigin::parse(url)?;
    ATTACHMENT
        .set(Attachment {
            origin,
            core: Arc::clone(core),
        })
        .map_err(|_| "内核 origin 已注册；拒绝第二次绑定".to_string())
}

fn attachment() -> Result<&'static Attachment, String> {
    ATTACHMENT
        .get()
        .ok_or_else(|| "内核尚未注册，Computer Use 控制保持关闭".to_string())
}

fn verify_webview(webview: &WebviewWindow) -> Result<&'static Attachment, String> {
    if webview.label() != MAIN_WINDOW_LABEL {
        return Err("只允许主窗口调用 DSH Computer Use 控制".to_string());
    }
    let current = webview
        .url()
        .map_err(|_| "无法读取主窗口当前页面，控制保持关闭".to_string())?;
    if current.path() != "/" {
        return Err("只允许内核主页面调用 DSH Computer Use 控制".to_string());
    }
    let current_origin = KernelOrigin::parse(&current)?;
    let attachment = attachment()?;
    if !attachment.origin.matches(&current_origin) {
        return Err("主窗口已离开当前内核 origin，控制保持关闭".to_string());
    }
    Ok(attachment)
}

pub(crate) fn verify_main_snapshot_webview(
    webview: &WebviewWindow,
) -> Result<Arc<agi_core::Core>, String> {
    verify_webview(webview).map(|attachment| Arc::clone(&attachment.core))
}

/// The active DSH enrollment, while its owner lock is held.
///
/// The profile switch and teardown paths mutate [`ActiveEnrollment`] under the
/// same lock, so a caller that keeps this value alive cannot race a profile or
/// runtime swap. The core clone is the exact host registered with this owner.
pub(crate) struct MainActiveComputerUseOwner {
    _owner: OwnedMutexGuard<Option<ActiveEnrollment>>,
    core: Arc<agi_core::Core>,
    profile: String,
    enrollment_id: String,
}

impl MainActiveComputerUseOwner {
    pub(crate) fn core(&self) -> &Arc<agi_core::Core> {
        &self.core
    }

    pub(crate) fn profile(&self) -> &str {
        &self.profile
    }

    pub(crate) fn enrollment_id(&self) -> &str {
        &self.enrollment_id
    }
}

/// Gate a main-window operation on the one active DSH-owned broker.
///
/// This deliberately avoids doctor/readiness and the broker actor: it proves the
/// caller is the registered kernel root, reads the active enrollment under its
/// owner lock, and checks that the exact enrollment ID is still the managed entry
/// in that profile. The returned lease keeps profile/runtime changes out until
/// the caller drops it.
pub(crate) async fn main_active_computer_use_owner(
    webview: &WebviewWindow,
) -> Result<Option<MainActiveComputerUseOwner>, String> {
    let attachment = verify_webview(webview)?;
    let core = Arc::clone(&attachment.core);
    if !core.preferences_tool_prefs().computer_use || !core.computer_use().status().listener_running
    {
        return Ok(None);
    }

    let owner = active().clone().lock_owned().await;
    let (profile, enrollment_id) = {
        let Some(active) = owner.as_ref() else {
            return Ok(None);
        };
        if active.profile.name.trim().is_empty() || active.enrollment_id.trim().is_empty() {
            return Ok(None);
        }
        let current_enrollment = match current_dsh_enrollment_id(&active.profile.dir)
            .ok()
            .flatten()
        {
            Some(enrollment_id) => enrollment_id,
            None => return Ok(None),
        };
        if current_enrollment != active.enrollment_id {
            return Ok(None);
        }
        (active.profile.name.clone(), active.enrollment_id.clone())
    };
    if !core.preferences_tool_prefs().computer_use || !core.computer_use().status().listener_running
    {
        return Ok(None);
    }

    Ok(Some(MainActiveComputerUseOwner {
        _owner: owner,
        core,
        profile,
        enrollment_id,
    }))
}

fn has_hud_route(url: &tauri::Url) -> bool {
    let mut hud = url.query_pairs().filter(|(key, _)| key == "hud");
    matches!((hud.next(), hud.next()), (Some((_, value)), None) if value == "1")
}

fn is_hud_snapshot_page(url: &tauri::Url, registered: &KernelOrigin) -> bool {
    url.path() == "/"
        && has_hud_route(url)
        && KernelOrigin::parse(url).is_ok_and(|current| registered.matches(&current))
}

pub(crate) fn verify_hud_snapshot_webview(webview: &WebviewWindow) -> Result<(), String> {
    if webview.label() != HUD_WINDOW_LABEL {
        return Err("只允许 Computer Use 悬浮指示器读取快照".to_string());
    }
    let current = webview
        .url()
        .map_err(|_| "无法读取 Computer Use 悬浮指示器当前页面".to_string())?;
    let attachment = attachment()?;
    if !is_hud_snapshot_page(&current, &attachment.origin) {
        return Err("Computer Use 悬浮指示器已离开当前内核 HUD 页面".to_string());
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProfileSelection {
    name: String,
    dir: PathBuf,
}

fn explicit_profile(home: &Path, profile: &str) -> Result<ProfileSelection, String> {
    let profile = profile.trim();
    if profile.is_empty() {
        return Err("请选择一个已有 DSH profile".to_string());
    }
    let dir = resolve_dsh_profile(home, Some(profile)).map_err(|error| error.to_string())?;
    selection_from_dir(dir)
}

/// The default profile: `$DSH_PROFILE`, else the profile DSH is actually using
/// (desktop when present, otherwise the most recently touched patch file).
/// Never a hard-coded name.
fn default_profile(home: &Path) -> Result<ProfileSelection, String> {
    let dir = resolve_dsh_profile(home, None).map_err(|error| error.to_string())?;
    selection_from_dir(dir)
}

fn selection_from_dir(dir: PathBuf) -> Result<ProfileSelection, String> {
    let name = dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .ok_or_else(|| "DSH profile 目录名无效".to_string())?
        .to_string();
    Ok(ProfileSelection { name, dir })
}

fn status_profile(
    home: &Path,
    requested: Option<&str>,
) -> (Option<ProfileSelection>, Option<String>) {
    match requested {
        Some(profile) => match explicit_profile(home, profile) {
            Ok(selection) => (Some(selection), None),
            Err(error) => (None, Some(error)),
        },
        None => match default_profile(home) {
            Ok(selection) => (Some(selection), None),
            Err(error) => (None, Some(error)),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Readiness {
    ready: bool,
    detail: String,
}

/// Whether the machine can run Computer Use at all. The toolbox preference is
/// deliberately not part of this: the switch may be off while the wizard and
/// the DSH panel still need to explain what is missing.
fn readiness(core: &agi_core::Core) -> Readiness {
    match tools::check(core, COMPUTER_USE) {
        Ok(report) if tools::computer_use_prerequisites_ready(&report) => Readiness {
            ready: true,
            detail: "macOS 14+、内置资源和 TCC doctor 均已就绪".to_string(),
        },
        Ok(report) => {
            let issues: Vec<String> = report
                .items
                .iter()
                .filter(|item| {
                    item.status != "ok"
                        && !matches!(
                            item.id.as_str(),
                            "broker" | "dsh-profile" | "dsh-enrollment" | "last-error"
                        )
                })
                .map(|item| format!("{}：{}", item.label, item.detail))
                .collect();
            Readiness {
                ready: false,
                detail: if issues.is_empty() {
                    report.summary
                } else {
                    format!("Computer Use 未就绪；{}", issues.join("；"))
                },
            }
        }
        Err(error) => Readiness {
            ready: false,
            detail: format!("Computer Use 就绪检查失败：{error}"),
        },
    }
}

fn host_status(attachment: &Attachment) -> ComputerUseHostStatus {
    attachment.core.computer_use().status()
}

fn enrollment_id_for(profile: &ProfileSelection) -> Result<String, String> {
    if let Some(id) = current_dsh_enrollment_id(&profile.dir).map_err(|error| error.to_string())? {
        return Ok(id);
    }
    // random_token emits UUID material. Keep one UUID-shaped value inside the
    // enrollment validator's limit; the profile stores this stable ID.
    let mut id = agi_boot::random_token();
    id.truncate(32);
    Ok(id)
}

struct ActiveEnrollment {
    profile: ProfileSelection,
    enrollment_id: String,
    shutdown: watch::Sender<bool>,
    task: tauri::async_runtime::JoinHandle<()>,
}

impl ActiveEnrollment {
    fn cancel(&self) {
        let _ = self.shutdown.send(true);
        self.task.abort();
    }
}

async fn close_owned_host(core: &agi_core::Core, reason: &str) {
    // The broker is going away; the approvals described it, not the machine.
    // Clearing here (rather than after the ownership check) also covers a stop
    // that this process did not start, which is exactly what must not be
    // remembered.
    with_session_approvals(SessionApprovals::clear);
    if !OWNS_BROKER.load(Ordering::SeqCst) {
        return;
    }
    let _ = core.revoke_computer_use_host(reason).await;
    OWNS_BROKER.store(false, Ordering::SeqCst);
}

async fn revoke_host(attachment: &Attachment) {
    close_owned_host(
        &attachment.core,
        "DSH Computer Use enrollment is being disabled",
    )
    .await;
}

async fn shutdown_after_failed_enable(
    core: &agi_core::Core,
    task: tauri::async_runtime::JoinHandle<()>,
) {
    task.abort();
    close_owned_host(core, "DSH Computer Use enrollment failed closed").await;
}

/// Register the shell half of the toolbox switch with the kernel.
///
/// The closures carry the `AppHandle` because only the shell can show the
/// native confirmation and attach the approval subscription. `agi-core` keeps
/// them opaque, which is also why the confirmation stays inside this crate.
pub(crate) fn spawn_reconcile(app: &AppHandle, core: &Arc<agi_core::Core>) {
    install_lifecycle_hooks(app, core);

    let core = Arc::clone(core);
    tauri::async_runtime::spawn(async move {
        // Never a dialog here: a launch is not a person asking to enable a
        // tool. Failures are logged by the kernel and land in the check report.
        if let Err(error) = core.reconcile_computer_use().await {
            tracing::warn!("computer use startup reconciliation: {error}");
        }
    });
}

fn install_lifecycle_hooks(app: &AppHandle, core: &Arc<agi_core::Core>) {
    let setup_app = app.clone();
    let setup_core = Arc::clone(core);
    let setup: tools::ComputerUseSetupHook = Arc::new(move || {
        let app = setup_app.clone();
        let core = Arc::clone(&setup_core);
        Box::pin(async move {
            let migration = match setup_computer_use(&app, &core).await {
                Ok(migration) => migration,
                Err(error) => {
                    // `agi_core` writes the switch back to false when setup
                    // fails, including the startup reconciliation of a machine
                    // whose grants were revoked since last time. An indicator
                    // that stayed would be reporting a tool that is off — the
                    // exact empty panel this module must not leave behind.
                    crate::computer_use_hud::hide(&app);
                    return Err(error);
                }
            };
            // The transaction has already written `tools.computer_use = true`
            // and the broker is running, so the indicator now has something to
            // say. Showing it only here — never at the switch's first
            // instruction — keeps a failed enable from leaving it on screen.
            crate::computer_use_hud::show(&app);
            let mut message =
                "Computer Use 已准备：broker 正在运行，DSH 托管条目已写入".to_string();
            if let Some(migration) = migration {
                message.push('；');
                message.push_str(&migration);
            }
            Ok(message)
        })
    });

    let teardown_app = app.clone();
    let teardown_core = Arc::clone(core);
    let teardown: tools::ComputerUseTeardownHook = Arc::new(move || {
        let app = teardown_app.clone();
        let core = Arc::clone(&teardown_core);
        Box::pin(async move {
            // The preference is already false when this runs. Hide first, so the
            // window disappears in the same breath as the switch instead of
            // lingering over a broker that no longer exists.
            crate::computer_use_hud::hide(&app);
            teardown_computer_use(&core).await
        })
    });

    let confirm_app = app.clone();
    let confirm: tools::ComputerUseConfirmHook = Arc::new(move || {
        let app = confirm_app.clone();
        Box::pin(async move {
            crate::computer_use_confirmation::confirm(
                &app,
                "启用 Computer Use".to_string(),
                "将检查并请求辅助功能与屏幕录制权限，启动本机 broker，并把托管条目写入当前 DSH profile。DSH 当前模型只会在你逐次原生确认后收到获准的工具结果。"
                    .to_string(),
                "启用".to_string(),
            )
            .await
        })
    });

    core.set_computer_use_hooks(Some(setup), Some(teardown), Some(confirm));
}

/// The zero-configuration enable path: diagnose, ask for the two TCC grants,
/// start the broker, and write the managed entry into the default profile.
///
/// The return value is the user-visible migration note (if an old direct kernel
/// entry was removed), so the toolbox can say what changing the switch did.
async fn setup_computer_use(
    app: &AppHandle,
    core: &Arc<agi_core::Core>,
) -> Result<Option<String>, String> {
    // `ensure` re-runs the doctor and asks macOS for whatever is missing; it
    // never installs or builds anything, and it reports what is still missing
    // instead of pretending the tool is ready.
    let report = tools::ensure(core, COMPUTER_USE)
        .await
        .map_err(|error| format!("依赖检查失败：{error}"))?;
    if !tools::computer_use_prerequisites_ready(&report) {
        let problems: Vec<String> = report
            .items
            .iter()
            .filter(|item| {
                item.status != "ok"
                    && !matches!(
                        item.id.as_str(),
                        "broker" | "dsh-profile" | "dsh-enrollment" | "last-error"
                    )
            })
            .map(|item| format!("{}：{}", item.label, item.detail))
            .collect();
        return Err(if problems.is_empty() {
            report.summary
        } else {
            format!("Computer Use 未就绪；{}", problems.join("；"))
        });
    }

    let home = dsh_home();
    let selection = default_profile(&home)?;
    activate(app, core, &selection).await
}

/// Start the broker and enroll the given profile, reusing an existing managed
/// ID so a restart never rewrites the entry with a new one.
///
/// The optional return value is the enable result's migration note; `None`
/// means nothing old had to be removed (or the enrollment was already there).
async fn activate(
    app: &AppHandle,
    core: &Arc<agi_core::Core>,
    selection: &ProfileSelection,
) -> Result<Option<String>, String> {
    let mut active = active().lock().await;

    if let Some(current) = active.as_ref() {
        if current.profile == *selection {
            if core.computer_use().status().listener_running {
                return Ok(None);
            }
            // The switch is on but the broker is gone: rebuild it.
            let previous = active.take().expect("checked above");
            previous.cancel();
            close_owned_host(core, "DSH Computer Use broker stopped").await;
        } else {
            let previous = active.take().expect("checked above");
            previous.cancel();
            close_owned_host(core, "DSH Computer Use profile changed").await;
            if let Err(error) = disable_dsh_computer_use(&previous.profile.dir) {
                tracing::warn!("computer use old profile cleanup: {error}");
            }
        }
    }

    if core.computer_use().status().listener_running {
        return Err("Computer Use broker 已在运行，但不由当前托管条目管理".to_string());
    }

    // A broker that is about to start has approved nothing: whatever an earlier
    // run remembered must not make this run's first calls silent.
    with_session_approvals(SessionApprovals::clear);

    let enrollment_id = enrollment_id_for(selection)?;
    let info = core
        .start_computer_use_host(
            StartOptions::default().with_enrollment_ids(vec![enrollment_id.clone()]),
        )
        .await
        .map_err(|error| error.to_string())?;
    OWNS_BROKER.store(true, Ordering::SeqCst);
    let subscription = match core.computer_use().subscribe() {
        Ok(subscription) => subscription,
        Err(error) => {
            close_owned_host(core, "DSH Computer Use broker subscription failed").await;
            return Err(error.to_string());
        }
    };
    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let task = spawn_approval_task(
        app.clone(),
        Arc::clone(core),
        subscription,
        shutdown_rx,
        enrollment_id.clone(),
    );

    let enrollment = match enable_dsh_computer_use(
        &selection.dir,
        &info.bridge_executable,
        &info.socket_path,
        Some(&enrollment_id),
    ) {
        Ok(enrollment) => enrollment,
        Err(error) => {
            let _ = shutdown_tx.send(true);
            shutdown_after_failed_enable(core, task).await;
            return Err(error.to_string());
        }
    };

    *active = Some(ActiveEnrollment {
        profile: selection.clone(),
        enrollment_id,
        shutdown: shutdown_tx,
        task,
    });
    Ok(enrollment.detail())
}

/// Undo everything the switch turned on. The preference is already false when
/// this runs, so a concurrent start cannot win the race.
///
/// The removed legacy direct-kernel entries are deliberately not restored:
/// that kernel is retired and its approval flow is gone, so restoring it would
/// recreate exactly the failure enabling migrated away. The note says so, so a
/// person reading the teardown result is not surprised by the missing entry.
async fn teardown_computer_use(core: &agi_core::Core) -> Result<String, String> {
    {
        let mut active = active().lock().await;
        if let Some(current) = active.take() {
            current.cancel();
        }
        close_owned_host(core, "Computer Use toolbox switch disabled").await;
    }
    let removed = disable_all_dsh_computer_use(&dsh_home()).map_err(|error| error.to_string())?;
    Ok(format!(
        "Computer Use 已关闭；托管条目已从 {} 个 profile 移除。旧直连条目已退役，停用时不会恢复。",
        removed.len()
    ))
}

fn approval_message(approval: &ApprovalView) -> String {
    let bundle = approval.app_bundle_id.as_deref().unwrap_or("未知应用");
    let window = approval.window_id.as_deref().unwrap_or("未知窗口");
    let digest: String = approval.action_digest.chars().take(16).collect();
    format!(
        "DSH 当前模型请求在 `{}` / 窗口 `{}` 使用工具 `{}`。操作摘要：`{}`。允许后，本次获准的工具结果会发送给 DSH 当前模型。",
        bundle, window, approval.tool, digest
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ScopedTakeoverTarget {
    approval_id: String,
    identity: DshCallIdentity,
}

fn valid_dsh_identity(identity: &DshCallIdentity) -> bool {
    !identity.session_id.trim().is_empty()
        && identity.turn > 0
        && !identity.call_id.trim().is_empty()
        && !identity.root_call_id.trim().is_empty()
}

/// Prove that the live scoped activity snapshot names this exact approval.
///
/// The actionable fields come from the same registry lock as the public
/// activity list. Every join below is exact; no "first pending approval" or
/// bridge-session fallback is allowed.
fn scoped_takeover_target(
    snapshot: &DshCallActivitySnapshot,
    approval: &ApprovalView,
    active_enrollment_id: &str,
) -> Option<ScopedTakeoverTarget> {
    if snapshot.state != ControlState::AwaitingApproval
        || active_enrollment_id.trim().is_empty()
        || approval.client_id != active_enrollment_id
        || snapshot.actionable_approval_id.as_deref() != Some(approval.approval_id.as_str())
    {
        return None;
    }

    let identity = snapshot.actionable_identity.as_ref()?;
    let owner = snapshot.actionable_owner.as_ref()?;
    if !valid_dsh_identity(identity)
        || owner.client_id != active_enrollment_id
        || owner.session_id.trim().is_empty()
    {
        return None;
    }

    let activity = snapshot
        .activities
        .iter()
        .find(|activity| &activity.identity == identity)?;
    if activity.bridge_owner != *owner
        || activity.phase != DshCallPhase::AwaitingApproval
        || activity.tool != approval.tool
    {
        return None;
    }

    Some(ScopedTakeoverTarget {
        approval_id: approval.approval_id.clone(),
        identity: identity.clone(),
    })
}

fn scoped_approval_message(approval: &ApprovalView, target: &ScopedTakeoverTarget) -> String {
    format!(
        "DSH 会话 `{}` · 第 {} 轮 · 调用 `{}`\n{}",
        target.identity.session_id,
        target.identity.turn,
        target.identity.call_id,
        approval_message(approval)
    )
}

fn scoped_takeover_reason(target: &ScopedTakeoverTarget) -> String {
    format!(
        "AGI Mizar 原生确认接管 DSH 会话 {} 第 {} 轮调用 {}",
        target.identity.session_id, target.identity.turn, target.identity.call_id
    )
}

fn now_unix_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(u64::MAX)
}

fn live_approval(
    snapshot: &agi_computer_use::BrokerSnapshot,
    approval_id: &str,
    client_id: &str,
) -> Option<ApprovalView> {
    let now = now_unix_ms();
    snapshot
        .approvals
        .iter()
        .find(|approval| {
            approval.approval_id == approval_id
                && approval.client_id == client_id
                && approval.expires_at_unix_ms > now
        })
        .cloned()
}

fn dsh_home() -> PathBuf {
    agi_platform::dsh_home()
}

fn status_for(
    attachment: &Attachment,
    requested_profile: Option<&str>,
) -> Result<ComputerUseDshStatus, String> {
    let readiness = readiness(&attachment.core);
    let (profile, profile_error) = status_profile(&dsh_home(), requested_profile);
    let profile_name = profile.as_ref().map(|profile| profile.name.clone());
    let managed_enrollment_id = match &profile {
        Some(profile) => {
            current_dsh_enrollment_id(&profile.dir).map_err(|error| error.to_string())?
        }
        None => None,
    };
    let enrolled = managed_enrollment_id.is_some();
    let active_owner = active().try_lock().ok().and_then(|active| {
        active
            .as_ref()
            .map(|current| (current.profile.clone(), current.enrollment_id.clone()))
    });
    let owns_selected = profile.as_ref().zip(active_owner.as_ref()).is_some_and(
        |(profile, (active_profile, active_enrollment_id))| {
            profile == active_profile
                && managed_enrollment_id.as_deref() == Some(active_enrollment_id)
        },
    );
    let running = owns_selected && host_status(attachment).listener_running;
    let detail = if !readiness.ready {
        readiness.detail
    } else if let Some(error) = profile_error {
        format!("还没有可用的 DSH profile：{error}")
    } else if profile.is_none() {
        "还没有可用的 DSH profile".to_string()
    } else if running {
        "DSH 托管条目已写入，broker 正在等待审批".to_string()
    } else if active_owner.as_ref().is_some_and(|(active, _)| {
        profile
            .as_ref()
            .is_some_and(|selected| selected.name != active.name)
    }) {
        "当前 broker 属于另一个 DSH profile；这里只报告所选 profile 的托管配置".to_string()
    } else if enrolled {
        "DSH 托管条目已存在，但 broker 未运行".to_string()
    } else {
        format!(
            "可连接到所选 profile；当前内核 origin {}",
            attachment.origin.display()
        )
    };
    Ok(ComputerUseDshStatus {
        available: readiness.ready,
        profile: profile_name,
        enrolled,
        running,
        detail,
    })
}

#[tauri::command]
pub async fn computer_use_dsh_status(
    webview: WebviewWindow,
    profile: Option<String>,
) -> Result<ComputerUseDshStatus, String> {
    let attachment = verify_webview(&webview)?;
    status_for(attachment, profile.as_deref())
}

#[tauri::command]
pub async fn computer_use_dsh_configure(
    app: AppHandle,
    webview: WebviewWindow,
    profile: String,
    enabled: bool,
) -> Result<ComputerUseDshStatus, String> {
    let attachment = verify_webview(&webview)?;
    let selection = explicit_profile(&dsh_home(), &profile)?;

    if !enabled {
        // The zero-config model unifies the DSH entry with the toolbox switch:
        // undoing the entry also turns the tool off, so the row can never say
        // "on" while the broker is stopped. `set_enabled` runs the same
        // teardown hook the switch itself uses.
        agi_core::tools::set_enabled(&attachment.core, COMPUTER_USE, false).await?;
        return status_for(attachment, Some(&selection.name));
    }

    let initial_readiness = readiness(&attachment.core);
    if !initial_readiness.ready {
        return Err(initial_readiness.detail);
    }
    if !crate::computer_use_confirmation::confirm(
        &app,
        "连接 DSH 到 Computer Use".to_string(),
        format!(
            "将把 Computer Use 托管条目写入 DSH profile `{}`。DSH 当前模型只会在你逐次原生确认后收到获准的工具结果。",
            selection.name
        ),
        "连接 DSH".to_string(),
    )
    .await
    .map_err(|error| format!("原生确认失败：{error}"))?
    {
        return Err("用户未确认连接 DSH".to_string());
    }
    let attachment = verify_webview(&webview)?;
    let selection_after = explicit_profile(&dsh_home(), &profile)?;
    if selection_after != selection {
        return Err("原生确认后 DSH profile 已变化；请重新选择".to_string());
    }
    let ready_after_confirmation = readiness(&attachment.core);
    if !ready_after_confirmation.ready {
        return Err(ready_after_confirmation.detail);
    }
    if !attachment.core.preferences_tool_prefs().computer_use {
        return Err("请先在工具箱里打开 computer use 开关，再连接 DSH".to_string());
    }

    // The explicit "connect DSH" command only needs the enrollment; the
    // migration note (if any) is already on the toolbox row and in the log.
    let _ = activate(&app, &attachment.core, &selection).await?;
    status_for(attachment, Some(&selection.name))
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseSessionApproval {
    /// The stored switch, after the write.
    pub enabled: bool,
}

/// Read the "stop asking within this session" switch.
#[tauri::command]
pub async fn computer_use_session_approval_get(
    webview: WebviewWindow,
) -> Result<ComputerUseSessionApproval, String> {
    let attachment = verify_webview(&webview)?;
    Ok(ComputerUseSessionApproval {
        enabled: tools::computer_use_session_approval(&attachment.core),
    })
}

/// Flip the switch and make it take effect at once.
///
/// Turning it off is allowed even while the tool is off (so the setting is
/// never stuck on after a disable) and clears the in-memory approvals in the
/// same step, so the very next request asks again. Turning it on requires the
/// tool itself to be on: the shortcut is a property of an enabled tool.
#[tauri::command]
pub async fn computer_use_session_approval_set(
    webview: WebviewWindow,
    enabled: bool,
) -> Result<ComputerUseSessionApproval, String> {
    let attachment = verify_webview(&webview)?;
    if enabled && !attachment.core.preferences_tool_prefs().computer_use {
        return Err("请先启用 computer use，再打开这个选项".to_string());
    }
    tools::set_computer_use_session_approval(&attachment.core, enabled);
    if !enabled {
        // Immediate, by construction: the approval task consults this set on
        // every request, and it is now empty.
        with_session_approvals(SessionApprovals::clear);
    }
    Ok(ComputerUseSessionApproval { enabled })
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ComputerUseAskEachCall {
    /// The stored switch, after the write.
    pub enabled: bool,
}

/// Read the "ask before every Computer Use call" switch.
#[tauri::command]
pub async fn computer_use_ask_each_call_get(
    webview: WebviewWindow,
) -> Result<ComputerUseAskEachCall, String> {
    let attachment = verify_webview(&webview)?;
    Ok(ComputerUseAskEachCall {
        enabled: tools::computer_use_ask_each_call(&attachment.core),
    })
}

/// Flip the ask-each-call switch; the approval task reads it per request, so the
/// next call follows the new value with no restart.
#[tauri::command]
pub async fn computer_use_ask_each_call_set(
    webview: WebviewWindow,
    enabled: bool,
) -> Result<ComputerUseAskEachCall, String> {
    let attachment = verify_webview(&webview)?;
    if enabled && !attachment.core.preferences_tool_prefs().computer_use {
        return Err("请先启用 computer use，再打开这个选项".to_string());
    }
    tools::set_computer_use_ask_each_call(&attachment.core, enabled);
    Ok(ComputerUseAskEachCall { enabled })
}

/// Read the per-application Computer Use decisions.
#[tauri::command]
pub async fn computer_use_app_approvals_get(
    webview: WebviewWindow,
) -> Result<serde_json::Value, String> {
    let attachment = verify_webview(&webview)?;
    Ok(app_approvals_json(tools::computer_use_app_approvals(
        &attachment.core,
    )))
}

/// Store one per-application decision and return the updated map.
///
/// `level` is one of `always` / `never`; the webview cannot invent a third level
/// or grant a hard-denied app, because the approval task checks the hard list
/// before it consults this map.
#[tauri::command]
pub async fn computer_use_app_approval_set(
    webview: WebviewWindow,
    bundle_id: String,
    level: String,
) -> Result<serde_json::Value, String> {
    let attachment = verify_webview(&webview)?;
    let bundle_id = bundle_id.trim();
    if bundle_id.is_empty() {
        return Err("bundle id 不能为空".to_string());
    }
    if !matches!(level.as_str(), "always" | "never") {
        return Err(r#"level 只接受 "always" 或 "never""#.to_string());
    }
    tools::set_computer_use_app_approval(&attachment.core, bundle_id, &level);
    Ok(app_approvals_json(tools::computer_use_app_approvals(
        &attachment.core,
    )))
}

/// Forget one per-application decision and return the updated map.
#[tauri::command]
pub async fn computer_use_app_approval_clear(
    webview: WebviewWindow,
    bundle_id: String,
) -> Result<serde_json::Value, String> {
    let attachment = verify_webview(&webview)?;
    let bundle_id = bundle_id.trim();
    if bundle_id.is_empty() {
        return Err("bundle id 不能为空".to_string());
    }
    tools::clear_computer_use_app_approval(&attachment.core, bundle_id);
    Ok(app_approvals_json(tools::computer_use_app_approvals(
        &attachment.core,
    )))
}

/// The exact `{ "approvals": { … } }` shape the settings page consumes.
fn app_approvals_json(approvals: std::collections::BTreeMap<String, String>) -> serde_json::Value {
    serde_json::json!({ "approvals": approvals })
}

fn spawn_approval_task(
    app: AppHandle,
    core: Arc<agi_core::Core>,
    subscription: agi_computer_use::BrokerSubscription,
    shutdown_rx: watch::Receiver<bool>,
    allowed_enrollment_id: String,
) -> tauri::async_runtime::JoinHandle<()> {
    tauri::async_runtime::spawn(async move {
        let mut subscription = subscription;
        let mut shutdown_rx = shutdown_rx;
        loop {
            tokio::select! {
                _ = shutdown_rx.changed() => return,
                event = subscription.recv() => {
                    let event = match event {
                        Ok(event) => event,
                        Err(_) => {
                            close_owned_host(
                                &core,
                                "DSH Computer Use approval subscription closed",
                            )
                            .await;
                            return;
                        }
                    };
                    let BridgeEventKind::ApprovalRequested { approval } = event.event else {
                        continue;
                    };
                    if approval.client_id != allowed_enrollment_id {
                        continue;
                    }
                    let before_snapshot = match core.computer_use().snapshot().await {
                        Ok(Some(snapshot)) => snapshot,
                        Ok(None) => return,
                        Err(_) => {
                            close_owned_host(
                                &core,
                                "DSH Computer Use broker snapshot failed",
                            )
                            .await;
                            return;
                        }
                    };
                    let Some(before_approval) = live_approval(
                        &before_snapshot,
                        &approval.approval_id,
                        &allowed_enrollment_id,
                    ) else {
                        continue;
                    };
                    let title = "DSH Computer Use 请求".to_string();
                    let takeover_target = core
                        .computer_use()
                        .activity_snapshot()
                        .ok()
                        .flatten()
                        .and_then(|snapshot| {
                            scoped_takeover_target(
                                &snapshot,
                                &before_approval,
                                &allowed_enrollment_id,
                            )
                        });
                    let message = if before_approval.tool
                        == agi_computer_use::tools::TOOL_START_AUDIO_RECORDING
                    {
                        // Audio has no target app, so the ordinary "which app /
                        // window" wording would be both wrong and alarming.
                        "允许 Computer Use 录制电脑音频？".to_string()
                    } else {
                        takeover_target
                            .as_ref()
                            .map(|target| scoped_approval_message(&before_approval, target))
                            .unwrap_or_else(|| approval_message(&before_approval))
                    };
                    // Both switches and the per-app map are read here, per
                    // call: a change takes effect on the next request without
                    // restarting.
                    let preferences = core.preferences_tool_prefs();
                    let ask_each_call = preferences.computer_use_ask_each_call;
                    let own_bundle_id = app.config().identifier.clone();
                    let key = SessionKey::of(&before_approval);
                    let already_approved =
                        with_session_approvals(|sessions| sessions.skips_confirmation(&key));
                    // Every silent path needs an unlocked, logged-in console;
                    // the foreground app is not part of the probe because the
                    // agent is expected to be driving another app.
                    let console_unlocked =
                        crate::computer_use_confirmation::local_console_unlocked(&app).await;
                    let route = approval_route(
                        &before_approval.tool,
                        ask_each_call,
                        console_unlocked,
                        before_approval.app_bundle_id.as_deref(),
                        &preferences.computer_use_app_approvals,
                        &own_bundle_id,
                        already_approved,
                    );
                    let skip_confirmation = route == ApprovalRoute::AllowSilently;
                    let decision = match route {
                        ApprovalRoute::AllowSilently => {
                            // Either this application is on the always list,
                            // or this (session, application) pair was approved
                            // earlier while the app is frontmost — and somebody
                            // is at an unlocked, logged-in console. The broker
                            // still runs its own control ownership and deny-list
                            // checks when it executes the call; all this skips
                            // is the app-level dialog.
                            Ok(crate::computer_use_confirmation::ConfirmationDecision::Allow)
                        }
                        ApprovalRoute::DenySilently => {
                            // Denied without a dialog: a locked or off-console
                            // session, the app itself or a hard-denied shell
                            // app, or a `never` entry. None of these can be
                            // released by clicking anything.
                            tracing::warn!(
                                "DSH Computer Use automatic approval refused: \
                                 console unavailable, hard-denied app, or never entry"
                            );
                            Ok(crate::computer_use_confirmation::ConfirmationDecision::Deny)
                        }
                        ApprovalRoute::Confirm => {
                            if takeover_target.is_some() {
                                crate::computer_use_confirmation::confirm_call(
                                    &app,
                                    title,
                                    message,
                                    "允许这一次".to_string(),
                                    true,
                                )
                                .await
                            } else {
                                crate::computer_use_confirmation::confirm_call(
                                    &app,
                                    title,
                                    message,
                                    "允许这一次".to_string(),
                                    false,
                                )
                                .await
                            }
                        }
                    };
                    if matches!(
                        decision,
                        Ok(crate::computer_use_confirmation::ConfirmationDecision::Takeover)
                    ) {
                        let Some(before_target) = takeover_target.as_ref() else {
                            let _ = core
                                .computer_use()
                                .deny(&approval.approval_id)
                                .await;
                            continue;
                        };
                        if !crate::computer_use_confirmation::local_console_present(&app).await {
                            let _ = core
                                .computer_use()
                                .deny(&approval.approval_id)
                                .await;
                            continue;
                        }
                        let after_snapshot = match core.computer_use().snapshot().await {
                            Ok(Some(snapshot)) => snapshot,
                            Ok(None) => return,
                            Err(_) => {
                                close_owned_host(
                                    &core,
                                    "DSH Computer Use broker snapshot failed before scoped takeover",
                                )
                                .await;
                                return;
                            }
                        };
                        let Some(after_approval) = live_approval(
                            &after_snapshot,
                            &approval.approval_id,
                            &allowed_enrollment_id,
                        ) else {
                            continue;
                        };
                        if after_approval.client_id != before_approval.client_id
                            || after_approval.tool != before_approval.tool
                            || after_approval.action_digest != before_approval.action_digest
                        {
                            let _ = core
                                .computer_use()
                                .deny(&approval.approval_id)
                                .await;
                            continue;
                        }
                        let after_target = core
                            .computer_use()
                            .activity_snapshot()
                            .ok()
                            .flatten()
                            .and_then(|snapshot| {
                                scoped_takeover_target(
                                    &snapshot,
                                    &after_approval,
                                    &allowed_enrollment_id,
                                )
                            });
                        if after_target.as_ref() != Some(before_target) {
                            let _ = core
                                .computer_use()
                                .deny(&approval.approval_id)
                                .await;
                            continue;
                        }
                        if let Err(error) = core
                            .computer_use()
                            .takeover_for(
                                after_target.expect("checked above").identity,
                                Some(scoped_takeover_reason(before_target)),
                            )
                            .await
                        {
                            tracing::warn!(
                                "scoped DSH takeover failed closed for approval {}: {error}",
                                before_target.approval_id
                            );
                        }
                        continue;
                    }
                    let after_snapshot = match core.computer_use().snapshot().await {
                        Ok(Some(snapshot)) => snapshot,
                        Ok(None) => return,
                        Err(_) => {
                            close_owned_host(
                                &core,
                                "DSH Computer Use broker snapshot failed after confirmation",
                            )
                            .await;
                            return;
                        }
                    };
                    let Some(after_approval) = live_approval(
                        &after_snapshot,
                        &approval.approval_id,
                        &allowed_enrollment_id,
                    ) else {
                        continue;
                    };
                    if after_approval.tool != before_approval.tool
                        || after_approval.action_digest != before_approval.action_digest
                        || after_approval.app_bundle_id != before_approval.app_bundle_id
                    {
                        continue;
                    }
                    match decision {
                        Ok(crate::computer_use_confirmation::ConfirmationDecision::Allow) => {
                            if core
                                .computer_use()
                                .approve(&approval.approval_id)
                                .await
                                .is_err()
                            {
                                let _ = core
                                    .computer_use()
                                    .deny(&approval.approval_id)
                                    .await;
                            } else if !skip_confirmation {
                                // Only a person's yes that actually let the call
                                // through is remembered: the next call of this
                                // (session, application) pair resumes it.
                                with_session_approvals(|sessions| sessions.remember(key));
                            }
                        }
                        Ok(crate::computer_use_confirmation::ConfirmationDecision::AllowAlways) => {
                            // Same approval as this-call-only, plus a durable
                            // per-application grant. The write is keyed by the
                            // bundle id the broker named, so the shortcut can
                            // never apply to a different app.
                            if core
                                .computer_use()
                                .approve(&approval.approval_id)
                                .await
                                .is_err()
                            {
                                let _ = core
                                    .computer_use()
                                    .deny(&approval.approval_id)
                                    .await;
                            } else if let Some(bundle_id) =
                                before_approval.app_bundle_id.as_deref()
                            {
                                tools::set_computer_use_app_approval(
                                    &core,
                                    bundle_id,
                                    "always",
                                );
                            }
                        }
                        Ok(crate::computer_use_confirmation::ConfirmationDecision::Takeover) => {
                            // Cancels this pending call and rejects later calls
                            // until Computer Use leaves the takeover state.
                            if core
                                .computer_use()
                                .takeover(Some("user took over this turn".to_string()))
                                .await
                                .is_err()
                            {
                                let _ = core
                                    .computer_use()
                                    .deny(&approval.approval_id)
                                    .await;
                            }
                        }
                        Ok(crate::computer_use_confirmation::ConfirmationDecision::Deny)
                        | Err(_) => {
                            let _ = core
                                .computer_use()
                                .deny(&approval.approval_id)
                                .await;
                        }
                    }
                }
            }
        }
    })
}

/// Cancel the approval subscription and shut the broker down at process exit.
pub(crate) async fn shutdown_on_exit() {
    let current = match active().try_lock() {
        Ok(mut guard) => guard.take(),
        Err(_) => None,
    };
    let Some(current) = current else {
        if let Ok(attachment) = attachment() {
            revoke_host(attachment).await;
        }
        return;
    };
    current.cancel();
    if let Ok(attachment) = attachment() {
        revoke_host(attachment).await;
    }
    if let Err(error) = disable_all_dsh_computer_use(&dsh_home()) {
        tracing::warn!("computer use DSH exit cleanup: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(value: &str) -> tauri::Url {
        value.parse().unwrap()
    }

    #[test]
    fn origin_parser_keeps_only_the_loopback_origin() {
        let origin =
            KernelOrigin::parse(&url("http://127.0.0.1:4312/?token=secret&theme=dark")).unwrap();
        assert_eq!(origin.display(), "http://127.0.0.1:4312");
        assert!(!origin.display().contains("secret"));
    }

    #[test]
    fn origin_parser_rejects_non_kernel_pages() {
        for value in [
            "tauri://localhost/",
            "https://127.0.0.1:4312/",
            "http://localhost:4312/",
            "http://127.0.0.1:4312.evil/",
            "http://127.0.0.1/",
            "http://user:pass@127.0.0.1:4312/",
        ] {
            let rejected = value
                .parse::<tauri::Url>()
                .map(|url| KernelOrigin::parse(&url).is_err())
                .unwrap_or(true);
            assert!(rejected, "{value} must be rejected");
        }
    }

    #[test]
    fn exact_origin_match_rejects_another_port() {
        let expected = KernelOrigin::parse(&url("http://127.0.0.1:4312/")).unwrap();
        let current = KernelOrigin::parse(&url("http://127.0.0.1:4313/")).unwrap();
        assert!(!expected.matches(&current));
    }

    #[test]
    fn computer_use_hud_route_requires_registered_origin_path_and_query() {
        let registered = KernelOrigin::parse(&url("http://127.0.0.1:4312/")).unwrap();
        for value in [
            "http://127.0.0.1:4312/?hud=1&profile=desktop",
            "http://127.0.0.1:4312/?profile=desktop&hud=1",
        ] {
            assert!(is_hud_snapshot_page(&url(value), &registered), "{value}");
        }
        for value in [
            "http://127.0.0.1:4313/?hud=1",
            "http://127.0.0.1:4312/other?hud=1",
            "http://127.0.0.1:4312/?profile=desktop",
            "http://127.0.0.1:4312/?hud=0",
            "http://127.0.0.1:4312/?hud=1&hud=0",
        ] {
            assert!(!is_hud_snapshot_page(&url(value), &registered), "{value}");
        }
    }

    #[test]
    fn status_serializes_with_the_tauri_contract() {
        let status = ComputerUseDshStatus {
            available: true,
            profile: Some("desktop".to_string()),
            enrolled: false,
            running: true,
            detail: "ready".to_string(),
        };
        let json = serde_json::to_value(status).unwrap();
        assert_eq!(json["available"], true);
        assert_eq!(json["profile"], "desktop");
        assert_eq!(json["enrolled"], false);
        assert_eq!(json["running"], true);
        assert_eq!(json["detail"], "ready");
        assert!(json.get("available").is_some());
    }

    #[test]
    fn enable_requires_an_existing_explicit_profile() {
        let root =
            std::env::temp_dir().join(format!("agi-mizar-dsh-profile-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let profile = root.join("profiles/desktop");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(profile.join("cordis.patch.yml"), "- insert:\n").unwrap();

        assert_eq!(explicit_profile(&root, "desktop").unwrap().name, "desktop");
        assert!(explicit_profile(&root, "missing").is_err());
        assert!(explicit_profile(&root, " ").is_err());

        let _ = std::fs::remove_dir_all(&root);
    }

    /// The selection keeps the directory's own name; nothing here invents
    /// "desktop". (The default-profile choice itself is covered by the
    /// enrollment tests, which can inject a profile root without honouring this
    /// process's `DSH_PROFILE`.)
    #[test]
    fn profile_selection_keeps_the_discovered_name() {
        let root =
            std::env::temp_dir().join(format!("agi-mizar-dsh-default-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let web = root.join("profiles/web");
        std::fs::create_dir_all(&web).unwrap();
        std::fs::write(web.join("cordis.patch.yml"), "- insert:\n").unwrap();

        let selection = selection_from_dir(web.clone()).unwrap();
        assert_eq!(selection.name, "web");
        assert_eq!(selection.dir, web);

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn live_approval_requires_the_same_client_and_an_unexpired_deadline() {
        let now = now_unix_ms();
        let base = ApprovalView {
            approval_id: "approval-1".to_string(),
            client_id: "enrollment-a".to_string(),
            session_id: "session-a".to_string(),
            tool: "click".to_string(),
            app_bundle_id: Some("com.example.app".to_string()),
            window_id: Some("window-1".to_string()),
            action_digest: "digest".to_string(),
            created_at_unix_ms: now,
            expires_at_unix_ms: now.saturating_add(1_000),
        };
        let snapshot = agi_computer_use::BrokerSnapshot {
            state: agi_computer_use::ControlState::AwaitingApproval,
            state_epoch: 1,
            snapshot_id: None,
            sessions: Vec::new(),
            approval_count: 1,
            approvals: vec![base.clone()],
            audit: agi_computer_use::AuditSnapshot::disabled(),
            control_owner: None,
            input_lease: None,
            active_frames: 0,
        };

        assert!(live_approval(&snapshot, "approval-1", "enrollment-a").is_some());
        assert!(live_approval(&snapshot, "approval-1", "enrollment-b").is_none());
        assert!(live_approval(&snapshot, "approval-2", "enrollment-a").is_none());

        let expired = agi_computer_use::BrokerSnapshot {
            approvals: vec![ApprovalView {
                expires_at_unix_ms: now,
                ..base
            }],
            ..snapshot
        };
        assert!(live_approval(&expired, "approval-1", "enrollment-a").is_none());
    }

    fn scoped_approval() -> ApprovalView {
        let now = now_unix_ms();
        ApprovalView {
            approval_id: "approval-1".to_string(),
            client_id: "enrollment-a".to_string(),
            session_id: "bridge-session-a".to_string(),
            tool: "click".to_string(),
            app_bundle_id: Some("com.example.app".to_string()),
            window_id: Some("window-1".to_string()),
            action_digest: "digest".to_string(),
            created_at_unix_ms: now,
            expires_at_unix_ms: now.saturating_add(60_000),
        }
    }

    fn scoped_identity() -> DshCallIdentity {
        DshCallIdentity {
            session_id: "dsh-session-a".to_string(),
            turn: 7,
            call_id: "call-a".to_string(),
            root_call_id: "root-a".to_string(),
        }
    }

    fn scoped_activity(
        identity: DshCallIdentity,
        owner: agi_computer_use::ClientSessionKey,
        phase: DshCallPhase,
        tool: &str,
    ) -> agi_computer_use::DshCallActivity {
        agi_computer_use::DshCallActivity {
            identity,
            bridge_owner: owner,
            tool: tool.to_string(),
            phase,
            message: None,
            percent: None,
            app_bundle_id: Some("com.example.app".to_string()),
            window_id: Some("window-1".to_string()),
            pointer: None,
        }
    }

    fn scoped_snapshot(
        approval_id: &str,
        owner: agi_computer_use::ClientSessionKey,
        identity: DshCallIdentity,
        activity: agi_computer_use::DshCallActivity,
    ) -> DshCallActivitySnapshot {
        DshCallActivitySnapshot {
            state: ControlState::AwaitingApproval,
            state_epoch: 11,
            control_owner: None,
            input_lease: None,
            actionable_owner: Some(owner),
            actionable_identity: Some(identity),
            actionable_approval_id: Some(approval_id.to_string()),
            activities: vec![activity],
        }
    }

    #[test]
    fn scoped_takeover_gate_requires_exact_approval_identity_and_enrollment() {
        let approval = scoped_approval();
        let identity = scoped_identity();
        let owner = agi_computer_use::ClientSessionKey::new("enrollment-a", "bridge-session-a");
        let snapshot = scoped_snapshot(
            "approval-1",
            owner.clone(),
            identity.clone(),
            scoped_activity(
                identity.clone(),
                owner,
                DshCallPhase::AwaitingApproval,
                "click",
            ),
        );

        let target =
            scoped_takeover_target(&snapshot, &approval, "enrollment-a").expect("exact gate");
        assert_eq!(target.approval_id, "approval-1");
        assert_eq!(target.identity, identity);

        let message = scoped_approval_message(&approval, &target);
        assert!(message.contains("dsh-session-a"));
        assert!(message.contains("第 7 轮"));
        assert!(message.contains("call-a"));
    }

    #[test]
    fn scoped_takeover_gate_rejects_wrong_approval_or_enrollment() {
        let approval = scoped_approval();
        let identity = scoped_identity();
        let owner = agi_computer_use::ClientSessionKey::new("enrollment-a", "bridge-session-a");
        let snapshot = scoped_snapshot(
            "approval-1",
            owner.clone(),
            identity.clone(),
            scoped_activity(identity, owner, DshCallPhase::AwaitingApproval, "click"),
        );

        let mut wrong_approval = snapshot.clone();
        wrong_approval.actionable_approval_id = Some("approval-2".to_string());
        assert!(scoped_takeover_target(&wrong_approval, &approval, "enrollment-a").is_none());

        let wrong_owner =
            agi_computer_use::ClientSessionKey::new("enrollment-b", "bridge-session-a");
        let mut wrong_owner_snapshot = snapshot.clone();
        wrong_owner_snapshot.actionable_owner = Some(wrong_owner);
        assert!(scoped_takeover_target(&wrong_owner_snapshot, &approval, "enrollment-a").is_none());

        let wrong_approval_owner = ApprovalView {
            client_id: "enrollment-b".to_string(),
            ..approval
        };
        assert!(scoped_takeover_target(&snapshot, &wrong_approval_owner, "enrollment-a").is_none());
    }

    #[test]
    fn scoped_takeover_gate_fails_closed_when_identity_or_phase_changes() {
        let approval = scoped_approval();
        let identity = scoped_identity();
        let owner = agi_computer_use::ClientSessionKey::new("enrollment-a", "bridge-session-a");
        let snapshot = scoped_snapshot(
            "approval-1",
            owner.clone(),
            identity.clone(),
            scoped_activity(identity, owner, DshCallPhase::AwaitingApproval, "click"),
        );

        let mut changed_identity = snapshot.clone();
        changed_identity.actionable_identity = Some(DshCallIdentity {
            call_id: "call-b".to_string(),
            ..scoped_identity()
        });
        assert!(scoped_takeover_target(&changed_identity, &approval, "enrollment-a").is_none());

        let mut already_taken_over = snapshot;
        already_taken_over.activities[0].phase = DshCallPhase::Takeover;
        assert!(scoped_takeover_target(&already_taken_over, &approval, "enrollment-a").is_none());
    }

    const OWN_BUNDLE: &str = "me.shirazu.agimizar";
    const APP: &str = "com.example.app";

    fn key(client: &str, session: &str) -> SessionKey {
        SessionKey::new(client, session, Some(APP))
    }

    fn approvals(pairs: &[(&str, &str)]) -> std::collections::BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(bundle, level)| (bundle.to_string(), level.to_string()))
            .collect()
    }

    /// Call the pure route with the test app and this app's own bundle id.
    fn route(
        ask_each_call: bool,
        console_unlocked: bool,
        app_bundle_id: Option<&str>,
        app_approvals: &std::collections::BTreeMap<String, String>,
        session_already_approved: bool,
    ) -> ApprovalRoute {
        approval_route(
            "click",
            ask_each_call,
            console_unlocked,
            app_bundle_id,
            app_approvals,
            OWN_BUNDLE,
            session_already_approved,
        )
    }

    /// (a) Nothing suppresses the grant: the first yes for a (session, app)
    /// pair is banked, so the next call of that pair resumes it.
    #[test]
    fn the_first_yes_is_always_banked_for_that_pair() {
        let mut sessions = SessionApprovals::default();
        let first = key("enrollment-a", "session-a");

        assert!(!sessions.skips_confirmation(&first), "first call asks");
        assert!(sessions.remember(first.clone()), "the yes is recorded");
        assert!(sessions.skips_confirmation(&first));
        assert!(sessions.skips_confirmation(&first), "every later call");
    }

    /// (b) The same pair only asks once; the grant is not shared with another
    /// session, enrollment, or application.
    #[test]
    fn the_same_session_stops_asking_after_the_first_yes() {
        let mut sessions = SessionApprovals::default();
        let first = key("enrollment-a", "session-a");

        assert!(!sessions.skips_confirmation(&first));
        assert!(sessions.remember(first.clone()));
        assert!(sessions.skips_confirmation(&first));
    }

    /// (c) Another session, another enrollment on the same session id, or
    /// another app in the same session is a different approval and still asks.
    #[test]
    fn another_session_or_app_still_asks() {
        let mut sessions = SessionApprovals::default();
        sessions.remember(key("enrollment-a", "session-a"));

        assert!(!sessions.skips_confirmation(&key("enrollment-a", "session-b")));
        assert!(!sessions.skips_confirmation(&key("enrollment-b", "session-a")));
        assert!(!sessions.skips_confirmation(&SessionKey::new(
            "enrollment-a",
            "session-a",
            Some("com.example.other")
        )));
        // A call that names no application is its own key too.
        assert!(!sessions.skips_confirmation(&SessionKey::new("enrollment-a", "session-a", None)));
    }

    /// (d) Clearing the in-memory grants restores per-call confirmation at
    /// once — what switching the legacy session switch off and the broker
    /// lifecycle both do.
    #[test]
    fn clearing_the_grants_restores_every_prompt() {
        let mut sessions = SessionApprovals::default();
        let first = key("enrollment-a", "session-a");
        sessions.remember(first.clone());
        assert!(sessions.skips_confirmation(&first));

        // What `computer_use_session_approval_set(false)` does.
        sessions.clear();
        assert!(!sessions.skips_confirmation(&first));
    }

    /// (e) The broker lifecycle owns the set: starting a run or stopping one
    /// clears it, so nothing survives into the next run (and nothing here ever
    /// touches disk).
    #[test]
    fn a_stopped_broker_forgets_every_approved_session() {
        let mut sessions = SessionApprovals::default();
        sessions.remember(key("enrollment-a", "session-a"));
        assert!(sessions.skips_confirmation(&key("enrollment-a", "session-a")));

        // What `close_owned_host` and `teardown_computer_use` run.
        sessions.clear();
        assert!(!sessions.skips_confirmation(&key("enrollment-a", "session-a")));

        // A fresh run starts from an empty set by construction.
        let next_run = SessionApprovals::default();
        assert!(!next_run.skips_confirmation(&key("enrollment-a", "session-a")));
    }

    /// The process-wide store the approval task actually reads follows the same
    /// commands: remember, then forget the moment it is cleared.
    #[test]
    fn the_process_wide_store_is_cleared_when_the_broker_stops() {
        let first = key("enrollment-a", "session-a");
        with_session_approvals(|sessions| {
            sessions.clear();
            assert!(sessions.remember(first.clone()));
        });
        assert!(with_session_approvals(
            |sessions| sessions.skips_confirmation(&first)
        ));

        with_session_approvals(SessionApprovals::clear);
        assert!(!with_session_approvals(
            |sessions| sessions.skips_confirmation(&first)
        ));
    }

    /// (6) A locked screen, an off-console session or an unreadable lock state
    /// denies before anything else — even an `always` entry or a session grant.
    #[test]
    fn a_locked_console_denies_before_every_other_rule() {
        for app in [Some(APP), None] {
            assert_eq!(
                route(false, false, app, &approvals(&[(APP, "always")]), true),
                ApprovalRoute::DenySilently,
            );
            assert_eq!(
                route(true, false, app, &approvals(&[(APP, "always")]), true),
                ApprovalRoute::DenySilently,
            );
        }
        assert_eq!(
            route(
                false,
                false,
                Some("com.apple.SecurityAgent"),
                &approvals(&[]),
                false
            ),
            ApprovalRoute::DenySilently,
        );
    }

    /// (1) A `never` entry denies without showing anything, whatever the other
    /// switches say.
    #[test]
    fn a_never_entry_denies_silently() {
        let never = approvals(&[(APP, "never")]);
        for ask_each_call in [false, true] {
            for session_approved in [false, true] {
                assert_eq!(
                    route(ask_each_call, true, Some(APP), &never, session_approved),
                    ApprovalRoute::DenySilently,
                );
            }
        }
    }

    /// (2) An `always` entry allows without a dialog, even with ask-each-call
    /// on and even before any session grant exists.
    #[test]
    fn an_always_entry_allows_silently() {
        let always = approvals(&[(APP, "always")]);
        for ask_each_call in [false, true] {
            for session_approved in [false, true] {
                assert_eq!(
                    route(ask_each_call, true, Some(APP), &always, session_approved),
                    ApprovalRoute::AllowSilently,
                );
            }
        }
    }

    /// (3) The app itself and the hard-denied shell apps are refused even when
    /// an `always` entry tries to name them: the hard list outranks the map.
    #[test]
    fn the_hard_denied_list_outranks_an_always_entry() {
        for bundle in [
            OWN_BUNDLE,
            "com.apple.SecurityAgent",
            "com.apple.dock",
            "com.apple.controlcenter",
            "com.apple.WindowManager",
            "com.apple.WindowManager.Agent",
        ] {
            let always = approvals(&[(bundle, "always")]);
            assert_eq!(
                route(false, true, Some(bundle), &always, true),
                ApprovalRoute::DenySilently,
                "{bundle}",
            );
        }
        assert!(!is_hard_denied_app(Some(APP), OWN_BUNDLE));
        assert!(!is_hard_denied_app(None, OWN_BUNDLE));
    }

    /// (4) With ask-each-call on, an app with no entry confirms on every call
    /// even after this (session, app) pair was approved earlier.
    #[test]
    fn asking_each_call_always_confirms() {
        assert_eq!(
            route(true, true, Some(APP), &approvals(&[]), false),
            ApprovalRoute::Confirm,
        );
        assert_eq!(
            route(true, true, Some(APP), &approvals(&[]), true),
            ApprovalRoute::Confirm,
        );
    }

    /// (5) With both switches off, the first call of an app confirms and a later
    /// call of the same (session, app) pair resumes it — no dialog, no
    /// foreground requirement, just the attended console every rule shares.
    #[test]
    fn the_first_call_per_app_confirms_and_the_second_allows() {
        assert_eq!(
            route(false, true, Some(APP), &approvals(&[]), false),
            ApprovalRoute::Confirm,
            "first use asks",
        );
        assert_eq!(
            route(false, true, Some(APP), &approvals(&[]), true),
            ApprovalRoute::AllowSilently,
            "second use of the same app resumes",
        );
    }

    /// (7) Audio recording is its own consent: `always`, an existing session
    /// grant and even a `never` entry for some app cannot release it silently.
    #[test]
    fn audio_recording_always_confirms_on_an_attended_console() {
        let audio = agi_computer_use::tools::TOOL_START_AUDIO_RECORDING;
        let always = approvals(&[(APP, "always")]);
        let never = approvals(&[(APP, "never")]);
        assert_eq!(
            approval_route(audio, false, true, Some(APP), &always, OWN_BUNDLE, true),
            ApprovalRoute::Confirm,
        );
        assert_eq!(
            approval_route(audio, true, true, None, &never, OWN_BUNDLE, true),
            ApprovalRoute::Confirm,
        );
        assert_eq!(
            approval_route(audio, false, true, None, &approvals(&[]), OWN_BUNDLE, false),
            ApprovalRoute::Confirm,
        );
        // The shared local-presence gate still applies.
        assert_eq!(
            approval_route(audio, false, false, None, &approvals(&[]), OWN_BUNDLE, true),
            ApprovalRoute::DenySilently,
        );
    }

    /// A call that names no application (for example list_apps, which is exempt
    /// from approval anyway) has nothing to ask per app and is allowed once the
    /// console is attended.
    #[test]
    fn a_call_without_an_app_is_allowed_on_an_attended_console() {
        for ask_each_call in [false, true] {
            assert_eq!(
                route(ask_each_call, true, None, &approvals(&[]), false),
                ApprovalRoute::AllowSilently,
            );
        }
    }
}
