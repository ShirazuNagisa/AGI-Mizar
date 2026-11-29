//! Prepare the opt-in DSH MCP entry for the Computer Use bridge.
//!
//! This module only edits a profile supplied by the caller. It never discovers
//! profiles by itself, starts DSH, or calls its live API. The broker remains the
//! approval and control-state owner; DSH turn boundaries are not yet proven.
//!
//! Enabling also migrates the retired direct Computer Use kernel entry. Older
//! builds told the operator to delete it by hand, which breaks the "flip the
//! switch and it works" promise. The migration is deliberately conservative:
//! it only removes an `insert:` list entry whose `id:` is one of
//! [`DSH_COMPUTER_USE_LEGACY_ENTRY_IDS`], never restores it on teardown (that
//! kernel is retired and its approval flow is gone), and fails closed without
//! touching the profile when the backup, the parse, or the post-delete check
//! fails.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::ops::Range;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DSH_COMPUTER_USE_SERVER_NAME: &str = "agi_mizar_computer_use";
pub const DSH_COMPUTER_USE_ENTRY_ID: &str = "mcp-agi-mizar-computer-use";
pub const DSH_COMPUTER_USE_LEGACY_ENTRY_ID: &str = "mcp-cua-kernel";
/// Every historical direct-kernel entry ID this module may remove.
///
/// Anything outside this exact list is somebody else's entry and is never
/// deleted. ChatGPT.app's profile entries (`@oai/*`, `cua_node`, `node_repl`,
/// `SKY_CUA_SERVICE_PATH`) never use these IDs, and a candidate entry that
/// mentions one of those markers is rejected instead of removed.
pub const DSH_COMPUTER_USE_LEGACY_ENTRY_IDS: [&str; 3] =
    [DSH_COMPUTER_USE_LEGACY_ENTRY_ID, "mcp-cua", "cua-kernel"];
pub const DSH_TURN_BOUNDARY_PROVEN: bool = false;

const BEGIN_MARKER: &str = "# BEGIN AGI MIZAR COMPUTER USE MCP (managed)";
const END_MARKER: &str = "# END AGI MIZAR COMPUTER USE MCP (managed)";
const MIGRATION_NOTE_PREFIX: &str = "# migrated-legacy: ";
const EMPTY_LIST_SOURCE_PREFIX: &str = "# replaced-top-level-empty-list: ";
const PATCH_FILE: &str = "cordis.patch.yml";
const DSH_COMPUTER_USE_ADAPTER_NAME: &str = "dsh-mizar/computer-use";
const DSH_COMPUTER_USE_TOOL_CALL_TIMEOUT_MS: u64 = 120_000;
/// Names owned by ChatGPT.app's own MCP profile. A legacy-ID entry that
/// references one of these is ambiguous, so it is never auto-deleted.
const PROTECTED_ENTRY_MARKERS: [&str; 4] =
    ["@oai/", "cua_node", "node_repl", "SKY_CUA_SERVICE_PATH"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DshEnrollmentError {
    ProfileMissing(String),
    ConfigMissing(String),
    ConfigIo(String),
    NonStandardConfig(String),
    ManagedBlockConflict(String),
    LegacyDirectEntry(String),
    BridgeUnavailable(String),
    AdapterUnavailable(String),
    InvalidUdsPath(String),
    InvalidEnrollmentId(String),
    ExternalEdit(String),
    WriteFailed(String),
}

impl fmt::Display for DshEnrollmentError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ProfileMissing(detail) => {
                write!(formatter, "DSH profile is unavailable: {detail}")
            }
            Self::ConfigMissing(detail) => {
                write!(formatter, "DSH profile config is unavailable: {detail}")
            }
            Self::ConfigIo(detail) => write!(formatter, "DSH config I/O failed: {detail}"),
            Self::NonStandardConfig(detail) => {
                write!(
                    formatter,
                    "DSH config is not a standard top-level patch: {detail}"
                )
            }
            Self::ManagedBlockConflict(detail) => {
                write!(
                    formatter,
                    "DSH Computer Use managed block conflict: {detail}"
                )
            }
            Self::LegacyDirectEntry(detail) => {
                write!(
                    formatter,
                    "DSH has a legacy direct Computer Use entry: {detail}"
                )
            }
            Self::BridgeUnavailable(detail) => {
                write!(formatter, "Computer Use bridge is unavailable: {detail}")
            }
            Self::AdapterUnavailable(detail) => {
                write!(
                    formatter,
                    "DSH Computer Use adapter is unavailable: {detail}"
                )
            }
            Self::InvalidUdsPath(detail) => write!(formatter, "invalid Computer Use UDS: {detail}"),
            Self::InvalidEnrollmentId(detail) => {
                write!(formatter, "invalid Computer Use enrollment ID: {detail}")
            }
            Self::ExternalEdit(detail) => {
                write!(formatter, "DSH config changed during preparation: {detail}")
            }
            Self::WriteFailed(detail) => write!(formatter, "DSH config write failed: {detail}"),
        }
    }
}

impl std::error::Error for DshEnrollmentError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DshEnrollmentResult {
    pub config_path: PathBuf,
    pub enrollment_id: Option<String>,
    pub changed: bool,
    pub backup_path: Option<PathBuf>,
    /// Legacy direct-kernel entry IDs removed by this call, in file order.
    pub removed_legacy_entries: Vec<String>,
}

impl DshEnrollmentResult {
    /// The user-visible sentence for this call, if anything was migrated.
    pub fn detail(&self) -> Option<String> {
        (!self.removed_legacy_entries.is_empty()).then(|| {
            format!(
                "已移除旧直连条目：{}（旧内核已退役，停用时不会恢复）",
                self.removed_legacy_entries.join("、")
            )
        })
    }
}

pub fn resolve_dsh_profile(
    dsh_home: &Path,
    selected_profile: Option<&str>,
) -> Result<PathBuf, DshEnrollmentError> {
    let selected = selected_profile
        .map(str::to_owned)
        .or_else(|| std::env::var("DSH_PROFILE").ok())
        .filter(|name| !name.trim().is_empty());
    resolve_dsh_profile_ignoring_env(dsh_home, selected.as_deref())
}

/// The pure half of [`resolve_dsh_profile`].
///
/// Tests use this so a `DSH_PROFILE` inherited from the harness cannot decide
/// which temporary profile is "the default".
fn resolve_dsh_profile_ignoring_env(
    dsh_home: &Path,
    selected: Option<&str>,
) -> Result<PathBuf, DshEnrollmentError> {
    let profiles = dsh_home.join("profiles");
    if let Some(name) = selected {
        validate_profile_name(name)?;
        let profile = profiles.join(name);
        require_profile(&profile)?;
        return Ok(profile);
    }

    let desktop = profiles.join("desktop");
    if desktop.join(PATCH_FILE).is_file() {
        return Ok(desktop);
    }

    let mut candidates = Vec::new();
    if let Ok(entries) = fs::read_dir(&profiles) {
        for entry in entries.flatten() {
            let path = entry.path();
            let patch = path.join(PATCH_FILE);
            if !patch.is_file() {
                continue;
            }
            let modified = fs::metadata(&patch)
                .and_then(|metadata| metadata.modified())
                .unwrap_or(UNIX_EPOCH);
            candidates.push((
                modified,
                entry.file_name().to_string_lossy().to_string(),
                path,
            ));
        }
    }
    // "the one profile" or "the one DSH was most recently using". The desktop
    // profile already won above when it exists, so this only decides between
    // named profiles: newest patch file first, name as a stable tie-breaker.
    candidates.sort_by(|left, right| right.0.cmp(&left.0).then_with(|| left.1.cmp(&right.1)));
    match candidates.as_slice() {
        [] => Err(DshEnrollmentError::ProfileMissing(format!(
            "no profile with {PATCH_FILE} under {}",
            profiles.display()
        ))),
        [newest, ..] => Ok(newest.2.clone()),
    }
}

/// Remove our managed entry from every profile that still has one.
///
/// Disabling must not depend on the default-profile resolver: the profile the
/// operator last connected may not be the one DSH would pick today, and a stale
/// entry in another profile is still a live MCP client. A profile that has no
/// managed entry is left untouched, so this is idempotent.
///
/// Teardown deliberately does **not** restore the legacy direct-kernel entries
/// that enabling migrated away: that kernel is retired and its approval flow is
/// gone, so putting it back would recreate the failure the switch just fixed.
/// The teardown report says so explicitly.
pub fn disable_all_dsh_computer_use(
    dsh_home: &Path,
) -> Result<Vec<DshEnrollmentResult>, DshEnrollmentError> {
    let profiles = dsh_home.join("profiles");
    let mut removed = Vec::new();
    let Ok(entries) = fs::read_dir(&profiles) else {
        return Ok(removed);
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_dir() || !path.join(PATCH_FILE).is_file() {
            continue;
        }
        let present = current_dsh_enrollment_id(&path)?;
        if present.is_none() {
            continue;
        }
        let result = disable_dsh_computer_use(&path)?;
        if result.changed {
            removed.push(result);
        }
    }
    Ok(removed)
}

pub fn enable_dsh_computer_use(
    profile_dir: &Path,
    bridge_path: &Path,
    uds_path: &Path,
    requested_enrollment_id: Option<&str>,
) -> Result<DshEnrollmentResult, DshEnrollmentError> {
    enable_dsh_computer_use_with_endpoint(
        profile_dir,
        bridge_path,
        uds_path,
        requested_enrollment_id,
        &crate::endpoint::default_endpoint_path(),
    )
}

