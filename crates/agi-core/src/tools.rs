//! The built-in tools the toolbox lists.
//!
//! A tool is a capability of this application, not of an engine: Agent 互联
//! accepts work from other computers, computer use drives this machine's own
//! apps. Both are switches the operator flips in one page, and both have their
//! own settings surface behind a row.
//!
//! The switch for Agent 互联 is `remote.enabled`, the switch the settings page
//! already writes; keeping one source of truth means the toolbox and the
//! settings page can never disagree. Computer use gets its own preference
//! because nothing else in the app owns it yet.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::future::Future;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::process::Command;
use std::sync::Arc;

use agi_protocol::api::{DependencyItem, ToolDependencyReport, ToolView};
use serde::{Deserialize, Serialize};

use crate::Core;

/// Stable ids; the window routes on these and the wire carries them verbatim.
pub const INTERCONNECT: &str = "interconnect";
pub const COMPUTER_USE: &str = "computer-use";

/// The only environment variable Computer Use still reads.
///
/// The toolbox preference is the gate; an operator (or a test harness) can
/// force the feature off with `=1` for a rollback without editing preferences.
/// The value is deliberately *not* an opt-in: a machine with the variable unset
/// must be able to use the tool by flipping the switch alone.
pub(crate) const COMPUTER_USE_ROLLBACK_ENV: &str = "AGI_MIZAR_COMPUTER_USE_PARITY_DISABLED";
pub(crate) const COMPUTER_USE_MIN_MACOS_MAJOR: u32 = 14;
pub(crate) const CUA_MCP_RESOURCE: &str = "cua-mcp";
pub(crate) const CUA_BRIDGE_RESOURCE: &str = "agi-cua-bridge";
pub(crate) const DSH_COMPUTER_USE_ADAPTER_RESOURCE: &str = "dsh-mizar/lib/computer-use.js";

/// Preferences this app owns for its built-in tools.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolPrefs {
    /// Whether the computer-use tool is turned on.
    ///
    /// Off on a fresh install: the tool needs Accessibility and Screen
    /// Recording grants, and asking for those before the operator has chosen
    /// the tool would be a permission prompt with no context.
    #[serde(default)]
    pub computer_use: bool,
    /// Legacy "do not ask again in this session" switch.
    ///
    /// The per-application first-use rule no longer depends on it: a yes for a
    /// `(clientId, sessionId, appBundleId)` triple is always remembered for the
    /// rest of the broker run. The switch is still stored because the settings
    /// page owns the row; turning it off clears those memory-only grants.
    #[serde(default)]
    pub computer_use_session_approval: bool,
    /// Whether every Computer Use call still shows the native confirmation.
    ///
    /// Off on a fresh install: the common case is an operator who turned the
    /// tool on precisely so an agent could drive the Mac, and a modal dialog
    /// per click makes that unusable. With it off the approval task answers
    /// the broker directly, but only while an unlocked, logged-in console is
    /// present (see `computer_use_dsh`); a locked screen or a session nobody is
    /// logged into still refuses every call. Turning it on restores the
    /// per-call dialog, including the floating alert and the takeover button.
    #[serde(default)]
    pub computer_use_ask_each_call: bool,
    /// Per-application Computer Use decisions, keyed by bundle identifier.
    ///
    /// Only two levels are stored: `"always"` skips the native confirmation for
    /// that application, `"never"` refuses it without showing anything. There
    /// is deliberately no third value: "ask once per session" is the absence of
    /// an entry, and the session grant itself stays in memory in the window
    /// process. Older `preferences.json` files have no such field, so the serde
    /// default keeps them readable with an empty map.
    #[serde(default)]
    pub computer_use_app_approvals: BTreeMap<String, String>,
}

/// Whether the per-session approval shortcut is on.
///
/// This is a preference of the window, not of the broker: the broker keeps its
/// own foreground/lock-screen checks either way, and the app decides only
/// whether it has to draw a confirmation dialog first.
pub fn computer_use_session_approval(core: &Core) -> bool {
    core.preferences_tool_prefs().computer_use_session_approval
}

/// Store the per-session approval shortcut; returns whether anything changed.
///
/// The write is durable because the switch is a setting the operator turned on,
/// but the *approvals* are not: a restart starts with the switch on and an empty
/// set, so the first call of every session asks again.
pub fn set_computer_use_session_approval(core: &Core, enabled: bool) -> bool {
    let changed = {
        let mut preferences = core
            .preferences
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if preferences.tools.computer_use_session_approval == enabled {
            false
        } else {
            preferences.tools.computer_use_session_approval = enabled;
            true
        }
    };
    if changed {
        core.save_preferences();
    }
    changed
}

/// Whether every Computer Use call still needs the native confirmation.
///
/// Off by default: automatic approval is still gated by the approval task's
/// local-console probe, so this preference only chooses between "ask" and
/// "answer the broker directly while somebody is at an unlocked console".
pub fn computer_use_ask_each_call(core: &Core) -> bool {
    core.preferences_tool_prefs().computer_use_ask_each_call
}

/// Store the ask-every-call switch; returns whether anything changed.
pub fn set_computer_use_ask_each_call(core: &Core, enabled: bool) -> bool {
    let changed = {
        let mut preferences = core
            .preferences
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if preferences.tools.computer_use_ask_each_call == enabled {
            false
        } else {
            preferences.tools.computer_use_ask_each_call = enabled;
            true
        }
    };
    if changed {
        core.save_preferences();
    }
    changed
}

/// The per-application Computer Use decisions, keyed by bundle identifier.
///
/// The returned map is a snapshot; the approval task reads it fresh on every
/// request, so a change here takes effect on the next call without a restart.
pub fn computer_use_app_approvals(core: &Core) -> BTreeMap<String, String> {
    core.preferences_tool_prefs()
        .computer_use_app_approvals
        .clone()
}

/// Store one per-application decision; returns whether anything changed.
///
/// `level` must be `"always"` or `"never"`; anything else (including a blank
/// bundle identifier) is ignored, so a bad caller cannot invent a third level
/// that the approval task would not understand.
pub fn set_computer_use_app_approval(core: &Core, bundle_id: &str, level: &str) -> bool {
    let bundle_id = bundle_id.trim();
    if bundle_id.is_empty() || !matches!(level, "always" | "never") {
        return false;
    }
    let changed = {
        let mut preferences = core
            .preferences
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if preferences
            .tools
            .computer_use_app_approvals
            .get(bundle_id)
            .map(String::as_str)
            == Some(level)
        {
            false
        } else {
            preferences
                .tools
                .computer_use_app_approvals
                .insert(bundle_id.to_string(), level.to_string());
            true
        }
    };
    if changed {
        core.save_preferences();
    }
    changed
}

/// Forget one per-application decision; returns whether anything changed.
pub fn clear_computer_use_app_approval(core: &Core, bundle_id: &str) -> bool {
    let bundle_id = bundle_id.trim();
    if bundle_id.is_empty() {
        return false;
    }
    let changed = {
        let mut preferences = core
            .preferences
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        preferences
            .tools
            .computer_use_app_approvals
            .remove(bundle_id)
            .is_some()
    };
    if changed {
        core.save_preferences();
    }
    changed
}

