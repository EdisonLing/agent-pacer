//! Pluggable Antigravity IDE live-trigger strategy abstraction.
//!
//! Currently defaults to [`AgyIdeTriggerKind::ConversationsWatcher`] (a zero-flash passive mtime
//! watcher on `~/.gemini/antigravity/conversations`) because Antigravity on Windows launches
//! `hooks.json` shell commands via `cmd /c` without `CREATE_NO_WINDOW`.
//! The [`HooksJsonStopBackend`] implementation is preserved cleanly behind
//! [`AgyIdeTriggerBackend`] so it can be re-enabled in one place once upstream suppresses the
//! console flash or adds HTTP hooks.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::AppConfig;
use crate::paths::{
    agy_conversations_dir, agy_hooks_path, app_config_dir, config_file_path, redact_home_path,
};
use crate::setup::format_subcommand;

/// Strategy used to detect Antigravity IDE / 2.0 activity for live quota refreshes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgyIdeTriggerKind {
    /// Zero-flash passive mtime watcher over `~/.gemini/antigravity/conversations`.
    ConversationsWatcher,
    /// Upstream `hooks.json` `Stop` command hook (currently flashes `cmd.exe` on Windows).
    HooksJsonStop,
}

/// Active Antigravity IDE live-trigger strategy.
///
/// Flip this single constant (or gate by OS/config) to re-enable [`AgyIdeTriggerKind::HooksJsonStop`]
/// once Antigravity suppresses the Windows `cmd /c` console flash or adds HTTP hooks.
pub const ACTIVE_AGY_IDE_STRATEGY: AgyIdeTriggerKind = AgyIdeTriggerKind::ConversationsWatcher;

/// Abstraction over how Antigravity IDE / 2.0 live quota updates are wired and inspected.
pub trait AgyIdeTriggerBackend: Send + Sync {
    fn kind(&self) -> AgyIdeTriggerKind;
    fn requires_cli_binary(&self) -> bool;
    fn target_path(&self) -> Option<PathBuf>;
    fn is_configured(&self) -> bool;
    fn configure(&self, cli_exe: &str, dry_run: bool, uninstall: bool) -> Result<String, String>;
}

/// Return the currently active Antigravity IDE trigger backend.
pub fn active_agy_ide_backend() -> Box<dyn AgyIdeTriggerBackend> {
    backend_for(ACTIVE_AGY_IDE_STRATEGY)
}

/// Instantiate a concrete Antigravity IDE trigger backend for `kind`.
pub fn backend_for(kind: AgyIdeTriggerKind) -> Box<dyn AgyIdeTriggerBackend> {
    match kind {
        AgyIdeTriggerKind::ConversationsWatcher => Box::new(ConversationsWatcherBackend),
        AgyIdeTriggerKind::HooksJsonStop => Box::new(HooksJsonStopBackend),
    }
}

/// Zero-flash watcher backend controlled via `AppConfig::agy_ide_watcher_enabled`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ConversationsWatcherBackend;

impl AgyIdeTriggerBackend for ConversationsWatcherBackend {
    fn kind(&self) -> AgyIdeTriggerKind {
        AgyIdeTriggerKind::ConversationsWatcher
    }

    fn requires_cli_binary(&self) -> bool {
        false
    }

    fn target_path(&self) -> Option<PathBuf> {
        agy_conversations_dir()
    }

    fn is_configured(&self) -> bool {
        let cfg_path = config_file_path(&app_config_dir());
        AppConfig::load_from(&cfg_path)
            .unwrap_or_default()
            .agy_ide_watcher_enabled
    }

    fn configure(&self, _cli_exe: &str, dry_run: bool, uninstall: bool) -> Result<String, String> {
        let cfg_path = config_file_path(&app_config_dir());
        let hooks_path = agy_hooks_path();
        configure_conversations_watcher_at(&cfg_path, hooks_path.as_deref(), dry_run, uninstall)
    }
}

/// Upstream `hooks.json` `Stop` hook backend preserved for future re-activation.
#[derive(Debug, Clone, Copy, Default)]
pub struct HooksJsonStopBackend;

impl AgyIdeTriggerBackend for HooksJsonStopBackend {
    fn kind(&self) -> AgyIdeTriggerKind {
        AgyIdeTriggerKind::HooksJsonStop
    }