fn enable_dsh_computer_use_with_endpoint(
    profile_dir: &Path,
    bridge_path: &Path,
    uds_path: &Path,
    requested_enrollment_id: Option<&str>,
    endpoint_file: &Path,
) -> Result<DshEnrollmentResult, DshEnrollmentError> {
    require_profile(profile_dir)?;
    validate_bridge(bridge_path)?;
    let adapter_module = adapter_module_for_bridge(bridge_path)?;
    validate_adapter_module(&adapter_module)?;
    validate_uds(uds_path)?;
    let config_path = profile_dir.join(PATCH_FILE);
    with_config_lock(&config_path, || {
        let before = read_config(&config_path)?;
        validate_patch_shape(&before)?;

        let lines: Vec<&str> = before.lines().collect();
        let managed = managed_block(&lines)?;
        let current_id = managed
            .as_ref()
            .map(|block| managed_enrollment_id(block))
            .transpose()?
            .flatten();
        if let (Some(current), Some(requested)) = (current_id.as_deref(), requested_enrollment_id) {
            if current != requested {
                return Err(DshEnrollmentError::ManagedBlockConflict(format!(
                    "stable enrollment ID is {current}, not {requested}"
                )));
            }
        }
        let enrollment_id = current_id
            .or_else(|| requested_enrollment_id.map(str::to_owned))
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string());
        validate_enrollment_id(&enrollment_id)?;

        let mut migrated_entries = managed
            .as_deref()
            .map(managed_migration_ids)
            .unwrap_or_default();
        let mut empty_list_line_ending =
            managed.as_deref().and_then(managed_empty_list_line_ending);
        let (anchor, migration_input) = if managed.is_some() {
            let range = managed_block_byte_range(&before).ok_or_else(|| {
                DshEnrollmentError::ManagedBlockConflict(
                    "managed block markers could not be located for replacement".to_string(),
                )
            })?;
            let newline = preferred_newline(&before);
            let anchor = format!(
                "# __AGI_MIZAR_COMPUTER_USE_ANCHOR_{}__{newline}",
                uuid::Uuid::new_v4().simple()
            );
            let mut input = before.clone();
            input.replace_range(range, &anchor);
            (Some(anchor), input)
        } else if let Some(range) = standalone_empty_list_byte_range(&before) {
            let newline = preferred_newline(&before);
            let anchor = format!(
                "# __AGI_MIZAR_COMPUTER_USE_ANCHOR_{}__{newline}",
                uuid::Uuid::new_v4().simple()
            );
            let mut input = before.clone();
            empty_list_line_ending = Some(line_ending(&before[range.clone()]));
            input.replace_range(range, &anchor);
            (Some(anchor), input)
        } else {
            (None, before.clone())
        };
        // Remove the retired direct-kernel entry before writing our block. The
        // plan is computed entirely in memory first: a parse or verification
        // failure aborts here, with the profile still byte-identical.
        let (migrated_text, removed_now) = plan_legacy_migration(&migration_input)?;
        reject_unmanaged_computer_use_entry(&migrated_text)?;
        for id in &removed_now {
            if !migrated_entries.contains(id) {
                migrated_entries.push(id.clone());
            }
        }
        let after = if let Some(anchor) = anchor {
            replace_managed_anchor(
                &migrated_text,
                &anchor,
                &managed_block_text(
                    bridge_path,
                    uds_path,
                    endpoint_file,
                    &adapter_module,
                    &enrollment_id,
                    &migrated_entries,
                    preferred_newline(&before),
                    empty_list_line_ending,
                )?,
            )?
        } else {
            append_managed_block(
                &migrated_text,
                bridge_path,
                uds_path,
                endpoint_file,
                &adapter_module,
                &enrollment_id,
                &migrated_entries,
                empty_list_line_ending,
            )?
        };
        let (changed, backup_path) = if after == before {
            (false, None)
        } else {
            let backup = write_with_backup(&config_path, &before, &after)?;
            verify_written(&config_path, &before, &after)?;
            (true, Some(backup))
        };
        Ok(DshEnrollmentResult {
            config_path: config_path.clone(),
            enrollment_id: Some(enrollment_id),
            changed,
            backup_path,
            removed_legacy_entries: removed_now,
        })
    })
}

pub fn disable_dsh_computer_use(
    profile_dir: &Path,
) -> Result<DshEnrollmentResult, DshEnrollmentError> {
    require_profile(profile_dir)?;
    let config_path = profile_dir.join(PATCH_FILE);
    with_config_lock(&config_path, || {
        let before = read_config(&config_path)?;
        validate_patch_shape(&before)?;
        let lines: Vec<&str> = before.lines().collect();
        let managed = managed_block(&lines)?;
        let enrollment_id = managed
            .as_ref()
            .map(|block| managed_enrollment_id(block))
            .transpose()?
            .flatten();
        let Some(_) = managed else {
            reject_unmanaged_computer_use_entry(&before)?;
            return Ok(DshEnrollmentResult {
                config_path: config_path.clone(),
                enrollment_id: None,
                changed: false,
                backup_path: None,
                removed_legacy_entries: Vec::new(),
            });
        };
        let after = remove_managed_block(&before);
        validate_patch_shape(&after)?;
        let backup = write_with_backup(&config_path, &before, &after)?;
        Ok(DshEnrollmentResult {
            config_path: config_path.clone(),
            enrollment_id,
            changed: true,
            backup_path: Some(backup),
            removed_legacy_entries: Vec::new(),
        })
    })
}

pub fn current_dsh_enrollment_id(profile_dir: &Path) -> Result<Option<String>, DshEnrollmentError> {
    require_profile(profile_dir)?;
    let config_path = profile_dir.join(PATCH_FILE);
    let text = read_config(&config_path)?;
    validate_patch_shape(&text)?;
    let lines: Vec<&str> = text.lines().collect();
    let managed = managed_block(&lines)?;
    if managed.is_none() {
        reject_unmanaged_computer_use_entry(&text)?;
    }
    managed
        .as_ref()
        .map(|block| managed_enrollment_id(block))
        .transpose()
        .map(Option::flatten)
}

fn validate_profile_name(name: &str) -> Result<(), DshEnrollmentError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || Path::new(name).components().count() != 1
    {
        return Err(DshEnrollmentError::ProfileMissing(format!(
            "unsafe profile name {name:?}"
        )));
    }
    Ok(())
}

fn require_profile(profile_dir: &Path) -> Result<(), DshEnrollmentError> {
    if !profile_dir.is_dir() {
        return Err(DshEnrollmentError::ProfileMissing(
            profile_dir.display().to_string(),
        ));
    }
    if !profile_dir.join(PATCH_FILE).is_file() {
        return Err(DshEnrollmentError::ConfigMissing(
            profile_dir.join(PATCH_FILE).display().to_string(),
        ));
    }
    Ok(())
}

fn read_config(path: &Path) -> Result<String, DshEnrollmentError> {
    let bytes = fs::read(path).map_err(|error| {
        DshEnrollmentError::ConfigIo(format!("reading {}: {error}", path.display()))
    })?;
    if bytes.contains(&0) {
        return Err(DshEnrollmentError::NonStandardConfig(
            "config contains a NUL byte".to_string(),
        ));
    }
    String::from_utf8(bytes).map_err(|error| {
        DshEnrollmentError::NonStandardConfig(format!("config is not UTF-8: {error}"))
    })
}

fn validate_patch_shape(text: &str) -> Result<(), DshEnrollmentError> {
    let mut saw_item = false;
    let mut saw_empty_list = false;
    for (index, line) in text.lines().enumerate() {
        if line.contains('\t') {
            return Err(DshEnrollmentError::NonStandardConfig(format!(
                "line {} contains a tab",
                index + 1
            )));
        }
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed == "---" || trimmed == "..." {
            continue;
        }
        if line.starts_with(' ') {
            if !saw_item {
                return Err(DshEnrollmentError::NonStandardConfig(format!(
                    "line {} is indented before a top-level list item",
                    index + 1
                )));
            }
            continue;
        }
        if trimmed == "-" || trimmed.starts_with("- ") {
            if saw_empty_list {
                return Err(DshEnrollmentError::NonStandardConfig(format!(
                    "line {} is adjacent to a standalone empty patch list",
                    index + 1
                )));
            }
            saw_item = true;
            continue;
        }
        if trimmed == "[]" {
            if saw_item || saw_empty_list {
                return Err(DshEnrollmentError::NonStandardConfig(format!(
                    "line {} is not a standalone empty patch list",
                    index + 1
                )));
            }
            saw_empty_list = true;
            continue;
        }
        return Err(DshEnrollmentError::NonStandardConfig(format!(
            "line {} is not a top-level patch list item",
            index + 1
        )));
    }
    Ok(())
}

/// Remove the retired direct Computer Use kernel entries from a patch file.
///
/// The plan is computed in memory and verified before the caller writes
/// anything. Only an `insert:` list entry whose direct `id:` is one of
/// [`DSH_COMPUTER_USE_LEGACY_ENTRY_IDS`] is removed; every other line is kept
/// byte-for-byte. When the removed entry was the only content of its top-level
/// `- insert:` block, the now-empty block scaffolding is removed too (an empty
/// `- insert:` is not a valid patch item). An entry that appears anywhere else
/// -- `append:`, `replace:`, or a top-level `id:` -- is not auto-migrated and
/// fails closed with [`DshEnrollmentError::LegacyDirectEntry`].
fn plan_legacy_migration(text: &str) -> Result<(String, Vec<String>), DshEnrollmentError> {
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let items = patch_items(&lines);
    let entries = legacy_entries(&lines, &items)?;
    if entries.is_empty() {
        return Ok((text.to_string(), Vec::new()));
    }

    let mut removals: Vec<Range<usize>> =
        entries.iter().map(|entry| entry.start..entry.end).collect();
    let mut item_starts: Vec<usize> = entries.iter().map(|entry| entry.item_start).collect();
    item_starts.dedup();
    item_starts.sort_unstable();

    for item_start in item_starts {
        let Some(entry) = entries.iter().find(|entry| entry.item_start == item_start) else {
            continue;
        };
        // Other entries in the same block are kept; the scaffolding may only
        // disappear when nothing indented survives under `- insert:`.
        let remaining = (item_start + 1..entry.item_content_end).any(|index| {
            !removals.iter().any(|range| range.contains(&index))
                && is_meaningful(lines[index])
                && indent_of(lines[index]) > 0
        });
        if !remaining {
            removals.push(item_start..entry.item_content_end);
        }
    }

    let merged = merge_ranges(removals);
    let after = without_ranges(&lines, &merged);
    validate_migration(text, &after, &lines, &merged)?;

    let mut removed: Vec<String> = Vec::new();
    for entry in &entries {
        if !removed.contains(&entry.id) {
            removed.push(entry.id.clone());
        }
    }
    Ok((after, removed))
}