fn computer_use_rollback_from_env() -> bool {
    let value = std::env::var_os(COMPUTER_USE_ROLLBACK_ENV);
    computer_use_rollback_disabled(value.as_deref().and_then(OsStr::to_str))
}

/// Pure rollback-gate helper. Only the exact string `1` forces the tool off;
/// anything else (including unset) leaves the toolbox preference in charge.
///
/// Tests pass values directly rather than changing process-global environment.
pub(crate) fn computer_use_rollback_disabled(value: Option<&str>) -> bool {
    matches!(value, Some("1"))
}

/// The major release from `sw_vers -productVersion`. A value that cannot be
/// parsed is not a supported macOS version.
pub(crate) fn macos_major_version(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

pub(crate) fn macos_version_supports_computer_use(version: &str) -> bool {
    macos_major_version(version).is_some_and(|major| major >= COMPUTER_USE_MIN_MACOS_MAJOR)
}

fn read_macos_version() -> Option<String> {
    let output = Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let version = String::from_utf8(output.stdout).ok()?;
    let version = version.trim();
    (!version.is_empty()).then(|| version.to_string())
}

/// Pure platform/gating decision, kept separate from process-wide state.
///
/// `feature_allowed` is false only when the rollback variable says so; the
/// operator's toolbox switch is applied by the caller, so a machine that can
/// run the tool reports it as available even before the switch is flipped.
pub(crate) fn computer_use_available_for(
    platform_is_macos: bool,
    macos_version_supported: bool,
    feature_allowed: bool,
) -> bool {
    platform_is_macos && macos_version_supported && feature_allowed
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ComputerUseAvailability {
    platform_is_macos: bool,
    macos_version_supported: bool,
    rollback_disabled: bool,
}

impl ComputerUseAvailability {
    fn current() -> Self {
        let platform_is_macos = cfg!(target_os = "macos");
        let version = platform_is_macos.then(read_macos_version).flatten();
        Self {
            platform_is_macos,
            macos_version_supported: version
                .as_deref()
                .is_some_and(macos_version_supports_computer_use),
            rollback_disabled: computer_use_rollback_from_env(),
        }
    }

    fn available(&self) -> bool {
        computer_use_available_for(
            self.platform_is_macos,
            self.macos_version_supported,
            !self.rollback_disabled,
        )
    }

    fn unavailable_detail(&self) -> &'static str {
        if !self.platform_is_macos {
            "目前只在 macOS 上提供"
        } else if !self.macos_version_supported {
            "需要 macOS 14 或更高版本"
        } else {
            "已被回滚开关 AGI_MIZAR_COMPUTER_USE_PARITY_DISABLED=1 强制关闭"
        }
    }

    fn enable_error(&self) -> &'static str {
        if !self.platform_is_macos {
            "computer use 目前只在 macOS 上提供"
        } else if !self.macos_version_supported {
            "computer use 需要 macOS 14 或更高版本"
        } else {
            "computer use 已被回滚开关 AGI_MIZAR_COMPUTER_USE_PARITY_DISABLED=1 强制关闭"
        }
    }
}

/// Whether this build and machine can run computer use right now.
///
/// Computer Use needs macOS 14+ and an app-bundled runtime. The toolbox switch
/// is checked by callers that have a [`Core`]; the rollback variable is the only
/// environment input left, and it can only turn the feature off.
pub fn computer_use_available() -> bool {
    ComputerUseAvailability::current().available()
}

/// The shell's hooks for the zero-configuration enable/disable path.
///
/// `agi-core` never shows UI and never writes an `AppKit` dialog; the desktop
/// adapter registers these once so that flipping the toolbox switch can do the
/// whole job. Tests register synthetic hooks and therefore never touch the
/// system.
pub type ComputerUseSetupHook =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync>;
/// Teardown also reports what it did: the managed entries it removed and the
/// fact that the retired direct-kernel entries are deliberately not restored.
pub type ComputerUseTeardownHook =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<String, String>> + Send>> + Send + Sync>;
pub type ComputerUseConfirmHook =
    Arc<dyn Fn() -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send>> + Send + Sync>;

/// Items that describe *runtime* state rather than prerequisities. Enabling
/// has to be able to pass before the broker exists, so the preflight check
/// ignores exactly these.
const COMPUTER_USE_RUNTIME_ITEMS: [&str; 4] =
    ["broker", "dsh-profile", "dsh-enrollment", "last-error"];

/// Whether every prerequisite (platform, resources, doctor, TCC) is ready,
/// regardless of whether the broker or the DSH entry already exist.
pub fn computer_use_prerequisites_ready(report: &ToolDependencyReport) -> bool {
    report
        .items
        .iter()
        .filter(|item| !COMPUTER_USE_RUNTIME_ITEMS.contains(&item.id.as_str()))
        .all(|item| item.status == "ok")
}

#[cfg(target_os = "macos")]
fn computer_use_problems(report: &ToolDependencyReport) -> String {
    let problems: Vec<String> = report
        .items
        .iter()
        .filter(|item| {
            item.status != "ok" && !COMPUTER_USE_RUNTIME_ITEMS.contains(&item.id.as_str())
        })
        .map(|item| format!("{}：{}", item.label, item.detail))
        .collect();
    if problems.is_empty() {
        report.summary.clone()
    } else {
        format!("Computer Use 未就绪；{}", problems.join("；"))
    }
}

pub fn views(core: &Core) -> Vec<ToolView> {
    let remote = core.remote_prefs();
    let computer_use = core.preferences_tool_prefs().computer_use;
    let availability = ComputerUseAvailability::current();
    let available = availability.available();
    let last_error = core.computer_use_last_error();
    vec![
        ToolView {
            id: INTERCONNECT.to_string(),
            name: "Agent 互联".to_string(),
            summary: "让这台电脑接受其他电脑的委派，或把任务派给它们。".to_string(),
            enabled: remote.enabled,
            available: true,
            detail: if remote.enabled {
                "正在接受远程委派".to_string()
            } else {
                "已关闭".to_string()
            },
        },
        ToolView {
            id: COMPUTER_USE.to_string(),
            name: "computer use".to_string(),
            summary: "让 agent 读屏幕、点按钮、打字，操作这台电脑上的应用。".to_string(),
            enabled: computer_use && available,
            available,
            detail: if !available {
                availability.unavailable_detail().to_string()
            } else if computer_use {
                "已开启".to_string()
            } else if let Some(error) = last_error {
                // A switch that fell back to off must say why, not "未开启".
                error
            } else {
                "已关闭".to_string()
            },
        },
    ]
}

fn set_computer_use_preference(core: &Core, enabled: bool) {
    let changed = {
        let mut preferences = core
            .preferences
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if preferences.tools.computer_use == enabled {
            false
        } else {
            preferences.tools.computer_use = enabled;
            true
        }
    };
    if changed {
        core.save_preferences();
    }
}