    fn requires_cli_binary(&self) -> bool {
        true
    }

    fn target_path(&self) -> Option<PathBuf> {
        agy_hooks_path()
    }

    fn is_configured(&self) -> bool {
        check_agy_hooks_json_stop(agy_hooks_path().as_deref())
    }

    fn configure(&self, cli_exe: &str, dry_run: bool, uninstall: bool) -> Result<String, String> {
        let hooks_path =
            agy_hooks_path().ok_or_else(|| "unable to resolve home directory".to_string())?;
        configure_hooks_json_stop_at(&hooks_path, cli_exe, dry_run, uninstall)
    }
}

/// Check whether `~/.gemini/config/hooks.json` contains an enabled `agentpacer` `Stop` hook.
pub fn check_agy_hooks_json_stop(path: Option<&Path>) -> bool {
    path.and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            let entry = v.get("agentpacer")?;
            let enabled = entry
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let has_stop = entry
                .get("Stop")
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter().any(|h| {
                        h.get("command")
                            .and_then(Value::as_str)
                            .is_some_and(|cmd| cmd.contains("notify agy"))
                    })
                });
            Some(enabled && has_stop)
        })
        .unwrap_or(false)
}

/// Remove any legacy `agentpacer` entry from `hooks.json` without disturbing other hooks.
///
/// Returns `Ok(true)` if an entry was removed and the file updated, or `Ok(false)` if none existed.
pub fn remove_agy_hooks_json_stop(path: &Path) -> Result<bool, String> {
    if !path.exists() {
        return Ok(false);
    }
    let mut hooks = read_json_object(path)?;
    if hooks.remove("agentpacer").is_none() {
        return Ok(false);
    }
    write_json_object(path, &hooks)?;
    Ok(true)
}

pub(crate) fn configure_conversations_watcher_at(
    cfg_path: &Path,
    hooks_path: Option<&Path>,
    dry_run: bool,
    uninstall: bool,
) -> Result<String, String> {
    let mut cfg = AppConfig::load_from(cfg_path).map_err(|e| e.to_string())?;
    let has_legacy_hook = check_agy_hooks_json_stop(hooks_path);
    let redacted_cfg = redact_home_path(&cfg_path.to_string_lossy());

    if dry_run {
        let action = if uninstall { "disable" } else { "enable" };
        let hook_note = if has_legacy_hook {
            let redacted_hooks = hooks_path
                .map(|p| redact_home_path(&p.to_string_lossy()))
                .unwrap_or_else(|| "~/.gemini/config/hooks.json".to_string());
            format!(" and remove legacy hooks.json Stop entry in {redacted_hooks}")
        } else {
            String::new()
        };
        return Ok(format!(
            "[dry-run] Would {action} zero-flash Antigravity conversations watcher in {redacted_cfg}{hook_note}"
        ));
    }

    cfg.agy_ide_watcher_enabled = !uninstall;
    cfg.save_to(cfg_path).map_err(|e| e.to_string())?;

    let removed_legacy = if let Some(hp) = hooks_path {
        remove_agy_hooks_json_stop(hp)?
    } else {
        false
    };

    let state_word = if uninstall { "Disabled" } else { "Enabled" };
    if removed_legacy {
        let redacted_hooks = hooks_path
            .map(|p| redact_home_path(&p.to_string_lossy()))
            .unwrap_or_else(|| "~/.gemini/config/hooks.json".to_string());
        Ok(format!(
            "{state_word} zero-flash Antigravity conversations watcher in {redacted_cfg} and removed legacy Stop hook from {redacted_hooks}"
        ))
    } else {
        Ok(format!(
            "{state_word} zero-flash Antigravity conversations watcher in {redacted_cfg}"
        ))
    }
}