/// Re-read the retired-entry scan without removing anything.
fn legacy_entries(
    lines: &[&str],
    items: &[PatchItem],
) -> Result<Vec<LegacyEntry>, DshEnrollmentError> {
    let mut entries = Vec::new();
    let mut claimed: Vec<Range<usize>> = Vec::new();
    for item in items {
        if patch_operation(lines[item.start]) != "insert" {
            continue;
        }
        let content_end = item_content_end(lines, item.start, item.end);
        let Some(entry_indent) = nested_entry_indent(lines, item.start + 1, content_end) else {
            continue;
        };
        for (start, end) in nested_entry_ranges(lines, item.start + 1, content_end, entry_indent) {
            let Some(id) = entry_id(lines, start, end, entry_indent) else {
                continue;
            };
            if !DSH_COMPUTER_USE_LEGACY_ENTRY_IDS.contains(&id.as_str()) {
                continue;
            }
            if entry_has_protected_marker(lines, start, end) {
                return Err(DshEnrollmentError::ManagedBlockConflict(format!(
                    "legacy entry {id} also references ChatGPT-owned names; refusing to remove it automatically"
                )));
            }
            entries.push(LegacyEntry {
                id,
                start,
                end,
                item_start: item.start,
                item_content_end: content_end,
            });
            claimed.push(start..end);
        }
    }

    // A retired ID outside the removable shape cannot be migrated safely:
    // removing it would be guesswork, keeping it would leave two writers.
    for (index, line) in lines.iter().enumerate() {
        if claimed.iter().any(|range| range.contains(&index)) {
            continue;
        }
        if let Some(id) = legacy_id_on_line(line) {
            return Err(DshEnrollmentError::LegacyDirectEntry(format!(
                "旧直连条目 {id} 不在可自动迁移的 insert 列表中；请手工删除该条目后再启用"
            )));
        }
    }
    Ok(entries)
}

/// Verify that a migration plan only deleted what it claimed to delete.
fn validate_migration(
    before: &str,
    after: &str,
    before_lines: &[&str],
    removals: &[Range<usize>],
) -> Result<(), DshEnrollmentError> {
    validate_patch_shape(after)?;

    let after_lines: Vec<&str> = after.split_inclusive('\n').collect();
    let items = patch_items(&after_lines);
    if !legacy_entries(&after_lines, &items)?.is_empty() {
        return Err(DshEnrollmentError::LegacyDirectEntry(
            "旧直连条目在迁移后仍然存在；已放弃写入".to_string(),
        ));
    }

    // Anything that is not removed must still be there, in the same order.
    // This is the strongest cheap check that the byte ranges were right.
    let kept: String = without_ranges(before_lines, removals);
    if kept != after {
        return Err(DshEnrollmentError::WriteFailed(
            "迁移后的内容与预计删除范围不一致；已放弃写入".to_string(),
        ));
    }

    // ChatGPT.app's entries are never allowed to disappear.
    let protected_before = protected_lines(before);
    let protected_after = protected_lines(after);
    if protected_before != protected_after {
        return Err(DshEnrollmentError::ManagedBlockConflict(
            "迁移会影响 ChatGPT 自己的 MCP 条目；已放弃写入".to_string(),
        ));
    }
    Ok(())
}

fn protected_lines(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| {
            PROTECTED_ENTRY_MARKERS
                .iter()
                .any(|marker| line.contains(marker))
        })
        .map(|line| line.trim_end().to_string())
        .collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PatchItem {
    start: usize,
    end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyEntry {
    id: String,
    start: usize,
    end: usize,
    item_start: usize,
    item_content_end: usize,
}

fn line_body(line: &str) -> &str {
    line.trim_end_matches('\n').trim_end_matches('\r')
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn is_blank(line: &str) -> bool {
    line.trim().is_empty()
}

fn is_comment(line: &str) -> bool {
    line.trim_start().starts_with('#')
}

fn is_document_marker(line: &str) -> bool {
    let body = line_body(line).trim();
    body == "---" || body == "..."
}

fn is_meaningful(line: &str) -> bool {
    !is_blank(line) && !is_comment(line) && !is_document_marker(line)
}

fn is_top_level_item(line: &str) -> bool {
    let body = line_body(line);
    !body.starts_with(' ') && (body == "-" || body.starts_with("- "))
}

fn standalone_empty_list_byte_range(text: &str) -> Option<Range<usize>> {
    let mut found = None;
    let mut offset = 0;
    for chunk in text.split_inclusive('\n') {
        let end = offset + chunk.len();
        let body = line_body(chunk);
        if !body.starts_with(' ') && body.trim() == "[]" {
            if found.is_some() {
                return None;
            }
            found = Some(offset..end);
        }
        offset = end;
    }
    found
}

fn line_ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

fn patch_items(lines: &[&str]) -> Vec<PatchItem> {
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| is_top_level_item(line).then_some(index))
        .collect();
    starts
        .iter()
        .enumerate()
        .map(|(position, start)| PatchItem {
            start: *start,
            end: starts.get(position + 1).copied().unwrap_or(lines.len()),
        })
        .collect()
}

fn patch_operation(line: &str) -> &str {
    let body = line_body(line).trim_start();
    let body = body.strip_prefix("- ").unwrap_or(body).trim_start();
    body.split(':').next().unwrap_or(body).trim()
}

fn item_content_end(lines: &[&str], start: usize, end: usize) -> usize {
    let mut content_end = start + 1;
    for (index, line) in lines.iter().enumerate().take(end).skip(start) {
        if is_meaningful(line) {
            content_end = index + 1;
        }
    }
    content_end
}

fn nested_entry_indent(lines: &[&str], from: usize, to: usize) -> Option<usize> {
    lines[from..to]
        .iter()
        .filter(|line| is_meaningful(line))
        .filter(|line| line_body(line).trim_start().starts_with('-'))
        .map(|line| indent_of(line))
        .filter(|indent| *indent > 0)
        .min()
}

fn nested_entry_ranges(
    lines: &[&str],
    from: usize,
    to: usize,
    entry_indent: usize,
) -> Vec<(usize, usize)> {
    let mut ranges = Vec::new();
    let mut index = from;
    while index < to {
        let line = lines[index];
        let body = line_body(line).trim_start();
        let is_entry =
            is_meaningful(line) && indent_of(line) == entry_indent && body.starts_with('-');
        if !is_entry {
            index += 1;
            continue;
        }
        let start = index;
        let mut end = index + 1;
        while end < to {
            let next = lines[end];
            // A non-blank line at or above the entry indentation closes it.
            if !is_blank(next) && indent_of(next) <= entry_indent {
                break;
            }
            end += 1;
        }
        while end > start + 1 && is_blank(lines[end - 1]) {
            end -= 1;
        }
        ranges.push((start, end));
        index = end;
    }
    ranges
}

fn yaml_scalar_after(text: &str, key: &str) -> Option<String> {
    let rest = text.strip_prefix(key)?.trim_start();
    let value = rest.split(" #").next().unwrap_or(rest).trim();
    if value.is_empty() {
        return None;
    }
    if let Some(inner) = value
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    {
        return Some(inner.replace("''", "'"));
    }
    if let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return Some(inner.to_string());
    }
    Some(value.to_string())
}

fn entry_id(lines: &[&str], start: usize, end: usize, entry_indent: usize) -> Option<String> {
    let first = line_body(lines[start]).trim_start();
    let first = first.strip_prefix('-').unwrap_or(first).trim_start();
    if let Some(id) = yaml_scalar_after(first, "id:") {
        return Some(id);
    }
    let field_indent = entry_indent + 2;
    for line in lines.iter().take(end).skip(start + 1) {
        if !is_meaningful(line) || indent_of(line) != field_indent {
            continue;
        }
        if let Some(id) = yaml_scalar_after(line.trim_start(), "id:") {
            return Some(id);
        }
    }
    None
}

fn entry_has_protected_marker(lines: &[&str], start: usize, end: usize) -> bool {
    lines[start..end].iter().any(|line| {
        PROTECTED_ENTRY_MARKERS
            .iter()
            .any(|marker| line.contains(marker))
    })
}

fn legacy_id_on_line(line: &str) -> Option<&'static str> {
    if !is_meaningful(line) {
        return None;
    }
    let value = line_body(line).trim_start();
    let value = value.strip_prefix("- ").unwrap_or(value).trim_start();
    let id = yaml_scalar_after(value, "id:")?;
    DSH_COMPUTER_USE_LEGACY_ENTRY_IDS
        .iter()
        .copied()
        .find(|candidate| *candidate == id)
}