/// Enable without a shell. Used by headless builds and tests; there is no
/// broker owner and no DSH profile writer here, so a successful dependency
/// check still fails closed rather than leaving the switch on without a
/// prepared runtime.
#[cfg(target_os = "macos")]
async fn prepare_without_shell(core: &Core) -> Result<String, String> {
    let report = ensure(core, COMPUTER_USE).await?;
    if !computer_use_prerequisites_ready(&report) {
        return Err(computer_use_problems(&report));
    }
    Err("当前进程没有桌面外壳，无法启动 Computer Use broker 或写入 DSH profile".to_string())
}

/// Flip one tool's switch. Returns the refreshed rows so the caller does not
/// have to re-read the whole snapshot.
///
/// Enabling Computer Use is a transaction: the preference is written first
/// because the broker's `start_if` gate reads it, then the shell's setup hook
/// runs. Any failure writes the preference back to false and keeps the reason,
/// so the row can never claim "on" while nothing is prepared.
pub async fn set_enabled(core: &Core, tool: &str, enabled: bool) -> Result<Vec<ToolView>, String> {
    match tool {
        INTERCONNECT => {
            let mut prefs = core.remote_prefs();
            if prefs.enabled != enabled {
                prefs.enabled = enabled;
                core.set_remote_prefs(prefs);
            }
        }
        COMPUTER_USE => {
            if enabled {
                enable_computer_use(core).await?;
            } else {
                disable_computer_use(core).await?;
            }
        }
        other => return Err(format!("unknown tool: {other}")),
    }
    Ok(views(core))
}

async fn enable_computer_use(core: &Core) -> Result<(), String> {
    let availability = ComputerUseAvailability::current();
    if !availability.available() {
        return Err(availability.enable_error().to_string());
    }

    #[cfg(target_os = "macos")]
    {
        set_computer_use_preference(core, true);
        let result = match core.computer_use_setup_hook() {
            Some(hook) => hook().await,
            None => prepare_without_shell(core).await,
        };
        match result {
            Ok(detail) => {
                // The setup hook reports the profile migration it just did;
                // the toolbox row repeats it from the managed block.
                if !detail.is_empty() {
                    tracing::info!("computer use setup: {detail}");
                }
                core.set_computer_use_last_error(None);
                Ok(())
            }
            Err(error) => {
                set_computer_use_preference(core, false);
                core.set_computer_use_last_error(Some(error.clone()));
                let _ = core
                    .revoke_computer_use_host("Computer Use setup failed")
                    .await;
                Err(error)
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = core;
        Err(availability.enable_error().to_string())
    }
}

async fn disable_computer_use(core: &Core) -> Result<(), String> {
    // Close the gate first: a concurrent start must not sneak past the
    // lifecycle lock while the cleanup below is still running.
    set_computer_use_preference(core, false);
    core.set_computer_use_last_error(None);

    #[cfg(target_os = "macos")]
    {
        let result = match core.computer_use_teardown_hook() {
            Some(hook) => match hook().await {
                Ok(detail) => {
                    // The teardown report explains that the retired direct-kernel
                    // entries are not restored; keep it in the log even though
                    // the toolbox row only has room for "已关闭".
                    if !detail.is_empty() {
                        tracing::info!("computer use teardown: {detail}");
                    }
                    Ok(())
                }
                Err(error) => Err(error),
            },
            None => core
                .revoke_computer_use_host("Computer Use toolbox switch disabled")
                .await
                .map_err(|error| error.to_string()),
        };
        if let Err(error) = &result {
            core.set_computer_use_last_error(Some(format!("关闭时清理失败：{error}")));
        }
        result
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = core;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PackagedComputerUseResources {
    pub(crate) cua_mcp: PathBuf,
    pub(crate) bridge: PathBuf,
    pub(crate) dsh_adapter_module: PathBuf,
}

fn app_bundle_root(current_exe: &Path) -> Result<&Path, String> {
    if !current_exe.is_absolute() {
        return Err("当前可执行文件路径不是绝对路径".to_string());
    }
    if current_exe
        .components()
        .any(|component| !matches!(component, Component::RootDir | Component::Normal(_)))
    {
        return Err("当前可执行文件路径包含不安全的组件".to_string());
    }

    let components: Vec<_> = current_exe.components().collect();
    if components.len() < 4 {
        return Err("当前可执行文件不在 app bundle 布局中".to_string());
    }
    match components.get(components.len() - 4) {
        Some(Component::Normal(app)) => app.to_str(),
        _ => None,
    }
    .filter(|app| app.len() > ".app".len() && app.ends_with(".app"))
    .ok_or_else(|| "当前可执行文件不在 .app bundle 布局中".to_string())?;

    if !matches!(
        components.get(components.len() - 3),
        Some(Component::Normal(name)) if *name == OsStr::new("Contents")
    ) || !matches!(
        components.get(components.len() - 2),
        Some(Component::Normal(name)) if *name == OsStr::new("MacOS")
    ) || !matches!(components.last(), Some(Component::Normal(_)))
    {
        return Err("当前可执行文件不在 app bundle 布局中".to_string());
    }

    current_exe
        .parent()
        .and_then(Path::parent)
        .and_then(Path::parent)
        .ok_or_else(|| "当前可执行文件不在 app bundle 布局中".to_string())
}

fn resource_basename_is_valid(basename: &str) -> bool {
    if basename.is_empty()
        || basename.contains('/')
        || basename.contains('\\')
        || basename.contains('\0')
    {
        return false;
    }
    let path = Path::new(basename);
    if path.is_absolute() {
        return false;
    }
    let mut components = path.components();
    matches!(
        components.next(),
        Some(Component::Normal(part)) if part == OsStr::new(basename)
    ) && components.next().is_none()
}

fn validate_resource_containment(resources: &Path, resource: &Path) -> Result<(), String> {
    match std::fs::symlink_metadata(resource) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("无法检查资源路径 {}：{error}", resource.display())),
        Ok(_) => {
            let resources = std::fs::canonicalize(resources)
                .map_err(|error| format!("无法解析 Resources 路径：{error}"))?;
            let resource = std::fs::canonicalize(resource)
                .map_err(|error| format!("无法解析资源路径：{error}"))?;
            if resource.starts_with(&resources) {
                Ok(())
            } else {
                Err("资源符号链接逃逸了 app bundle 的 Resources 目录".to_string())
            }
        }
    }
}

/// Resolve one packaged resource from the strict macOS app layout:
/// `<...>.app/Contents/MacOS/<exe>` -> `<...>.app/Contents/Resources/<basename>`.
pub(crate) fn packaged_resource_path(
    current_exe: &Path,
    resource_basename: &str,
) -> Result<PathBuf, String> {
    if !resource_basename_is_valid(resource_basename) {
        return Err(format!("资源名不安全：{resource_basename:?}"));
    }
    let bundle = app_bundle_root(current_exe)?;
    let resources = bundle.join("Contents").join("Resources");
    let resource = resources.join(resource_basename);
    validate_resource_containment(&resources, &resource)?;
    Ok(resource)
}

/// Both sidecars used by the Computer Use product path.
pub(crate) fn packaged_computer_use_resources(
    current_exe: &Path,
) -> Result<PackagedComputerUseResources, String> {
    Ok(PackagedComputerUseResources {
        cua_mcp: packaged_resource_path(current_exe, CUA_MCP_RESOURCE)?,
        bridge: packaged_resource_path(current_exe, CUA_BRIDGE_RESOURCE)?,
        dsh_adapter_module: packaged_relative_resource_path(
            current_exe,
            DSH_COMPUTER_USE_ADAPTER_RESOURCE,
        )?,
    })
}

fn packaged_relative_resource_path(
    current_exe: &Path,
    resource_relative_path: &str,
) -> Result<PathBuf, String> {
    if resource_relative_path.is_empty()
        || resource_relative_path.contains('\\')
        || resource_relative_path.contains('\0')
    {
        return Err(format!("资源相对路径不安全：{resource_relative_path:?}"));
    }
    let path = Path::new(resource_relative_path);
    if path.is_absolute()
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        return Err(format!("资源相对路径不安全：{resource_relative_path:?}"));
    }
    let bundle = app_bundle_root(current_exe)?;
    let resources = bundle.join("Contents").join("Resources");
    let resource = resources.join(path);
    validate_resource_containment(&resources, &resource)?;
    Ok(resource)
}

fn current_packaged_computer_use_resources() -> Result<PackagedComputerUseResources, String> {
    let current_exe =
        std::env::current_exe().map_err(|error| format!("无法定位当前可执行文件：{error}"))?;
    packaged_computer_use_resources(&current_exe)
}

fn item(
    id: &str,
    label: &str,
    status: &str,
    detail: impl Into<String>,
    fix: Option<String>,
) -> DependencyItem {
    DependencyItem {
        id: id.to_string(),
        label: label.to_string(),
        status: status.to_string(),
        detail: detail.into(),
        fix,
    }
}

fn report(tool: &str, items: Vec<DependencyItem>, hint: Option<String>) -> ToolDependencyReport {
    finish(tool, items, hint, Vec::new(), false)
}

fn finish(
    tool: &str,
    items: Vec<DependencyItem>,
    hint: Option<String>,
    repaired: Vec<String>,
    prompts: bool,
) -> ToolDependencyReport {
    let problems = items.iter().filter(|item| item.status != "ok").count();
    let ok = problems == 0;
    let summary = if ok {
        "依赖完整".to_string()
    } else {
        format!("{problems} 项需要处理")
    };
    ToolDependencyReport {
        tool: tool.to_string(),
        ok,
        summary,
        items,
        hint,
        repaired,
        prompts,
    }
}

/// Ask the kernel to raise the system prompts and tell us what is left.
fn request_permissions(kernel: &Path) -> Result<Doctor, String> {
    let output = Command::new(kernel)
        .arg("--request-permissions")
        .arg("--json")
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(if stderr.trim().is_empty() {
            format!("退出码 {}", output.status)
        } else {
            stderr.trim().to_string()
        });
    }
    serde_json::from_slice::<Doctor>(&output.stdout)
        .map_err(|error| format!("输出无法解析：{error}"))
}

