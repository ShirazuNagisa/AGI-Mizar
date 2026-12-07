//! Which agent process the operator actually has running.
//!
//! The lamp asks two questions: is the AGI Mizar bridge healthy, and is the
//! agent itself running? The second one is an OS process fact. An adapter
//! cannot infer it from transcripts, and it must not count a process AGI Mizar
//! started for itself: the Codex `app-server` is our child, not evidence that
//! the operator opened Codex.
//!
//! The process table is cached briefly because `bridge_attached` is read on
//! every status publish and every `host.info`. The scan is intentionally
//! conservative: a false "running" would light a lamp for an agent the operator
//! never opened, which is the bug this module exists to prevent.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

const REFRESH: Duration = Duration::from_secs(3);

/// The user-facing process whose presence makes an agent's lamp meaningful.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentProcess {
    Claude,
    Codex,
}

/// Whether the operator-facing process for this agent is running.
pub fn running(agent: AgentProcess) -> bool {
    let entries = entries();
    match agent {
        AgentProcess::Claude => entries.iter().any(is_claude),
        AgentProcess::Codex => entries.iter().any(is_codex),
    }
}

#[derive(Debug)]
struct Entry {
    name: String,
    /// The full argv. The executable's basename alone is not enough: a shebang
    /// script runs as `node /path/claude`, and the hook shim runs as
    /// `agi-mizar-hook claude …`.
    cmd: Vec<String>,
}

struct Cache {
    at: Option<Instant>,
    entries: Arc<Vec<Entry>>,
}

static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

fn entries() -> Arc<Vec<Entry>> {
    let cache = CACHE.get_or_init(|| {
        Mutex::new(Cache {
            at: None,
            entries: Arc::new(Vec::new()),
        })
    });
    let mut guard = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.at.is_some_and(|at| at.elapsed() < REFRESH) {
        return Arc::clone(&guard.entries);
    }
    let scanned = Arc::new(scan());
    *guard = Cache {
        at: Some(Instant::now()),
        entries: Arc::clone(&scanned),
    };
    scanned
}

fn scan() -> Vec<Entry> {
    let mut system = System::new();
    // The default refresh does not fetch argv. Without it a Codex app-server
    // looks like an unidentified `codex` process and lights the lamp.
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
    );
    system
        .processes()
        .values()
        .map(|process| Entry {
            name: process.name().to_string_lossy().into_owned(),
            cmd: process
                .cmd()
                .iter()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
        })
        .collect()
}

fn basename(value: &str) -> String {
    value
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or(value)
        .to_ascii_lowercase()
}

fn is_script_host(name: &str) -> bool {
    matches!(
        name,
        "node"
            | "node.exe"
            | "bun"
            | "bun.exe"
            | "deno"
            | "deno.exe"
            | "sh"
            | "bash"
            | "zsh"
            | "cmd"
            | "cmd.exe"
            | "powershell"
            | "powershell.exe"
            | "pwsh"
            | "pwsh.exe"
    )
}

fn is_agi_own(entry: &Entry) -> bool {
    basename(&entry.name).contains("agi-mizar")
        || entry
            .cmd
            .iter()
            .take(2)
            .any(|arg| basename(arg).contains("agi-mizar"))
}

fn is_claude(entry: &Entry) -> bool {
    if is_agi_own(entry) {
        return false;
    }
    let name = basename(&entry.name);
    if name == "claude" || name == "claude.exe" {
        return true;
    }
    is_script_host(&name)
        && entry
            .cmd
            .iter()
            .any(|arg| matches!(basename(arg).as_str(), "claude" | "claude.exe"))
}

fn is_codex(entry: &Entry) -> bool {
    if is_agi_own(entry) {
        return false;
    }
    // The app-server is the bridge AGI Mizar owns. A user who opened Codex has
    // either the GUI process (`ChatGPT` / `Codex`) or the `codex` CLI; the
    // app-server alone does not say the operator is using the agent.
    if entry
        .cmd
        .iter()
        .any(|arg| arg.eq_ignore_ascii_case("app-server"))
    {
        return false;
    }
    let name = basename(&entry.name);
    if matches!(
        name.as_str(),
        "codex" | "codex.exe" | "chatgpt" | "chatgpt.exe"
    ) {
        return true;
    }
    is_script_host(&name)
        && entry.cmd.iter().any(|arg| {
            matches!(
                basename(arg).as_str(),
                "codex" | "codex.exe" | "chatgpt" | "chatgpt.exe"
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, cmd: &[&str]) -> Entry {
        Entry {
            name: name.to_string(),
            cmd: cmd.iter().map(|arg| arg.to_string()).collect(),
        }
    }

    #[test]
    fn a_claude_binary_or_its_node_script_counts() {
        assert!(is_claude(&entry(
            "claude",
            &["/Users/me/.local/bin/claude"]
        )));
        assert!(is_claude(&entry(
            "node",
            &["node", "/Users/me/.local/bin/claude"]
        )));
        assert!(is_claude(&entry("claude.exe", &["claude.exe"])));
    }

    #[test]
    fn the_hook_shim_is_not_a_claude_process() {
        assert!(!is_claude(&entry(
            "agi-mizar-hook",
            &[
                "/Applications/AGI Mizar.app/Contents/Resources/agi-mizar-hook",
                "claude",
                "Stop",
            ],
        )));
        assert!(!is_claude(&entry(
            "node",
            &[
                "node",
                "/Applications/AGI Mizar.app/.../agi-mizar-hook",
                "claude"
            ],
        )));
    }

    #[test]
    fn a_codex_gui_or_cli_counts_but_our_app_server_does_not() {
        assert!(is_codex(&entry(
            "ChatGPT",
            &["/Applications/ChatGPT.app/Contents/MacOS/ChatGPT"],
        )));
        assert!(is_codex(&entry("codex", &["codex"])));
        assert!(is_codex(&entry(
            "node",
            &["node", "/Users/me/.local/bin/codex"],
        )));
        assert!(!is_codex(&entry("codex", &["codex", "app-server"])));
        assert!(!is_codex(&entry(
            "codex",
            &[
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex",
                "app-server",
            ],
        )));
        assert!(!is_codex(&entry(
            "agi-mizar-hook",
            &["agi-mizar-hook", "codex", "Notification"],
        )));
    }

    #[test]
    fn codex_and_claude_do_not_claim_each_other() {
        assert!(!is_codex(&entry("claude", &["claude"])));
        assert!(!is_claude(&entry("ChatGPT", &["ChatGPT"])));
    }
}