fn merge_ranges(mut ranges: Vec<Range<usize>>) -> Vec<Range<usize>> {
    ranges.sort_by_key(|range| (range.start, range.end));
    let mut merged: Vec<Range<usize>> = Vec::new();
    for range in ranges {
        if let Some(last) = merged.last_mut() {
            if range.start <= last.end {
                last.end = last.end.max(range.end);
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

fn without_ranges(lines: &[&str], ranges: &[Range<usize>]) -> String {
    let mut out = String::new();
    let mut cursor = 0;
    for range in ranges {
        for line in &lines[cursor..range.start] {
            out.push_str(line);
        }
        cursor = range.end;
    }
    for line in &lines[cursor..] {
        out.push_str(line);
    }
    out
}

fn verify_written(path: &Path, before: &str, after: &str) -> Result<(), DshEnrollmentError> {
    let written = fs::read(path).map_err(|error| {
        DshEnrollmentError::WriteFailed(format!("re-reading {}: {error}", path.display()))
    })?;
    if written == after.as_bytes() {
        return Ok(());
    }
    // The post-write check failed. Put the pre-migration bytes back from the
    // backup we already hold in memory and report the failure closed.
    let permissions = fs::metadata(path)
        .map(|metadata| metadata.permissions())
        .map_err(|error| {
            DshEnrollmentError::WriteFailed(format!(
                "re-reading {} metadata: {error}",
                path.display()
            ))
        })?;
    let _ = write_atomic(path, after.as_bytes(), before.as_bytes(), &permissions);
    Err(DshEnrollmentError::WriteFailed(
        "写入后的 cordis.patch.yml 校验失败；已回滚为迁移前内容".to_string(),
    ))
}

fn reject_unmanaged_computer_use_entry(text: &str) -> Result<(), DshEnrollmentError> {
    for line in text.lines() {
        if !is_meaningful(line) || is_comment(line) {
            continue;
        }
        let value = line.trim_start();
        let value = value.strip_prefix("- ").unwrap_or(value);
        let duplicate = yaml_scalar_after(value, "id:")
            .is_some_and(|id| id == DSH_COMPUTER_USE_ENTRY_ID)
            || yaml_scalar_after(value, "serverName:")
                .is_some_and(|server| server == DSH_COMPUTER_USE_SERVER_NAME)
            || yaml_scalar_after(value, "name:")
                .is_some_and(|name| name == DSH_COMPUTER_USE_ADAPTER_NAME);
        if duplicate {
            return Err(DshEnrollmentError::ManagedBlockConflict(
                "an unmanaged Computer Use entry already uses our stable names".to_string(),
            ));
        }
    }
    Ok(())
}

fn managed_block<'a>(lines: &'a [&'a str]) -> Result<Option<String>, DshEnrollmentError> {
    let starts: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| (line.trim_end() == BEGIN_MARKER).then_some(index))
        .collect();
    let ends: Vec<usize> = lines
        .iter()
        .enumerate()
        .filter_map(|(index, line)| (line.trim_end() == END_MARKER).then_some(index))
        .collect();
    match (starts.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([start], [end]) if start < end => Ok(Some(lines[*start..=*end].join("\n"))),
        ([], _) | (_, []) => Err(DshEnrollmentError::ManagedBlockConflict(
            "only one managed block marker is present".to_string(),
        )),
        _ => Err(DshEnrollmentError::ManagedBlockConflict(
            "managed block markers are duplicated".to_string(),
        )),
    }
}

fn managed_enrollment_id(block: &str) -> Result<Option<String>, DshEnrollmentError> {
    let lines: Vec<&str> = block.lines().collect();
    let flat_client_id = lines.iter().find_map(|line| {
        let line = line.trim_start();
        if line.starts_with('#') || line.starts_with('-') {
            return None;
        }
        yaml_scalar_after(line, "clientId:")
    });
    let legacy_client_id = lines.iter().enumerate().find_map(|(index, line)| {
        let marker = yaml_list_scalar(line.trim())?;
        (marker == "--client-id").then(|| {
            lines
                .get(index + 1)
                .and_then(|line| yaml_list_scalar(line.trim()))
        })?
    });
    let id = match (flat_client_id, legacy_client_id) {
        (Some(flat), Some(legacy)) if flat != legacy => {
            return Err(DshEnrollmentError::ManagedBlockConflict(
                "managed block has two different client IDs".to_string(),
            ));
        }
        (Some(id), _) | (_, Some(id)) => id,
        (None, None) => return Ok(None),
    };
    validate_enrollment_id(&id)?;
    Ok(Some(id))
}

fn remove_managed_block(text: &str) -> String {
    let Some(range) = managed_block_byte_range(text) else {
        return text.to_string();
    };
    let empty_list_line_ending = managed_empty_list_line_ending(&text[range.clone()]);
    let mut out = text.to_string();
    out.replace_range(range.clone(), "");
    if let Some(newline) = empty_list_line_ending {
        if !out.lines().any(is_meaningful) {
            out.insert_str(range.start, &format!("[]{newline}"));
        }
    }
    out
}

fn managed_block_byte_range(text: &str) -> Option<Range<usize>> {
    let mut starts = Vec::new();
    let mut ends = Vec::new();
    let mut offset = 0usize;
    for chunk in text.split_inclusive('\n') {
        let end = offset + chunk.len();
        let line = chunk.strip_suffix('\n').unwrap_or(chunk);
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line == BEGIN_MARKER {
            starts.push(offset);
        } else if line == END_MARKER {
            ends.push(end);
        }
        offset = end;
    }
    match (starts.as_slice(), ends.as_slice()) {
        ([start], [end]) if start < end => Some(*start..*end),
        _ => None,
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "serialization entry point mirrors the managed block fields"
)]
fn append_managed_block(
    before: &str,
    bridge_path: &Path,
    uds_path: &Path,
    endpoint_file: &Path,
    adapter_module: &Path,
    enrollment_id: &str,
    migrated_legacy_entries: &[String],
    empty_list_line_ending: Option<&str>,
) -> Result<String, DshEnrollmentError> {
    let mut after = before.to_string();
    let newline = preferred_newline(before);
    if !after.is_empty() && !after.ends_with('\n') {
        after.push_str(newline);
    }
    after.push_str(&managed_block_text(
        bridge_path,
        uds_path,
        endpoint_file,
        adapter_module,
        enrollment_id,
        migrated_legacy_entries,
        newline,
        empty_list_line_ending,
    )?);
    Ok(after)
}

#[expect(
    clippy::too_many_arguments,
    reason = "serialization entry point mirrors the managed block fields"
)]
fn managed_block_text(
    bridge_path: &Path,
    uds_path: &Path,
    endpoint_file: &Path,
    adapter_module: &Path,
    enrollment_id: &str,
    migrated_legacy_entries: &[String],
    newline: &str,
    empty_list_line_ending: Option<&str>,
) -> Result<String, DshEnrollmentError> {
    // The note is a YAML comment inside the managed block, so the profile keeps
    // a durable record of what was migrated even after the next restart. It is
    // read back by `migrated_legacy_entries` for the toolbox check row.
    let migration_note = if migrated_legacy_entries.is_empty() {
        String::new()
    } else {
        format!(
            "{MIGRATION_NOTE_PREFIX}{}\n",
            migrated_legacy_entries.join(",")
        )
    };
    let empty_list_note = empty_list_line_ending
        .map(|ending| {
            let name = match ending {
                "\r\n" => "crlf",
                "\n" => "lf",
                "" => "eof",
                _ => "lf",
            };
            format!("{EMPTY_LIST_SOURCE_PREFIX}{name}\n")
        })
        .unwrap_or_default();
    let block = format!(
        "{BEGIN_MARKER}\n{migration_note}{empty_list_note}- insert:\n    - id: {DSH_COMPUTER_USE_ENTRY_ID}\n      name: {}\n      config:\n        enabled: true\n        command: {}\n        clientId: {}\n        brokerSocket: {}\n        serverName: {DSH_COMPUTER_USE_SERVER_NAME}\n        endpointFile: {}\n        toolCallTimeoutMs: {DSH_COMPUTER_USE_TOOL_CALL_TIMEOUT_MS}\n{END_MARKER}\n",
        yaml_single_quote(&adapter_module_file_url(adapter_module)?),
        yaml_single_quote(&bridge_path.to_string_lossy()),
        yaml_single_quote(enrollment_id),
        yaml_single_quote(&uds_path.to_string_lossy()),
        yaml_single_quote(&endpoint_file.to_string_lossy()),
    );
    let block = if newline == "\r\n" {
        block.replace('\n', "\r\n")
    } else {
        block
    };
    Ok(block)
}

fn managed_empty_list_line_ending(block: &str) -> Option<&'static str> {
    block.lines().find_map(|line| {
        let name = line.trim_end().strip_prefix(EMPTY_LIST_SOURCE_PREFIX)?;
        match name.trim() {
            "crlf" => Some("\r\n"),
            "lf" => Some("\n"),
            "eof" => Some(""),
            _ => None,
        }
    })
}

fn replace_managed_anchor(
    text: &str,
    anchor: &str,
    replacement: &str,
) -> Result<String, DshEnrollmentError> {
    let Some(index) = text.find(anchor) else {
        return Err(DshEnrollmentError::WriteFailed(
            "managed block replacement anchor disappeared during migration".to_string(),
        ));
    };
    if text[index + anchor.len()..].contains(anchor) {
        return Err(DshEnrollmentError::WriteFailed(
            "managed block replacement anchor was not unique".to_string(),
        ));
    }
    let mut after = text.to_string();
    after.replace_range(index..index + anchor.len(), replacement);
    Ok(after)
}

fn preferred_newline(text: &str) -> &'static str {
    if text.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    }
}