/// The pane an operator needs for one of this tool's permissions.
///
/// computer use needs two grants that live in two different panels, so the
/// item id decides where to land. `None` means "the first panel worth showing",
/// which is the Accessibility list — the one every missing grant starts at when
/// the caller does not know better.
pub fn permission_pane(tool: &str, item: Option<&str>) -> Option<&'static str> {
    if tool != COMPUTER_USE || !cfg!(target_os = "macos") {
        return None;
    }
    const ACCESSIBILITY: &str =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";
    const SCREEN: &str =
        "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture";
    match item {
        Some("screen") => Some(SCREEN),
        Some("accessibility") => Some(ACCESSIBILITY),
        _ => Some(ACCESSIBILITY),
    }
}

/// Run the small amount of OS-side setup a tool switch may own.
///
/// Computer Use never installs or builds a runtime here. If the signed app
/// already contains `cua-mcp` and its doctor runs, this may ask macOS for the
/// two grants and then report what remains. Approval policy and control remain
/// outside this preference switch.
pub async fn ensure(core: &Core, tool: &str) -> Result<ToolDependencyReport, String> {
    let mut repaired: Vec<String> = Vec::new();
    let mut prompts = false;

    match tool {
        INTERCONNECT => {
            // The Agent 互联 page already knows how to rewrite a stale MCP entry
            // and skill; enabling the tool is exactly the moment to run it.
            let health = crate::remote_health::check(core, true);
            repaired.extend(health.changed);
        }
        COMPUTER_USE => {
            if !ComputerUseAvailability::current().available() {
                return finish_ensure(core, tool, repaired, prompts);
            }

            let kernel = current_packaged_computer_use_resources()
                .ok()
                .map(|resources| resources.cua_mcp)
                .filter(|path| path.is_file());
            let Some(kernel) = kernel else {
                return finish_ensure(core, tool, repaired, prompts);
            };

            let doctor = match run_doctor(&kernel) {
                Ok(doctor) => doctor,
                Err(error) => {
                    repaired.push(format!("cua-mcp doctor 无法运行：{error}"));
                    return finish_ensure(core, tool, repaired, prompts);
                }
            };
            if doctor.accessibility && doctor.screen_recording {
                return finish_ensure(core, tool, repaired, prompts);
            }

            let asked: Vec<&str> = [
                (!doctor.accessibility).then_some("辅助功能"),
                (!doctor.screen_recording).then_some("屏幕录制"),
            ]
            .into_iter()
            .flatten()
            .collect();
            match request_permissions(&kernel) {
                Ok(after) => {
                    prompts = true;
                    let left: Vec<&str> = [
                        (!after.accessibility).then_some("辅助功能"),
                        (!after.screen_recording).then_some("屏幕录制"),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    if left.is_empty() {
                        repaired.push(format!("已请求并取得系统授权（{}）", asked.join("、")));
                    } else {
                        repaired.push(format!("已请求系统授权；还需要你勾选：{}", left.join("、")));
                    }
                }
                Err(error) => repaired.push(format!("请求系统授权失败：{error}")),
            }
        }
        other => return Err(format!("unknown tool: {other}")),
    }

    finish_ensure(core, tool, repaired, prompts)
}

fn finish_ensure(
    core: &Core,
    tool: &str,
    repaired: Vec<String>,
    prompts: bool,
) -> Result<ToolDependencyReport, String> {
    let mut result = check(core, tool)?;
    result.repaired = repaired;
    result.prompts = prompts;
    Ok(result)
}

/// Read one tool's dependencies. Nothing here changes the machine.
pub fn check(core: &Core, tool: &str) -> Result<ToolDependencyReport, String> {
    let _ = core;
    match tool {
        INTERCONNECT => {
            // The Agent 互联 page owns the detailed check (it knows about the
            // MCP entry, the skill and the account); the toolbox row only needs
            // the switch, so this report stays a pointer rather than a copy.
            let prefs = core.remote_prefs();
            let items = vec![item(
                "enabled",
                "接受远程委派",
                if prefs.enabled { "ok" } else { "missing" },
                if prefs.enabled {
                    "已开启"
                } else {
                    "开关是关的；打开后其他电脑才能把任务派过来"
                },
                Some("在这个页面上把开关打开".to_string()),
            )];
            Ok(report(tool, items, None))
        }
        COMPUTER_USE => {
            if !cfg!(target_os = "macos") {
                let items = vec![item(
                    "platform",
                    "平台",
                    "missing",
                    "computer use 依赖 macOS 的辅助功能与屏幕捕获，本平台没有实现",
                    None,
                )];
                return Ok(report(tool, items, None));
            }

            let version = read_macos_version();
            let version_supported = version
                .as_deref()
                .is_some_and(macos_version_supports_computer_use);
            let rollback_disabled = computer_use_rollback_from_env();
            let mut items = Vec::new();

            let (platform_status, platform_detail) = match version.as_deref() {
                Some(version) if version_supported => {
                    ("ok", format!("macOS {version}（需要 14+）"))
                }
                Some(version) => (
                    "missing",
                    format!("需要 macOS 14 或更高版本；当前 macOS {version}"),
                ),
                None => ("missing", "无法读取 macOS 版本；按不支持处理".to_string()),
            };
            items.push(item(
                "platform",
                "平台 / macOS 14+",
                platform_status,
                platform_detail,
                None,
            ));
            items.push(item(
                "feature-gating",
                "功能开关",
                if rollback_disabled { "missing" } else { "ok" },
                if rollback_disabled {
                    format!("{COMPUTER_USE_ROLLBACK_ENV}=1，已被回滚开关强制关闭")
                } else {
                    "由工具箱开关控制；不需要任何环境变量".to_string()
                },
                None,
            ));

            let resources = current_packaged_computer_use_resources();
            let cua_mcp = match &resources {
                Ok(resources) => {
                    let present = resources.cua_mcp.is_file();
                    items.push(item(
                        "cua-mcp",
                        "cua-mcp 内置资源",
                        if present { "ok" } else { "missing" },
                        if present {
                            resources.cua_mcp.display().to_string()
                        } else {
                            format!("未找到 {}", resources.cua_mcp.display())
                        },
                        (!present).then(|| "重新安装包含内置资源的已签名应用包".to_string()),
                    ));
                    present.then_some(resources.cua_mcp.clone())
                }
                Err(error) => {
                    items.push(item(
                        "cua-mcp",
                        "cua-mcp 内置资源",
                        "missing",
                        format!("无法从 app bundle 解析：{error}"),
                        Some("重新安装包含内置资源的已签名应用包".to_string()),
                    ));
                    None
                }
            };
            match &resources {
                Ok(resources) => {
                    let present = resources.bridge.is_file();
                    items.push(item(
                        "agi-cua-bridge",
                        "agi-cua-bridge 内置资源",
                        if present { "ok" } else { "missing" },
                        if present {
                            resources.bridge.display().to_string()
                        } else {
                            format!("未找到 {}", resources.bridge.display())
                        },
                        (!present).then(|| "重新安装包含内置资源的已签名应用包".to_string()),
                    ));
                }
                Err(error) => items.push(item(
                    "agi-cua-bridge",
                    "agi-cua-bridge 内置资源",
                    "missing",
                    format!("无法从 app bundle 解析：{error}"),
                    Some("重新安装包含内置资源的已签名应用包".to_string()),
                )),
            }

            let cua_mcp_present = cua_mcp.is_some();
            let doctor = if !version_supported {
                Err("macOS 14+ 未满足，无法运行 cua-mcp doctor".to_string())
            } else if let Some(kernel) = cua_mcp {
                run_doctor(&kernel)
            } else {
                Err("cua-mcp 内置资源缺失，无法运行 doctor".to_string())
            };

            match doctor {
                Ok(doctor) => {
                    items.push(item(
                        "cua-mcp-doctor",
                        "cua-mcp doctor 可执行性",
                        "ok",
                        format!(
                            "可运行（版本 {}）",
                            doctor.version.as_deref().unwrap_or("未知")
                        ),
                        None,
                    ));
                    items.push(item(
                        "accessibility",
                        "辅助功能权限",
                        if doctor.accessibility {
                            "ok"
                        } else {
                            "missing"
                        },
                        if doctor.accessibility {
                            "已授权：可以读界面、合成点击"
                        } else {
                            "未授权：读不到界面树，也点不动"
                        },
                        if doctor.accessibility {
                            None
                        } else {
                            Some("系统设置 → 隐私与安全性 → 辅助功能，勾选 AGI Mizar".to_string())
                        },
                    ));
                    items.push(item(
                        "screen",
                        "屏幕录制权限",
                        if doctor.screen_recording {
                            "ok"
                        } else {
                            "missing"
                        },
                        if doctor.screen_recording {
                            "已授权：可以截图"
                        } else {
                            "未授权：截图会是空的"
                        },
                        if doctor.screen_recording {
                            None
                        } else {
                            Some("系统设置 → 隐私与安全性 → 屏幕录制，勾选 AGI Mizar".to_string())
                        },
                    ));
                }
                Err(error) => {
                    items.push(item(
                        "cua-mcp-doctor",
                        "cua-mcp doctor 可执行性",
                        if version_supported && cua_mcp_present {
                            "missing"
                        } else {
                            "unknown"
                        },
                        error,
                        None,
                    ));
                    items.push(item(
                        "accessibility",
                        "辅助功能权限",
                        "unknown",
                        "cua-mcp doctor 未能运行，无法检查",
                        None,
                    ));
                    items.push(item(
                        "screen",
                        "屏幕录制权限",
                        "unknown",
                        "cua-mcp doctor 未能运行，无法检查",
                        None,
                    ));
                }
            }

            #[cfg(target_os = "macos")]
            {
                // Runtime state, not prerequisites: these say whether the managed
                // half is actually prepared right now. `set_enabled` deliberately
                // ignores them while it is still preparing.
                let wanted = core.preferences_tool_prefs().computer_use;
                let broker_running = core.computer_use().status().listener_running;
                items.push(item(
                    "broker",
                    "Computer Use broker",
                    if broker_running || !wanted {
                        "ok"
                    } else {
                        "missing"
                    },
                    if broker_running {
                        "broker 正在监听本机 UDS".to_string()
                    } else if wanted {
                        "开关已开，但 broker 没有运行".to_string()
                    } else {
                        "开关关闭；broker 未启动".to_string()
                    },
                    (wanted && !broker_running)
                        .then(|| "关闭再打开 computer use 开关，让应用重新准备".to_string()),
                ));

                let home = agi_platform::dsh_home();
                match crate::computer_use_enrollment::resolve_dsh_profile(&home, None) {
                    Ok(profile) => {
                        let name = profile
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or("(unknown)")
                            .to_string();
                        items.push(item(
                            "dsh-profile",
                            "DSH profile",
                            "ok",
                            format!("{name}（{}）", profile.display()),
                            None,
                        ));
                        match crate::computer_use_enrollment::current_dsh_enrollment_id(&profile) {
                            Ok(Some(id)) => {
                                // Enabling may have migrated the retired direct
                                // kernel entry; the managed block records which
                                // IDs, so the row can keep saying so.
                                let migrated =
                                    crate::computer_use_enrollment::migrated_legacy_entries(
                                        &profile,
                                    )
                                    .unwrap_or_default();
                                let migration = if migrated.is_empty() {
                                    String::new()
                                } else {
                                    format!("；已移除旧直连条目：{}", migrated.join("、"))
                                };
                                items.push(item(
                                    "dsh-enrollment",
                                    "DSH 托管条目",
                                    "ok",
                                    if wanted {
                                        format!("已写入 profile `{name}`（{id}）{migration}")
                                    } else {
                                        format!("profile `{name}` 里已有托管条目；开关关闭时保持现状{migration}")
                                    },
                                    None,
                                ));
                            }
                            Ok(None) => items.push(item(
                                "dsh-enrollment",
                                "DSH 托管条目",
                                if wanted { "missing" } else { "ok" },
                                if wanted {
                                    format!("开关已开，但 profile `{name}` 里没有托管条目")
                                } else {
                                    format!("开关关闭；profile `{name}` 里没有托管条目")
                                },
                                (wanted).then(|| {
                                    "关闭再打开 computer use 开关，让应用重新写入".to_string()
                                }),
                            )),
                            Err(error) => items.push(item(
                                "dsh-enrollment",
                                "DSH 托管条目",
                                if wanted { "missing" } else { "ok" },
                                error.to_string(),
                                None,
                            )),
                        }
                    }
                    Err(error) => items.push(item(
                        "dsh-profile",
                        "DSH profile",
                        if wanted { "missing" } else { "ok" },
                        if wanted {
                            error.to_string()
                        } else {
                            "开关关闭；未解析 DSH profile".to_string()
                        },
                        wanted.then(|| "先创建或启动一个 DSH profile，再打开开关".to_string()),
                    )),
                }
            }

            if let Some(error) = core.computer_use_last_error() {
                items.push(item(
                    "last-error",
                    "上次启用失败",
                    "missing",
                    error,
                    Some("修复后重新打开 computer use 开关".to_string()),
                ));
            }

            let hint = (!items.iter().all(|item| item.status == "ok")).then(|| {
                "请从已签名且包含内置资源的 AGI Mizar.app 运行；资源缺失时重新安装完整的应用包。"
                    .to_string()
            });
            Ok(report(tool, items, hint))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

#[derive(Deserialize)]
struct Doctor {
    #[serde(default)]
    accessibility: bool,
    #[serde(default, rename = "screenRecording")]
    screen_recording: bool,
    #[serde(default)]
    version: Option<String>,
}

fn run_doctor(kernel: &Path) -> Result<Doctor, String> {
    let output = Command::new(kernel)
        .arg("--doctor")
        .arg("--json")
        .output()
        .map_err(|error| error.to_string())?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(if stderr.trim().is_empty() {
            format!("退出码 {}", output.status)
        } else {
            stderr.trim().to_string()
        });
    }
    serde_json::from_slice::<Doctor>(&output.stdout)
        .map_err(|error| format!("输出无法解析：{error}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Only the unix-only symlink test reaches for `fs` by name.
    #[cfg(unix)]
    use std::fs;
    use tempfile::tempdir;

    /// Reads only: a fresh install lists both tools, with Computer Use's local
    /// preference off even when the feature gate and platform could run it.
    #[test]
    fn the_toolbox_lists_both_tools_and_computer_use_preference_starts_off() {
        let core = Core::new(Vec::new());
        let rows = views(&core);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].id, INTERCONNECT);
        assert!(!rows[0].enabled);
        assert_eq!(rows[1].id, COMPUTER_USE);
        assert!(!rows[1].enabled);
        assert!(!ToolPrefs::default().computer_use);
        if !cfg!(target_os = "macos") {
            assert!(!rows[1].available);
            assert_eq!(rows[1].detail, "目前只在 macOS 上提供");
        }
    }

    /// The per-session shortcut is its own switch: off on a fresh install,
    /// independent of the tool switch, and remembered across launches while the
    /// approvals themselves are not (those live in the window process).
    #[test]
    fn the_session_approval_shortcut_starts_off_and_round_trips() {
        let core = Core::new(Vec::new());
        assert!(!ToolPrefs::default().computer_use_session_approval);
        assert!(!computer_use_session_approval(&core));

        let dir = tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        core.load_preferences(path.clone());

        assert!(set_computer_use_session_approval(&core, true));
        assert!(computer_use_session_approval(&core));
        assert!(
            !set_computer_use_session_approval(&core, true),
            "no-op write"
        );

        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(
            stored.contains("\"computerUseSessionApproval\": true"),
            "{stored}"
        );
        let reloaded = crate::read_preferences(&path).unwrap();
        assert!(reloaded.tools.computer_use_session_approval);
        assert!(!reloaded.tools.computer_use, "the tool switch is unchanged");

        set_computer_use_session_approval(&core, false);
        assert!(!computer_use_session_approval(&core));
        assert!(
            !crate::read_preferences(&path)
                .unwrap()
                .tools
                .computer_use_session_approval
        );

        // A file written before this field existed keeps the shortcut off.
        std::fs::write(&path, r#"{"theme":"system","tools":{"computerUse":true}}"#).unwrap();
        let old = crate::read_preferences(&path).unwrap();
        assert!(old.tools.computer_use);
        assert!(!old.tools.computer_use_session_approval);
    }

    /// The ask-every-call switch is its own setting, and off by default so a
    /// fresh install lets Computer Use act without a dialog per call.
    #[test]
    fn the_ask_each_call_switch_starts_off_and_round_trips() {
        let core = Core::new(Vec::new());
        assert!(!ToolPrefs::default().computer_use_ask_each_call);
        assert!(!computer_use_ask_each_call(&core));

        let dir = tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        core.load_preferences(path.clone());

        assert!(set_computer_use_ask_each_call(&core, true));
        assert!(computer_use_ask_each_call(&core));
        assert!(!set_computer_use_ask_each_call(&core, true), "no-op write");

        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(
            stored.contains("\"computerUseAskEachCall\": true"),
            "{stored}"
        );
        let reloaded = crate::read_preferences(&path).unwrap();
        assert!(reloaded.tools.computer_use_ask_each_call);
        assert!(!reloaded.tools.computer_use, "the tool switch is unchanged");
        assert!(
            !reloaded.tools.computer_use_session_approval,
            "the session shortcut is a separate switch"
        );

        set_computer_use_ask_each_call(&core, false);
        assert!(!computer_use_ask_each_call(&core));
        assert!(
            !crate::read_preferences(&path)
                .unwrap()
                .tools
                .computer_use_ask_each_call
        );

        // A file written before this field existed keeps asking off.
        std::fs::write(&path, r#"{"theme":"system","tools":{"computerUse":true}}"#).unwrap();
        let old = crate::read_preferences(&path).unwrap();
        assert!(old.tools.computer_use);
        assert!(!old.tools.computer_use_ask_each_call);
    }

    /// Per-app decisions are their own durable map: only `always`/`never` are
    /// accepted, an older file reads as empty, and clearing one bundle leaves
    /// every other decision alone.
    #[test]
    fn the_per_app_approvals_round_trip_and_reject_unknown_levels() {
        let core = Core::new(Vec::new());
        assert!(computer_use_app_approvals(&core).is_empty());

        let dir = tempdir().unwrap();
        let path = dir.path().join("preferences.json");
        core.load_preferences(path.clone());

        assert!(set_computer_use_app_approval(
            &core,
            "com.example.app",
            "always"
        ));
        assert!(
            !set_computer_use_app_approval(&core, "com.example.app", "always"),
            "no-op write"
        );
        assert!(set_computer_use_app_approval(
            &core,
            "com.example.other",
            "never"
        ));
        // Anything but the two levels is ignored, including a blank bundle.
        assert!(!set_computer_use_app_approval(
            &core,
            "com.example.app",
            "session"
        ));
        assert!(!set_computer_use_app_approval(&core, "   ", "always"));
        assert_eq!(
            computer_use_app_approvals(&core)
                .get("com.example.app")
                .map(String::as_str),
            Some("always")
        );

        let stored = std::fs::read_to_string(&path).unwrap();
        assert!(stored.contains("\"computerUseAppApprovals\""), "{stored}");
        assert!(
            stored.contains("\"com.example.app\": \"always\""),
            "{stored}"
        );
        let reloaded = crate::read_preferences(&path).unwrap();
        assert_eq!(
            reloaded
                .tools
                .computer_use_app_approvals
                .get("com.example.other")
                .map(String::as_str),
            Some("never")
        );

        assert!(clear_computer_use_app_approval(&core, "com.example.app"));
        assert!(!clear_computer_use_app_approval(&core, "com.example.app"));
        let remaining = computer_use_app_approvals(&core);
        assert!(!remaining.contains_key("com.example.app"));
        assert_eq!(
            remaining.get("com.example.other").map(String::as_str),
            Some("never")
        );

        // A file written before this field existed reads as an empty map.
        std::fs::write(
            &path,
            r#"{"theme":"system","tools":{"computerUse":true,"computerUseAskEachCall":true}}"#,
        )
        .unwrap();
        let old = crate::read_preferences(&path).unwrap();
        assert!(old.tools.computer_use_ask_each_call);
        assert!(old.tools.computer_use_app_approvals.is_empty());
    }

    #[test]
    fn rollback_gate_accepts_only_the_exact_string_one() {
        assert!(computer_use_rollback_disabled(Some("1")));
        for value in ["", "0", "01", "true", " 1", "1 "] {
            assert!(
                !computer_use_rollback_disabled(Some(value)),
                "{value:?} must not force Computer Use off"
            );
        }
        assert!(!computer_use_rollback_disabled(None));
    }

    #[test]
    fn macos_version_parser_requires_14_or_newer() {
        assert_eq!(macos_major_version("14"), Some(14));
        assert_eq!(macos_major_version("14.7.1"), Some(14));
        assert_eq!(macos_major_version(" 15.0\n"), Some(15));
        assert_eq!(macos_major_version(""), None);
        assert_eq!(macos_major_version("14beta"), None);

        assert!(!macos_version_supports_computer_use("13.6.9"));
        assert!(macos_version_supports_computer_use("14"));
        assert!(macos_version_supports_computer_use("15.0"));
    }

    #[test]
    fn availability_requires_macos_14_and_a_non_rollback_build() {
        assert!(!computer_use_available_for(false, true, true));
        assert!(!computer_use_available_for(true, false, true));
        assert!(!computer_use_available_for(true, true, false));
        assert!(computer_use_available_for(true, true, true));
    }

    /// (a) No environment variable at all: macOS 14+ with the switch on means
    /// the gate is open. The switch is applied by `views`, not by this struct.
    #[test]
    fn the_gate_opens_with_only_the_toolbox_switch_on_macos_14() {
        let availability = ComputerUseAvailability {
            platform_is_macos: true,
            macos_version_supported: true,
            rollback_disabled: false,
        };
        assert!(availability.available());
    }

    /// (b) The explicit rollback switch turns the same machine off.
    #[test]
    fn the_rollback_switch_keeps_the_tool_unavailable() {
        let availability = ComputerUseAvailability {
            platform_is_macos: true,
            macos_version_supported: true,
            rollback_disabled: true,
        };
        assert!(!availability.available());
        assert_eq!(
            availability.unavailable_detail(),
            "已被回滚开关 AGI_MIZAR_COMPUTER_USE_PARITY_DISABLED=1 强制关闭"
        );
    }

    #[test]
    fn package_resource_basenames_cannot_inject_paths() {
        let exe = Path::new("/Applications/AGI Mizar.app/Contents/MacOS/AGI Mizar");
        for invalid in [
            "",
            ".",
            "..",
            "../cua-mcp",
            "dir/cua-mcp",
            r"dir\cua-mcp",
            "/tmp/cua-mcp",
            "nul\0name",
        ] {
            assert!(
                packaged_resource_path(exe, invalid).is_err(),
                "{invalid:?} must be rejected"
            );
        }
    }

    #[test]
    // The strict layout is a macOS `.app` bundle: `/Applications/...` only reads
    // as an absolute path on unix, and Windows never looks resources up this way.
    #[cfg(unix)]
    fn packaged_resources_use_only_the_strict_app_bundle_layout() {
        let exe = Path::new("/Applications/AGI Mizar.app/Contents/MacOS/AGI Mizar");
        assert_eq!(
            packaged_resource_path(exe, CUA_MCP_RESOURCE).unwrap(),
            PathBuf::from("/Applications/AGI Mizar.app/Contents/Resources/cua-mcp")
        );
        let resources = packaged_computer_use_resources(exe).unwrap();
        assert_eq!(
            resources.cua_mcp,
            PathBuf::from("/Applications/AGI Mizar.app/Contents/Resources/cua-mcp")
        );
        assert_eq!(
            resources.bridge,
            PathBuf::from("/Applications/AGI Mizar.app/Contents/Resources/agi-cua-bridge")
        );
        assert_eq!(
            resources.dsh_adapter_module,
            PathBuf::from(
                "/Applications/AGI Mizar.app/Contents/Resources/dsh-mizar/lib/computer-use.js"
            )
        );

        for invalid_exe in [
            Path::new("AGI Mizar.app/Contents/MacOS/AGI Mizar"),
            Path::new("/Applications/AGI Mizar.app/Contents/Resources/cua-mcp"),
            Path::new("/Applications/AGI Mizar.app/Contents/MacOS/../Resources/cua-mcp"),
            Path::new("/Applications/AGI Mizar/Contents/MacOS/AGI Mizar"),
        ] {
            assert!(
                packaged_resource_path(invalid_exe, CUA_MCP_RESOURCE).is_err(),
                "{} must be rejected",
                invalid_exe.display()
            );
        }

        for invalid_resource in [
            "",
            ".",
            "../computer-use.js",
            "dsh-mizar/../computer-use.js",
            "/dsh-mizar/lib/computer-use.js",
            r"dsh-mizar\lib\computer-use.js",
            "nul\0name",
        ] {
            assert!(
                packaged_relative_resource_path(exe, invalid_resource).is_err(),
                "{invalid_resource:?} must be rejected"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn packaged_resources_reject_symlinks_that_escape_resources() {
        use std::os::unix::fs::symlink;

        let dir = tempdir().unwrap();
        let app = dir.path().join("AGI Mizar.app");
        let macos = app.join("Contents/MacOS");
        let resources = app.join("Contents/Resources");
        fs::create_dir_all(&macos).unwrap();
        fs::create_dir_all(&resources).unwrap();
        let exe = macos.join("AGI Mizar");
        fs::write(&exe, b"app").unwrap();
        let outside = dir.path().join("outside-cua-mcp");
        fs::write(&outside, b"outside").unwrap();
        symlink(&outside, resources.join(CUA_MCP_RESOURCE)).unwrap();

        let error = packaged_resource_path(&exe, CUA_MCP_RESOURCE).unwrap_err();
        assert!(error.contains("逃逸"), "{error}");
    }

    #[test]
    fn unknown_dependency_status_prevents_an_ok_report() {
        let report = report(
            COMPUTER_USE,
            vec![item("screen", "屏幕录制权限", "unknown", "无法检查", None)],
            None,
        );
        assert!(!report.ok);
        assert_eq!(report.summary, "1 项需要处理");
    }

    #[test]
    fn non_macos_check_preserves_the_unavailable_copy() {
        if cfg!(target_os = "macos") {
            return;
        }
        let core = Core::new(Vec::new());
        let report = check(&core, COMPUTER_USE).unwrap();
        assert!(!report.ok);
        assert_eq!(report.items.len(), 1);
        assert_eq!(report.items[0].id, "platform");
        assert_eq!(
            report.items[0].detail,
            "computer use 依赖 macOS 的辅助功能与屏幕捕获，本平台没有实现"
        );
    }

    /// The toolbox's "打开系统设置" needs a pane to open, and only for the tool
    /// whose permission lives in one.
    #[test]
    fn only_computer_use_has_a_system_pane() {
        if cfg!(target_os = "macos") {
            let first = permission_pane(COMPUTER_USE, None).expect("macOS has a privacy pane");
            assert!(first.contains("Privacy_Accessibility"));
            let screen =
                permission_pane(COMPUTER_USE, Some("screen")).expect("screen has its own pane");
            assert!(screen.contains("Privacy_ScreenCapture"));
            let accessibility =
                permission_pane(COMPUTER_USE, Some("accessibility")).expect("explicit id");
            assert!(accessibility.contains("Privacy_Accessibility"));
        }
        assert!(permission_pane(INTERCONNECT, None).is_none());
        assert!(permission_pane("printer", None).is_none());
    }

    #[tokio::test]
    async fn an_unknown_tool_is_rejected_without_touching_preferences() {
        let core = Core::new(Vec::new());
        assert!(set_enabled(&core, "printer", true).await.is_err());
        assert!(check(&core, "printer").is_err());
    }

    #[tokio::test]
    async fn ensure_rejects_an_unknown_tool() {
        let core = Core::new(Vec::new());
        assert!(ensure(&core, "printer").await.is_err());
    }

    /// (c) A setup step that fails must leave the switch off and put the real
    /// reason where the toolbox row can show it.
    #[tokio::test]
    async fn a_failed_setup_rolls_the_switch_back_and_keeps_the_reason() {
        if !computer_use_available() {
            return;
        }
        let core = Core::new(Vec::new());
        let setup: ComputerUseSetupHook =
            Arc::new(|| Box::pin(async { Err::<String, String>("doctor 未通过".to_string()) }));
        core.set_computer_use_hooks(Some(setup), None, None);

        let error = set_enabled(&core, COMPUTER_USE, true).await.unwrap_err();
        assert!(error.contains("doctor 未通过"), "{error}");
        assert!(!core.preferences_tool_prefs().computer_use);
        let row = views(&core)
            .into_iter()
            .find(|row| row.id == COMPUTER_USE)
            .unwrap();
        assert!(!row.enabled);
        assert!(row.detail.contains("doctor 未通过"), "{}", row.detail);
    }

    /// A successful setup leaves the switch on and clears a previous failure.
    #[tokio::test]
    async fn a_successful_setup_keeps_the_switch_on_and_clears_the_error() {
        if !computer_use_available() {
            return;
        }
        let core = Core::new(Vec::new());
        core.set_computer_use_last_error(Some("old failure".to_string()));
        let setup: ComputerUseSetupHook =
            Arc::new(|| Box::pin(async { Ok("准备完成".to_string()) }));
        core.set_computer_use_hooks(Some(setup), None, None);

        set_enabled(&core, COMPUTER_USE, true).await.unwrap();
        assert!(core.preferences_tool_prefs().computer_use);
        assert!(core.computer_use_last_error().is_none());
        let row = views(&core)
            .into_iter()
            .find(|row| row.id == COMPUTER_USE)
            .unwrap();
        assert!(row.enabled);
        assert_eq!(row.detail, "已开启");
    }

    /// (d) Disabling must call the registered teardown (the piece that revokes
    /// the enrollment and stops the broker), not just write the preference.
    #[tokio::test]
    async fn disabling_calls_the_registered_teardown_hook() {
        if !computer_use_available() {
            return;
        }
        let core = Core::new(Vec::new());
        let setup: ComputerUseSetupHook =
            Arc::new(|| Box::pin(async { Ok("准备完成".to_string()) }));
        let called = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let called_teardown = Arc::clone(&called);
        let teardown: ComputerUseTeardownHook = Arc::new(move || {
            let called = Arc::clone(&called_teardown);
            Box::pin(async move {
                called.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(String::new())
            })
        });
        core.set_computer_use_hooks(Some(setup), Some(teardown), None);

        set_enabled(&core, COMPUTER_USE, true).await.unwrap();
        set_enabled(&core, COMPUTER_USE, false).await.unwrap();
        assert!(!core.preferences_tool_prefs().computer_use);
        assert!(called.load(std::sync::atomic::Ordering::SeqCst));
    }

    /// Startup reconciliation must do nothing for a fresh install and must run
    /// the same setup transaction when the switch was left on.
    #[tokio::test]
    async fn startup_reconciliation_only_runs_for_an_enabled_switch() {
        if !computer_use_available() {
            return;
        }
        let core = Core::new(Vec::new());
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let setup_calls = Arc::clone(&calls);
        let setup: ComputerUseSetupHook = Arc::new(move || {
            let calls = Arc::clone(&setup_calls);
            Box::pin(async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok("准备完成".to_string())
            })
        });
        core.set_computer_use_hooks(Some(setup), None, None);

        core.reconcile_computer_use().await.unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 0);

        {
            let mut preferences = core
                .preferences
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            preferences.tools.computer_use = true;
        }
        core.reconcile_computer_use().await.unwrap();
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert!(core.preferences_tool_prefs().computer_use);
    }
}