pub(crate) fn configure_hooks_json_stop_at(
    hooks_path: &Path,
    cli_exe: &str,
    dry_run: bool,
    uninstall: bool,
) -> Result<String, String> {
    let mut hooks = read_json_object(hooks_path)?;
    let redacted = redact_home_path(&hooks_path.to_string_lossy());

    if uninstall {
        hooks.remove("agentpacer");
        if dry_run {
            return Ok(format!(
                "[dry-run] Would remove AgentPacer Stop hook from {redacted}"
            ));
        }
        write_json_object(hooks_path, &hooks)?;
        return Ok(format!("Removed AgentPacer Stop hook from {redacted}"));
    }

    let notify_cmd = format_subcommand(cli_exe, "notify", "agy", false);
    hooks.insert(
        "agentpacer".to_string(),
        json!({
            "Stop": [
                {
                    "type": "command",
                    "command": notify_cmd,
                    "timeout": 5
                }
            ]
        }),
    );

    if dry_run {
        return Ok(format!(
            "[dry-run] Would add Antigravity IDE/2.0/CLI Stop hook in {redacted}"
        ));
    }

    write_json_object(hooks_path, &hooks)?;
    Ok(format!("Configured Antigravity Stop hook in {redacted}"))
}

fn read_json_object(path: &Path) -> Result<serde_json::Map<String, Value>, String> {
    match fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Ok(serde_json::Map::new()),
        Ok(raw) => {
            let val: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            val.as_object()
                .cloned()
                .ok_or_else(|| "hooks file root is not a JSON object".to_string())
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(serde_json::Map::new()),
        Err(err) => Err(err.to_string()),
    }
}

fn write_json_object(path: &Path, map: &serde_json::Map<String, Value>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let body =
        serde_json::to_string_pretty(&Value::Object(map.clone())).map_err(|e| e.to_string())?;
    fs::write(path, format!("{body}\n")).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn active_strategy_defaults_to_zero_flash_conversations_watcher() {
        assert_eq!(
            ACTIVE_AGY_IDE_STRATEGY,
            AgyIdeTriggerKind::ConversationsWatcher
        );
        let backend = active_agy_ide_backend();
        assert_eq!(backend.kind(), AgyIdeTriggerKind::ConversationsWatcher);
        assert!(!backend.requires_cli_binary());
    }

    #[test]
    fn conversations_watcher_toggles_config_and_cleans_legacy_hooks_json() {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        let hooks_path = dir.path().join("hooks.json");

        fs::write(
            &hooks_path,
            serde_json::to_string_pretty(&json!({
                "other-hook": { "Stop": [{ "command": "echo keep" }] },
                "agentpacer": {
                    "Stop": [{
                        "type": "command",
                        "command": "agentpacer notify agy",
                        "timeout": 5
                    }]
                }
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(check_agy_hooks_json_stop(Some(&hooks_path)));

        let msg =
            configure_conversations_watcher_at(&cfg_path, Some(&hooks_path), false, false).unwrap();
        assert!(msg.contains("Enabled zero-flash"));
        assert!(msg.contains("removed legacy Stop hook"));
        assert!(
            AppConfig::load_from(&cfg_path)
                .unwrap()
                .agy_ide_watcher_enabled
        );
        assert!(!check_agy_hooks_json_stop(Some(&hooks_path)));

        let remaining: Value =
            serde_json::from_str(&fs::read_to_string(&hooks_path).unwrap()).unwrap();
        assert!(remaining.get("other-hook").is_some());
        assert!(remaining.get("agentpacer").is_none());

        let disable_msg =
            configure_conversations_watcher_at(&cfg_path, Some(&hooks_path), false, true).unwrap();
        assert!(disable_msg.contains("Disabled zero-flash"));
        assert!(
            !AppConfig::load_from(&cfg_path)
                .unwrap()
                .agy_ide_watcher_enabled
        );
    }

    #[test]
    fn hooks_json_stop_backend_installs_detects_and_uninstalls() {
        let dir = tempdir().unwrap();
        let hooks_path = dir.path().join("hooks.json");

        assert!(backend_for(AgyIdeTriggerKind::HooksJsonStop).requires_cli_binary());
        assert!(!check_agy_hooks_json_stop(Some(&hooks_path)));

        let msg =
            configure_hooks_json_stop_at(&hooks_path, r"C:\tools\agentpacer.exe", false, false)
                .unwrap();
        assert!(msg.contains("Configured Antigravity Stop hook"));
        assert!(check_agy_hooks_json_stop(Some(&hooks_path)));

        let uninstall_msg =
            configure_hooks_json_stop_at(&hooks_path, r"C:\tools\agentpacer.exe", false, true)
                .unwrap();
        assert!(uninstall_msg.contains("Removed AgentPacer Stop hook"));
        assert!(!check_agy_hooks_json_stop(Some(&hooks_path)));
    }
}