/// Legacy entry IDs recorded inside the current managed block.
fn managed_migration_ids(block: &str) -> Vec<String> {
    block
        .lines()
        .find_map(|line| line.trim_end().strip_prefix(MIGRATION_NOTE_PREFIX))
        .map(|rest| {
            rest.split(',')
                .map(str::trim)
                .filter(|id| DSH_COMPUTER_USE_LEGACY_ENTRY_IDS.contains(id))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Legacy entries already migrated out of this profile, as recorded in the
/// managed block. Empty when the block is absent or predates the migration.
///
/// The toolbox check row uses this to show what enabling changed. Only IDs from
/// [`DSH_COMPUTER_USE_LEGACY_ENTRY_IDS`] are ever reported, so a hand-edited
/// comment cannot inject arbitrary text into the UI.
pub fn migrated_legacy_entries(profile_dir: &Path) -> Result<Vec<String>, DshEnrollmentError> {
    require_profile(profile_dir)?;
    let config_path = profile_dir.join(PATCH_FILE);
    let text = read_config(&config_path)?;
    validate_patch_shape(&text)?;
    let lines: Vec<&str> = text.lines().collect();
    Ok(managed_block(&lines)?
        .map(|block| managed_migration_ids(&block))
        .unwrap_or_default())
}

fn write_with_backup(
    path: &Path,
    before: &str,
    after: &str,
) -> Result<PathBuf, DshEnrollmentError> {
    let metadata = fs::metadata(path).map_err(|error| {
        DshEnrollmentError::WriteFailed(format!("reading {} metadata: {error}", path.display()))
    })?;
    let permissions = metadata.permissions();
    let backup = create_backup(path, before.as_bytes(), &permissions)?;
    write_atomic(path, before.as_bytes(), after.as_bytes(), &permissions)?;
    Ok(backup)
}

fn with_config_lock<T>(
    config_path: &Path,
    operation: impl FnOnce() -> Result<T, DshEnrollmentError>,
) -> Result<T, DshEnrollmentError> {
    let lock_path = config_path.with_file_name(".cordis.patch.yml.lock");
    let lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(&lock_path)
        .map_err(|error| {
            DshEnrollmentError::WriteFailed(format!(
                "opening lock {}: {error}",
                lock_path.display()
            ))
        })?;
    lock.lock().map_err(|error| {
        DshEnrollmentError::WriteFailed(format!("locking {}: {error}", lock_path.display()))
    })?;
    let result = operation();
    let _ = lock.unlock();
    result
}

fn create_backup(
    path: &Path,
    bytes: &[u8],
    permissions: &fs::Permissions,
) -> Result<PathBuf, DshEnrollmentError> {
    let backup = unique_sibling(path, "bak")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(permissions.mode())
        .open(&backup)
        .map_err(|error| {
            DshEnrollmentError::WriteFailed(format!("creating {}: {error}", backup.display()))
        })?;
    file.write_all(bytes).map_err(|error| {
        DshEnrollmentError::WriteFailed(format!("writing {}: {error}", backup.display()))
    })?;
    file.sync_all().map_err(|error| {
        DshEnrollmentError::WriteFailed(format!("syncing {}: {error}", backup.display()))
    })?;
    fs::set_permissions(&backup, permissions.clone()).map_err(|error| {
        DshEnrollmentError::WriteFailed(format!(
            "preserving permissions on {}: {error}",
            backup.display()
        ))
    })?;
    Ok(backup)
}

fn write_atomic(
    path: &Path,
    expected_before: &[u8],
    bytes: &[u8],
    permissions: &fs::Permissions,
) -> Result<(), DshEnrollmentError> {
    let temp = unique_sibling(path, "tmp")?;
    let result = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(permissions.mode())
            .open(&temp)
            .map_err(|error| {
                DshEnrollmentError::WriteFailed(format!("creating {}: {error}", temp.display()))
            })?;
        file.write_all(bytes).map_err(|error| {
            DshEnrollmentError::WriteFailed(format!("writing {}: {error}", temp.display()))
        })?;
        file.sync_all().map_err(|error| {
            DshEnrollmentError::WriteFailed(format!("syncing {}: {error}", temp.display()))
        })?;
        fs::set_permissions(&temp, permissions.clone()).map_err(|error| {
            DshEnrollmentError::WriteFailed(format!(
                "preserving permissions on {}: {error}",
                temp.display()
            ))
        })?;
        let current = fs::read(path).map_err(|error| {
            DshEnrollmentError::ExternalEdit(format!("re-reading {}: {error}", path.display()))
        })?;
        if current != expected_before {
            return Err(DshEnrollmentError::ExternalEdit(format!(
                "{} changed before the prepared replacement",
                path.display()
            )));
        }
        fs::rename(&temp, path).map_err(|error| {
            DshEnrollmentError::WriteFailed(format!(
                "replacing {} with {}: {error}",
                path.display(),
                temp.display()
            ))
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn unique_sibling(path: &Path, extension: &str) -> Result<PathBuf, DshEnrollmentError> {
    let parent = path.parent().ok_or_else(|| {
        DshEnrollmentError::WriteFailed(format!("{} has no parent", path.display()))
    })?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| {
            DshEnrollmentError::WriteFailed(format!("{} has no UTF-8 file name", path.display()))
        })?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0..128u32 {
        let candidate = parent.join(format!(
            ".{name}.{extension}-{}-{stamp}-{attempt}",
            std::process::id()
        ));
        if !candidate.exists() {
            return Ok(candidate);
        }
    }
    Err(DshEnrollmentError::WriteFailed(format!(
        "cannot allocate a backup/temp name beside {}",
        path.display()
    )))
}

fn validate_bridge(path: &Path) -> Result<(), DshEnrollmentError> {
    if !path.is_absolute() {
        return Err(DshEnrollmentError::BridgeUnavailable(
            "bridge path must be absolute".to_string(),
        ));
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        DshEnrollmentError::BridgeUnavailable(format!("{}: {error}", path.display()))
    })?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(DshEnrollmentError::BridgeUnavailable(
            "bridge path must be a regular non-symlink file".to_string(),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return Err(DshEnrollmentError::BridgeUnavailable(
                "bridge file is not executable".to_string(),
            ));
        }
    }
    Ok(())
}

fn adapter_module_for_bridge(bridge_path: &Path) -> Result<PathBuf, DshEnrollmentError> {
    let resources = bridge_path.parent().ok_or_else(|| {
        DshEnrollmentError::AdapterUnavailable(
            "bridge path has no Resources parent directory".to_string(),
        )
    })?;
    Ok(resources
        .join("dsh-mizar")
        .join("lib")
        .join("computer-use.js"))
}

fn validate_adapter_module(path: &Path) -> Result<(), DshEnrollmentError> {
    if !path.is_absolute() {
        return Err(DshEnrollmentError::AdapterUnavailable(
            "adapter module path must be absolute".to_string(),
        ));
    }
    let metadata = fs::symlink_metadata(path).map_err(|error| {
        DshEnrollmentError::AdapterUnavailable(format!("{}: {error}", path.display()))
    })?;
    if metadata.file_type().is_symlink() || !metadata.file_type().is_file() {
        return Err(DshEnrollmentError::AdapterUnavailable(
            "adapter module must be a regular non-symlink file".to_string(),
        ));
    }
    if path.extension().and_then(std::ffi::OsStr::to_str) != Some("js") {
        return Err(DshEnrollmentError::AdapterUnavailable(
            "adapter module must be a JavaScript file".to_string(),
        ));
    }
    Ok(())
}

fn adapter_module_file_url(path: &Path) -> Result<String, DshEnrollmentError> {
    reqwest::Url::from_file_path(path)
        .map(|url| url.to_string())
        .map_err(|_| {
            DshEnrollmentError::AdapterUnavailable(format!(
                "cannot convert adapter module path to a file URL: {}",
                path.display()
            ))
        })
}

fn validate_uds(path: &Path) -> Result<(), DshEnrollmentError> {
    if !path.is_absolute() {
        return Err(DshEnrollmentError::InvalidUdsPath(
            "UDS path must be absolute".to_string(),
        ));
    }
    let text = path.to_string_lossy();
    if text.contains('\0') || text.contains('\n') || text.contains('\r') {
        return Err(DshEnrollmentError::InvalidUdsPath(
            "UDS path contains control characters".to_string(),
        ));
    }
    Ok(())
}

fn validate_enrollment_id(id: &str) -> Result<(), DshEnrollmentError> {
    if id.is_empty()
        || id.len() > 128
        || !id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(DshEnrollmentError::InvalidEnrollmentId(format!(
            "{id:?} must be 1-128 ASCII letters, digits, '.', '-' or '_'"
        )));
    }
    Ok(())
}

fn yaml_single_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

fn yaml_list_scalar(value: &str) -> Option<String> {
    let value = value.strip_prefix("- ")?.trim();
    yaml_scalar(value)
}

fn yaml_scalar(value: &str) -> Option<String> {
    let value = value.split(" #").next().unwrap_or(value).trim();
    if value.is_empty() {
        return None;
    }
    if let Some(inner) = yaml_single_unquote(value) {
        return Some(inner);
    }
    if let Some(inner) = value
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
    {
        return Some(inner.to_string());
    }
    Some(value.to_string())
}

fn yaml_single_unquote(value: &str) -> Option<String> {
    let inner = value.strip_prefix('\'')?.strip_suffix('\'')?;
    Some(inner.replace("''", "'"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    fn profile_with_patch(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempdir().unwrap();
        let profile = dir.path().join("profiles").join("desktop");
        fs::create_dir_all(&profile).unwrap();
        fs::write(profile.join(PATCH_FILE), text).unwrap();
        (dir, profile)
    }

    fn bridge(dir: &Path) -> PathBuf {
        let path = dir.join("agi-cua-bridge");
        fs::write(&path, b"bridge").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let adapter = dir.join("dsh-mizar").join("lib").join("computer-use.js");
        fs::create_dir_all(adapter.parent().unwrap()).unwrap();
        fs::write(&adapter, b"export const name = 'test';").unwrap();
        path
    }

    fn adapter_url(bridge: &Path) -> String {
        adapter_module_file_url(&adapter_module_for_bridge(bridge).unwrap()).unwrap()
    }

    #[test]
    fn adapter_file_url_escapes_spaces_for_the_signed_app_layout() {
        assert_eq!(
            adapter_module_file_url(Path::new(
                "/Applications/AGI Mizar.app/Contents/Resources/dsh-mizar/lib/computer-use.js"
            ))
            .unwrap(),
            "file:///Applications/AGI%20Mizar.app/Contents/Resources/dsh-mizar/lib/computer-use.js"
        );
    }

    #[test]
    fn enable_preserves_non_managed_content_and_is_idempotent() {
        let original = "# keep this comment\n- insert:\n    - id: other\n      name: keep\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let uds = PathBuf::from("/tmp/computer-use.sock");
        let first = enable_dsh_computer_use(&profile, &bridge, &uds, Some("enrollment-a")).unwrap();
        assert!(first.changed);
        assert!(first.backup_path.as_ref().unwrap().is_file());
        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        assert!(text.contains("# keep this comment"));
        assert!(text.contains("- id: other"));
        assert!(text.contains(&format!(
            "name: {}",
            yaml_single_quote(&adapter_url(&bridge))
        )));
        assert!(text.contains("serverName: agi_mizar_computer_use"));
        assert!(text.contains("endpointFile: "));
        assert!(text.contains("clientId: 'enrollment-a'"));
        assert_eq!(
            current_dsh_enrollment_id(&profile).unwrap().as_deref(),
            Some("enrollment-a")
        );

        let second =
            enable_dsh_computer_use(&profile, &bridge, &uds, Some("enrollment-a")).unwrap();
        assert!(!second.changed);
        assert!(second.backup_path.is_none());
        assert_eq!(fs::read_to_string(profile.join(PATCH_FILE)).unwrap(), text);
    }

    #[test]
    fn enable_writes_the_final_flat_adapter_block_without_a_token() {
        let (dir, profile) = profile_with_patch("# keep this comment\n");
        let bridge = bridge(dir.path());
        let uds = dir.path().join("broker.sock");
        let endpoint = dir.path().join("endpoint.json");
        enable_dsh_computer_use_with_endpoint(
            &profile,
            &bridge,
            &uds,
            Some("enrollment-a"),
            &endpoint,
        )
        .unwrap();

        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        let expected = format!(
            "# keep this comment\n{BEGIN_MARKER}\n- insert:\n    - id: {DSH_COMPUTER_USE_ENTRY_ID}\n      name: {}\n      config:\n        enabled: true\n        command: {}\n        clientId: 'enrollment-a'\n        brokerSocket: {}\n        serverName: {DSH_COMPUTER_USE_SERVER_NAME}\n        endpointFile: {}\n        toolCallTimeoutMs: {DSH_COMPUTER_USE_TOOL_CALL_TIMEOUT_MS}\n{END_MARKER}\n",
            yaml_single_quote(&adapter_url(&bridge)),
            yaml_single_quote(&bridge.to_string_lossy()),
            yaml_single_quote(&uds.to_string_lossy()),
            yaml_single_quote(&endpoint.to_string_lossy()),
        );
        assert_eq!(text, expected);
        assert!(!text.contains("@deepseek-ai/dsh-mcp-client"));
        assert!(!text.contains("--client-id"));
        assert!(!text.contains("args:"));
        assert!(!text.to_ascii_lowercase().contains("token"));
    }

    #[test]
    fn enable_converts_and_disable_restores_the_official_standalone_empty_patch() {
        for newline in ["\n", "\r\n"] {
            let original = format!(
                "# operator comment one{newline}# operator comment two{newline}# operator comment three{newline}[]{newline}"
            );
            let (dir, profile) = profile_with_patch(&original);
            let bridge = bridge(dir.path());
            let uds = dir.path().join("broker.sock");
            let endpoint = dir.path().join("endpoint.json");

            let enabled = enable_dsh_computer_use_with_endpoint(
                &profile,
                &bridge,
                &uds,
                Some("enrollment-a"),
                &endpoint,
            )
            .unwrap();
            assert!(enabled.changed);
            assert_eq!(
                fs::read_to_string(enabled.backup_path.as_ref().unwrap()).unwrap(),
                original
            );
            let enabled_text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
            assert!(enabled_text.starts_with(&format!(
                "# operator comment one{newline}# operator comment two{newline}# operator comment three{newline}{BEGIN_MARKER}"
            )));
            assert!(!enabled_text.lines().any(|line| line.trim() == "[]"));
            assert!(enabled_text.contains(&format!(
                "{EMPTY_LIST_SOURCE_PREFIX}{}{newline}",
                if newline == "\r\n" { "crlf" } else { "lf" }
            )));
            if newline == "\r\n" {
                assert!(!enabled_text
                    .split("\r\n")
                    .any(|part| part.contains('\n') || part.contains('\r')));
            }
            assert_eq!(
                current_dsh_enrollment_id(&profile).unwrap().as_deref(),
                Some("enrollment-a")
            );

            let again = enable_dsh_computer_use_with_endpoint(
                &profile,
                &bridge,
                &uds,
                Some("enrollment-a"),
                &endpoint,
            )
            .unwrap();
            assert!(!again.changed);
            assert!(again.backup_path.is_none());
            assert_eq!(
                fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
                enabled_text
            );

            let disabled = disable_dsh_computer_use(&profile).unwrap();
            assert!(disabled.changed);
            assert_eq!(
                fs::read_to_string(disabled.backup_path.as_ref().unwrap()).unwrap(),
                enabled_text
            );
            assert_eq!(
                fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
                original
            );
            let disabled_again = disable_dsh_computer_use(&profile).unwrap();
            assert!(!disabled_again.changed);
            assert!(disabled_again.backup_path.is_none());
        }
    }

    #[test]
    fn disable_keeps_an_operator_row_added_after_enable_without_restoring_empty_list() {
        let original = "# before\n[]\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let uds = dir.path().join("broker.sock");
        let endpoint = dir.path().join("endpoint.json");
        enable_dsh_computer_use_with_endpoint(
            &profile,
            &bridge,
            &uds,
            Some("enrollment-a"),
            &endpoint,
        )
        .unwrap();
        let added = "- insert:\n    - id: operator-added\n      name: keep\n";
        let enabled = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        fs::write(profile.join(PATCH_FILE), format!("{enabled}{added}")).unwrap();

        disable_dsh_computer_use(&profile).unwrap();

        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        assert_eq!(text, format!("# before\n{added}"));
        assert!(!text.lines().any(|line| line.trim() == "[]"));
    }

    #[test]
    fn standalone_empty_patch_does_not_allow_mixed_or_arbitrary_flow_yaml() {
        let originals = [
            "[]\n- insert:\n",
            "# comment\n[]\n# comment\n- insert:\n",
            "- insert:\n[]\n",
            "[]\n  - id: nested\n",
            "[ ]\n",
            "[] # not standalone\n",
            "[] []\n",
        ];
        for original in originals {
            let (dir, profile) = profile_with_patch(original);
            let bridge = bridge(dir.path());
            let error = enable_dsh_computer_use(
                &profile,
                &bridge,
                Path::new("/tmp/computer-use.sock"),
                Some("enrollment-a"),
            )
            .unwrap_err();
            assert!(
                matches!(error, DshEnrollmentError::NonStandardConfig(_)),
                "{original:?}: {error}"
            );
            assert_eq!(
                fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
                original
            );
        }
    }

    #[test]
    fn enable_migrates_the_old_owned_block_in_place_with_the_same_client_id() {
        let client_id = "stable-generated-client";
        let old_block = format!(
            "{BEGIN_MARKER}\n# migrated-legacy: mcp-cua-kernel\n- insert:\n    - id: {DSH_COMPUTER_USE_ENTRY_ID}\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        serverName: {DSH_COMPUTER_USE_SERVER_NAME}\n        transport: stdio\n        command: '/old/bridge'\n        args:\n          - '--client-id'\n          - '{client_id}'\n          - '--session-id'\n          - 'auto'\n          - '--uds'\n          - '/old/broker.sock'\n        enabled: true\n        toolCallTimeoutMs: 120000\n{END_MARKER}\n"
        );
        let original = format!("# before managed block\n{old_block}# after managed block\n");
        let (dir, profile) = profile_with_patch(&original);
        let bridge = bridge(dir.path());
        let uds = dir.path().join("broker.sock");
        let endpoint = dir.path().join("endpoint.json");

        let result =
            enable_dsh_computer_use_with_endpoint(&profile, &bridge, &uds, None, &endpoint)
                .unwrap();
        assert!(result.changed);
        assert_eq!(result.enrollment_id.as_deref(), Some(client_id));

        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        let before = text.find("# before managed block").unwrap();
        let begin = text.find(BEGIN_MARKER).unwrap();
        let end = text.find(END_MARKER).unwrap();
        let after = text.find("# after managed block").unwrap();
        assert!(before < begin && begin < end && end < after);
        assert_eq!(text.matches(BEGIN_MARKER).count(), 1);
        assert!(text.contains("# migrated-legacy: mcp-cua-kernel"));
        assert!(text.contains(&format!(
            "name: {}",
            yaml_single_quote(&adapter_url(&bridge))
        )));
        assert!(text.contains(&format!("clientId: '{client_id}'")));
        assert!(!text.contains("@deepseek-ai/dsh-mcp-client"));
        assert!(!text.contains("args:"));
        assert_eq!(
            current_dsh_enrollment_id(&profile).unwrap().as_deref(),
            Some(client_id)
        );

        let second =
            enable_dsh_computer_use_with_endpoint(&profile, &bridge, &uds, None, &endpoint)
                .unwrap();
        assert!(!second.changed);
        assert_eq!(second.enrollment_id.as_deref(), Some(client_id));
        assert_eq!(fs::read_to_string(profile.join(PATCH_FILE)).unwrap(), text);
    }

    #[test]
    fn enable_uses_the_default_endpoint_file_from_the_public_entry_point() {
        let (dir, profile) = profile_with_patch("- insert:\n    - id: keep\n");
        let bridge = bridge(dir.path());
        enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap();

        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        assert!(text.contains(&format!(
            "        endpointFile: {}\n",
            yaml_single_quote(&crate::endpoint::default_endpoint_path().to_string_lossy())
        )));
    }

    #[test]
    fn disable_removes_only_the_managed_block_and_is_idempotent() {
        let original = "# before\n- insert:\n    - id: keep\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let uds = PathBuf::from("/tmp/computer-use.sock");
        enable_dsh_computer_use(&profile, &bridge, &uds, Some("enrollment-a")).unwrap();
        let disabled = disable_dsh_computer_use(&profile).unwrap();
        assert!(disabled.changed);
        assert_eq!(
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            original
        );
        let again = disable_dsh_computer_use(&profile).unwrap();
        assert!(!again.changed);
        assert!(again.backup_path.is_none());
    }

    #[test]
    fn disable_after_an_external_legacy_entry_removes_only_our_sentinel() {
        let original = "# before\r\n- insert:\r\n    - id: keep\r\n";
        let legacy = "- insert:\r\n    - id: mcp-cua-kernel\r\n      name: legacy\r\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap();
        let with_legacy = format!(
            "{}{}",
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            legacy
        );
        fs::write(profile.join(PATCH_FILE), &with_legacy).unwrap();

        assert_eq!(
            current_dsh_enrollment_id(&profile).unwrap().as_deref(),
            Some("enrollment-a")
        );
        disable_dsh_computer_use(&profile).unwrap();
        assert_eq!(
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            format!("{original}{legacy}")
        );
    }

    #[test]
    fn enable_migrates_the_legacy_direct_entry_with_a_pre_migration_backup() {
        let legacy = "- insert:\n    - id: mcp-cua-kernel\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        serverName: cua\n        transport: stdio\n        command: /old/computer-use-kernel/scripts/run-mcp.sh\n        args: []\n        enabled: true\n        startup_timeout_sec: 120\n        toolCallTimeoutMs: 120000\n";
        let original =
            format!("# keep this comment\n{legacy}- append:\n    - id: keep\n      name: keep\n");
        let (dir, profile) = profile_with_patch(&original);
        let bridge = bridge(dir.path());
        let uds = PathBuf::from("/tmp/computer-use.sock");

        let result =
            enable_dsh_computer_use(&profile, &bridge, &uds, Some("enrollment-a")).unwrap();
        assert!(result.changed);
        assert_eq!(result.removed_legacy_entries, vec!["mcp-cua-kernel"]);
        assert_eq!(
            result.detail().as_deref(),
            Some("已移除旧直连条目：mcp-cua-kernel（旧内核已退役，停用时不会恢复）")
        );
        let backup = result.backup_path.as_ref().unwrap();
        assert_eq!(fs::read_to_string(backup).unwrap(), original);

        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        assert!(!text.contains("id: mcp-cua-kernel"));
        assert!(text.contains("# keep this comment"));
        assert!(text.contains("- append:\n    - id: keep\n      name: keep\n"));
        assert!(text.contains("serverName: agi_mizar_computer_use"));
        assert!(text.contains("# migrated-legacy: mcp-cua-kernel"));
        assert_eq!(
            migrated_legacy_entries(&profile).unwrap(),
            vec!["mcp-cua-kernel"]
        );
        assert_eq!(
            current_dsh_enrollment_id(&profile).unwrap().as_deref(),
            Some("enrollment-a")
        );

        let second =
            enable_dsh_computer_use(&profile, &bridge, &uds, Some("enrollment-a")).unwrap();
        assert!(!second.changed);
        assert!(second.backup_path.is_none());
        assert!(second.removed_legacy_entries.is_empty());
        assert!(second.detail().is_none());
        assert_eq!(fs::read_to_string(profile.join(PATCH_FILE)).unwrap(), text);
    }

    #[test]
    fn enable_without_legacy_entries_keeps_the_existing_behaviour() {
        let original = "- insert:\n    - id: other\n      name: keep\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let result = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap();
        assert!(result.changed);
        assert!(result.removed_legacy_entries.is_empty());
        assert!(result.detail().is_none());
        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        assert!(text.starts_with(original));
        assert!(!text.contains(MIGRATION_NOTE_PREFIX));
        assert!(migrated_legacy_entries(&profile).unwrap().is_empty());
    }

    #[test]
    fn migration_removes_only_the_legacy_entry_and_keeps_chatgpt_entries() {
        let original = "- insert:\n    - id: cua_node\n      name: '@oai/cua-node'\n      config:\n        serverName: cua_node\n        env:\n          SKY_CUA_SERVICE_PATH: /Applications/ChatGPT.app/Resources/cua\n    - id: node_repl\n      name: '@oai/node-repl'\n    - id: mcp-cua-kernel\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        serverName: cua\n    - id: keep-mine\n      name: keep\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let result = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap();
        assert_eq!(result.removed_legacy_entries, vec!["mcp-cua-kernel"]);

        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        let expected = "- insert:\n    - id: cua_node\n      name: '@oai/cua-node'\n      config:\n        serverName: cua_node\n        env:\n          SKY_CUA_SERVICE_PATH: /Applications/ChatGPT.app/Resources/cua\n    - id: node_repl\n      name: '@oai/node-repl'\n    - id: keep-mine\n      name: keep\n";
        assert!(
            text.starts_with(expected),
            "unexpected migration result:\n{text}"
        );
        assert!(!text.contains("id: mcp-cua-kernel"));
        // The ChatGPT-owned lines survive byte-for-byte, in order.
        assert!(text.contains("    - id: cua_node\n      name: '@oai/cua-node'\n"));
        assert!(text.contains("    - id: node_repl\n      name: '@oai/node-repl'\n"));
        assert!(text.contains("SKY_CUA_SERVICE_PATH: /Applications/ChatGPT.app/Resources/cua\n"));
        // The result is still a valid patch for the managed block logic.
        assert_eq!(
            current_dsh_enrollment_id(&profile).unwrap().as_deref(),
            Some("enrollment-a")
        );
    }

    #[test]
    fn a_legacy_entry_outside_an_insert_list_fails_closed() {
        let original = "- append:\n    - id: mcp-cua\n      name: legacy\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let error = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap_err();
        assert!(matches!(error, DshEnrollmentError::LegacyDirectEntry(_)));
        assert_eq!(
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            original
        );
    }

    #[test]
    fn a_legacy_entry_that_references_chatgpt_names_is_never_removed() {
        let original = "- insert:\n    - id: mcp-cua-kernel\n      name: legacy\n      config:\n        env:\n          SKY_CUA_SERVICE_PATH: /Applications/ChatGPT.app/Resources/cua\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let error = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap_err();
        assert!(matches!(error, DshEnrollmentError::ManagedBlockConflict(_)));
        assert_eq!(
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            original
        );
    }

    /// Mirrors the real profile tail: a plain id-targeted entry, the retired
    /// kernel's own insert block, then ChatGPT's `node_repl` block (which uses
    /// `cua_node`/`SKY_CUA_SERVICE_PATH`) and another plugin's block with a
    /// multi-line quoted scalar. Only the retired block may disappear.
    #[test]
    fn migration_preserves_a_realistic_chatgpt_profile_tail() {
        let legacy = "- insert:\n    - id: mcp-cua-kernel\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        serverName: cua\n        transport: stdio\n        command: /old/computer-use-kernel/scripts/run-mcp.sh\n        args: []\n        enabled: true\n        startup_timeout_sec: 120\n        toolCallTimeoutMs: 120000\n";
        let chatgpt = "- insert:\n    - id: cc-switch-mcp-node_repl\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        command: /Applications/ChatGPT.app/Contents/Resources/cua_node/bin/node_repl\n        env:\n          SKY_CUA_SERVICE_PATH: /Users/x/.codex/computer-use/Codex Computer Use.app\n        serverName: node_repl\n        transport: stdio\n";
        let plugin = "- insert:\n    - id: mcp-agi-mizar-remote\n      name: '@deepseek-ai/dsh-mcp-client'\n      config:\n        command: '/Users/a\n          b/agi-remote'\n        args: [ 'mcp', '--host', 'dsh' ]\n        toolCallTimeoutMs: 60000\n";
        let head = "# Your patch layer for this dsh profile\n- id: agent-default-model\n  name: \"@deepseek-ai/dsh-agent-default-model\"\n  config:\n    provider: opencode-go\n";
        let original = format!("{head}{legacy}{chatgpt}{plugin}");
        let (dir, profile) = profile_with_patch(&original);
        let bridge = bridge(dir.path());
        let result = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap();
        assert_eq!(result.removed_legacy_entries, vec!["mcp-cua-kernel"]);
        assert_eq!(
            fs::read_to_string(result.backup_path.as_ref().unwrap()).unwrap(),
            original
        );

        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        let expected = format!("{head}{chatgpt}{plugin}");
        assert!(
            text.starts_with(&expected),
            "unexpected migration result:\n{text}"
        );
        assert!(!text.contains("id: mcp-cua-kernel"));
        assert!(text.contains(
            "SKY_CUA_SERVICE_PATH: /Users/x/.codex/computer-use/Codex Computer Use.app\n"
        ));
        assert!(text.contains("args: [ 'mcp', '--host', 'dsh' ]\n"));
        assert!(text.contains("# migrated-legacy: mcp-cua-kernel"));
    }

    #[test]
    fn migration_keeps_crlf_line_endings() {
        let original = "- insert:\r\n    - id: mcp-cua-kernel\r\n      name: legacy\r\n- insert:\r\n    - id: keep\r\n      name: keep\r\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let result = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap();
        assert_eq!(result.removed_legacy_entries, vec!["mcp-cua-kernel"]);
        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        assert!(!text.contains("id: mcp-cua-kernel\r"));
        assert!(text.contains("- insert:\r\n    - id: keep\r\n"));
        assert!(text.contains(
            "# BEGIN AGI MIZAR COMPUTER USE MCP (managed)\r\n# migrated-legacy: mcp-cua-kernel\r\n"
        ));
        assert!(
            !text
                .split("\r\n")
                .any(|line| line.contains('\n') || line.contains('\r')),
            "mixed line endings:\n{text}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn backup_failure_leaves_the_profile_untouched() {
        use std::os::unix::fs::PermissionsExt;

        let original = "- insert:\n    - id: mcp-cua-kernel\n      name: legacy\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        // The lock file already exists and stays writable (opening an existing
        // file only needs the file mode), so the failure happens exactly where
        // the test intends: creating the backup beside a read-only directory.
        fs::write(profile.join(".cordis.patch.yml.lock"), b"").unwrap();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o555)).unwrap();
        let probe = profile.join(".write-probe");
        if fs::write(&probe, b"").is_ok() {
            // Running with CAP_DAC_OVERRIDE (root): the mode cannot fail the
            // backup, so a failing assertion here would be a lie.
            let _ = fs::remove_file(&probe);
            fs::set_permissions(&profile, fs::Permissions::from_mode(0o755)).unwrap();
            return;
        }

        let error = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap_err();
        fs::set_permissions(&profile, fs::Permissions::from_mode(0o755)).unwrap();

        assert!(
            matches!(error, DshEnrollmentError::WriteFailed(_)),
            "{error}"
        );
        assert_eq!(
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            original
        );
        let leftovers: Vec<String> = fs::read_dir(&profile)
            .unwrap()
            .flatten()
            .map(|entry| entry.file_name().to_string_lossy().to_string())
            .filter(|name| name.contains(".bak-") || name.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn nonstandard_config_is_rejected_without_writes() {
        let original = "root:\n  mcpServers: {}\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let error = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap_err();
        assert!(matches!(error, DshEnrollmentError::NonStandardConfig(_)));
        assert_eq!(
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            original
        );
    }

    #[test]
    fn unmanaged_stable_name_is_a_conflict() {
        let original = "- insert:\n    - id: mcp-agi-mizar-computer-use\n";
        let (dir, profile) = profile_with_patch(original);
        let bridge = bridge(dir.path());
        let error = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap_err();
        assert!(matches!(error, DshEnrollmentError::ManagedBlockConflict(_)));
        assert!(matches!(
            current_dsh_enrollment_id(&profile),
            Err(DshEnrollmentError::ManagedBlockConflict(_))
        ));
        assert!(matches!(
            disable_dsh_computer_use(&profile),
            Err(DshEnrollmentError::ManagedBlockConflict(_))
        ));
        assert_eq!(
            fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
            original
        );
    }

    #[test]
    fn unmanaged_duplicate_id_server_and_adapter_name_are_never_removed() {
        let duplicate_lines = [
            "- id: mcp-agi-mizar-computer-use",
            "- id: 'mcp-agi-mizar-computer-use'",
            "- serverName: agi_mizar_computer_use",
            "- serverName: 'agi_mizar_computer_use'",
            "- name: dsh-mizar/computer-use",
            "- name: 'dsh-mizar/computer-use'",
        ];
        for duplicate in duplicate_lines {
            let original =
                format!("# user-owned\n- insert:\n    - id: keep\n{duplicate}\n# still here\n");
            let (dir, profile) = profile_with_patch(&original);
            let bridge = bridge(dir.path());
            let endpoint = dir.path().join("endpoint.json");
            let error = enable_dsh_computer_use_with_endpoint(
                &profile,
                &bridge,
                Path::new("/tmp/computer-use.sock"),
                Some("enrollment-a"),
                &endpoint,
            )
            .unwrap_err();
            assert!(
                matches!(error, DshEnrollmentError::ManagedBlockConflict(_)),
                "{duplicate}: {error}"
            );
            assert_eq!(
                fs::read_to_string(profile.join(PATCH_FILE)).unwrap(),
                original,
                "{duplicate}"
            );
        }
    }

    #[test]
    fn profile_resolution_prefers_desktop_and_selection_is_explicit() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let desktop = home.join("profiles").join("desktop");
        let web = home.join("profiles").join("web");
        fs::create_dir_all(&desktop).unwrap();
        fs::create_dir_all(&web).unwrap();
        fs::write(desktop.join(PATCH_FILE), "- insert:\n").unwrap();
        fs::write(web.join(PATCH_FILE), "- insert:\n").unwrap();
        assert_eq!(
            resolve_dsh_profile_ignoring_env(home, None).unwrap(),
            desktop
        );
        assert_eq!(resolve_dsh_profile(home, Some("web")).unwrap(), web);
    }

    #[test]
    fn default_profile_is_the_most_recently_used_when_desktop_is_absent() {
        use std::time::{Duration, UNIX_EPOCH};

        let dir = tempdir().unwrap();
        let home = dir.path();
        let older = home.join("profiles").join("older");
        let newer = home.join("profiles").join("newer");
        fs::create_dir_all(&older).unwrap();
        fs::create_dir_all(&newer).unwrap();
        let older_patch = older.join(PATCH_FILE);
        let newer_patch = newer.join(PATCH_FILE);
        fs::write(&older_patch, "- insert:\n").unwrap();
        fs::write(&newer_patch, "- insert:\n").unwrap();
        fs::File::options()
            .write(true)
            .open(&older_patch)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(1_000))
            .unwrap();
        fs::File::options()
            .write(true)
            .open(&newer_patch)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(2_000))
            .unwrap();

        assert_eq!(resolve_dsh_profile_ignoring_env(home, None).unwrap(), newer);
    }

    #[test]
    fn disable_all_removes_every_managed_block_and_is_idempotent() {
        let dir = tempdir().unwrap();
        let home = dir.path();
        let web = home.join("profiles").join("web");
        let api = home.join("profiles").join("api");
        fs::create_dir_all(&web).unwrap();
        fs::create_dir_all(&api).unwrap();
        fs::write(web.join(PATCH_FILE), "- insert:\n    - id: keep-web\n").unwrap();
        fs::write(api.join(PATCH_FILE), "- insert:\n    - id: keep-api\n").unwrap();
        let bridge = bridge(dir.path());
        for profile in [&web, &api] {
            enable_dsh_computer_use(
                profile,
                &bridge,
                Path::new("/tmp/computer-use.sock"),
                Some("enrollment-a"),
            )
            .unwrap();
        }

        let removed = disable_all_dsh_computer_use(home).unwrap();
        assert_eq!(removed.len(), 2);
        assert_eq!(
            fs::read_to_string(web.join(PATCH_FILE)).unwrap(),
            "- insert:\n    - id: keep-web\n"
        );
        assert_eq!(
            fs::read_to_string(api.join(PATCH_FILE)).unwrap(),
            "- insert:\n    - id: keep-api\n"
        );
        assert!(disable_all_dsh_computer_use(home).unwrap().is_empty());
        assert!(disable_all_dsh_computer_use(dir.path()).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn original_permissions_are_preserved_on_config_and_backup() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, profile) = profile_with_patch("- insert:\n");
        let config = profile.join(PATCH_FILE);
        fs::set_permissions(&config, fs::Permissions::from_mode(0o640)).unwrap();
        let bridge = bridge(dir.path());
        let result = enable_dsh_computer_use(
            &profile,
            &bridge,
            Path::new("/tmp/computer-use.sock"),
            Some("enrollment-a"),
        )
        .unwrap();
        assert_eq!(
            fs::metadata(&config).unwrap().permissions().mode() & 0o777,
            0o640
        );
        assert_eq!(
            fs::metadata(result.backup_path.unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o640
        );
    }

    #[test]
    fn compare_before_rename_preserves_an_external_edit() {
        let (dir, profile) = profile_with_patch("old\n");
        let config = profile.join(PATCH_FILE);
        fs::write(&config, "external\n").unwrap();
        let permissions = fs::metadata(&config).unwrap().permissions();
        let error = write_atomic(&config, b"old\n", b"prepared\n", &permissions).unwrap_err();
        assert!(matches!(error, DshEnrollmentError::ExternalEdit(_)));
        assert_eq!(fs::read_to_string(&config).unwrap(), "external\n");
        let _ = dir;
    }

    #[test]
    fn concurrent_enable_calls_serialize_without_duplicate_blocks() {
        use std::sync::{Arc, Barrier};
        let (dir, profile) = profile_with_patch("- insert:\n    - id: keep\n");
        let bridge = Arc::new(bridge(dir.path()));
        let profile = Arc::new(profile);
        let barrier = Arc::new(Barrier::new(2));
        let mut workers = Vec::new();
        for _ in 0..2 {
            let profile = Arc::clone(&profile);
            let bridge = Arc::clone(&bridge);
            let barrier = Arc::clone(&barrier);
            workers.push(std::thread::spawn(move || {
                barrier.wait();
                enable_dsh_computer_use(
                    &profile,
                    &bridge,
                    Path::new("/tmp/computer-use.sock"),
                    Some("enrollment-a"),
                )
            }));
        }
        let results: Vec<_> = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect();
        assert!(results.iter().all(Result::is_ok));
        let text = fs::read_to_string(profile.join(PATCH_FILE)).unwrap();
        assert_eq!(text.matches(BEGIN_MARKER).count(), 1);
        assert_eq!(
            current_dsh_enrollment_id(&profile).unwrap().as_deref(),
            Some("enrollment-a")
        );
        let _ = dir;
    }
}
