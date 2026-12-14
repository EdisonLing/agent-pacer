//! Non-destructive hook installation, inspection, and autostart configuration shared between CLI and tray UI.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;
use serde_json::{Value, json};

use crate::config::AppConfig;
use crate::paths::{
    agy_hooks_path, agy_settings_path, app_config_dir, claude_settings_path, codex_sessions_dir,
    config_file_path, redact_home_path,
};

/// Supported hook and startup setup targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookTarget {
    Claude,
    ClaudeIde,
    Agy,
    AgyIde,
    Autostart,
}

impl HookTarget {
    pub fn from_str_id(id: &str) -> Option<Self> {
        match id.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Self::Claude),
            "claude-ide" | "claude_ide" => Some(Self::ClaudeIde),
            "agy" => Some(Self::Agy),
            "agy-ide" | "agy_ide" => Some(Self::AgyIde),
            "autostart" => Some(Self::Autostart),
            _ => None,
        }
    }
}

/// Snapshot of installed vendor CLIs, live hook configuration, Codex logs, and autostart status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SetupStatus {
    pub claude_cli_installed: bool,
    pub codex_cli_installed: bool,
    pub agy_cli_installed: bool,
    pub claude_hook: bool,
    pub claude_ide_hook: bool,
    pub agy_hook: bool,
    pub agy_ide_hook: bool,
    pub codex_sessions_exists: bool,
    pub autostart: bool,
    pub cli_binary_available: bool,
}

/// Format an `agentpacer <subcommand> <subprovider>` hook command safely across Windows and Unix shells.
pub fn format_subcommand(
    exe: &str,
    subcommand: &str,
    subprovider: &str,
    posix_slashes: bool,
) -> String {
    let formatted = if posix_slashes {
        exe.replace('\\', "/")
    } else {
        exe.to_string()
    };
    let needs_quotes = formatted.chars().any(|c| {
        c.is_whitespace()
            || matches!(
                c,
                '&' | '|' | '<' | '>' | '^' | '(' | ')' | '"' | '\'' | ';' | '$' | '%'
            )
    });
    if needs_quotes {
        format!("\"{formatted}\" {subcommand} {subprovider}")
    } else {
        format!("{formatted} {subcommand} {subprovider}")
    }
}

/// Locate the `agentpacer` CLI binary (preferring a sibling next to the running executable).
pub fn resolve_cli_executable() -> Option<PathBuf> {
    if let Ok(curr) = std::env::current_exe() {
        let stem = curr
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        if stem.as_deref() == Some("agentpacer") && curr.is_file() {
            return Some(curr);
        }
        let bin_name = if cfg!(windows) {
            "agentpacer.exe"
        } else {
            "agentpacer"
        };
        let sibling = curr.with_file_name(bin_name);
        if sibling.is_file() {
            return Some(sibling);
        }
    }
    which::which("agentpacer").ok()
}

/// Locate the `agentpacer-tray` GUI binary (preferring the current or sibling executable).
pub fn resolve_tray_executable() -> PathBuf {
    let fallback_name = if cfg!(windows) {
        "agentpacer-tray.exe"
    } else {
        "agentpacer-tray"
    };
    if let Ok(curr) = std::env::current_exe() {
        let stem = curr
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        if stem.as_deref() == Some("agentpacer-tray") && curr.is_file() {
            return curr;
        }
        let sibling = curr.with_file_name(fallback_name);
        if sibling.is_file() {
            return sibling;
        }
    }
    which::which("agentpacer-tray").unwrap_or_else(|_| PathBuf::from(fallback_name))
}

fn configure_hidden_std_command(cmd: &mut Command) {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

fn check_statusline_hook(path: Option<&Path>, needle: &str) -> bool {
    path.and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            let enabled = v
                .get("statusLine")
                .and_then(|sl| sl.get("enabled"))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            v.get("statusLine")
                .and_then(|sl| sl.get("command"))
                .and_then(Value::as_str)
                .map(|c| c.contains(needle) && enabled)
        })
        .unwrap_or(false)
}

/// Check whether Claude CLI `statusLine` hook (`ingest claude`) is configured.
pub fn check_claude_hook(path: Option<&Path>) -> bool {
    check_statusline_hook(path, "ingest claude")
}

/// Check whether Antigravity CLI `statusLine` hook (`ingest agy`) is configured.
pub fn check_agy_hook(path: Option<&Path>) -> bool {
    check_statusline_hook(path, "ingest agy")
}

/// Check whether Antigravity IDE / 2.0 / CLI `Stop` hook (`notify agy`) is configured in `hooks.json`.
pub fn check_agy_ide_hook(path: Option<&Path>) -> bool {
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

/// Check whether Claude IDE / CLI `Stop` hook (`notify claude`) is configured in `settings.json`.
pub fn check_claude_ide_hook(path: Option<&Path>) -> bool {
    path.and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<Value>(&s).ok())
        .and_then(|v| {
            let stop = v.get("hooks")?.get("Stop")?.as_array()?;
            Some(stop.iter().any(claude_entry_is_agentpacer))
        })
        .unwrap_or(false)
}

/// Check whether Windows login autostart Run entry is present.
pub fn check_autostart_enabled() -> bool {
    #[cfg(windows)]
    {
        let mut cmd = Command::new("reg");
        configure_hidden_std_command(&mut cmd);
        cmd.args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run",
            "/v",
            "AgentPacer",
        ]);
        cmd.output().is_ok_and(|out| out.status.success())
    }
    #[cfg(not(windows))]
    {
        false
    }
}

/// Inspect installed vendor CLIs, configured hooks, Codex session logs, and autostart status.
pub fn inspect_setup_status() -> SetupStatus {
    SetupStatus {
        claude_cli_installed: which::which("claude").is_ok(),
        codex_cli_installed: which::which("codex").is_ok(),
        agy_cli_installed: which::which("agy").is_ok(),
        claude_hook: check_claude_hook(claude_settings_path().as_deref()),
        claude_ide_hook: check_claude_ide_hook(claude_settings_path().as_deref()),
        agy_hook: check_agy_hook(agy_settings_path().as_deref()),
        agy_ide_hook: check_agy_ide_hook(agy_hooks_path().as_deref()),
        codex_sessions_exists: codex_sessions_dir().is_some_and(|p| p.exists()),
        autostart: check_autostart_enabled(),
        cli_binary_available: resolve_cli_executable().is_some(),
    }
}

/// Non-destructively install or remove a hook/autostart target.
pub fn apply_setup(
    target: HookTarget,
    cli_exe: &Path,
    tray_exe: &Path,
    dry_run: bool,
    uninstall: bool,
) -> Result<String, String> {
    let exe_str = cli_exe.to_string_lossy();
    match target {
        HookTarget::Claude => setup_claude(&exe_str, dry_run, uninstall),
        HookTarget::ClaudeIde => setup_claude_ide(&exe_str, dry_run, uninstall),
        HookTarget::Agy => setup_agy(&exe_str, dry_run, uninstall),
        HookTarget::AgyIde => setup_agy_ide(&exe_str, dry_run, uninstall),
        HookTarget::Autostart => setup_autostart(tray_exe, dry_run, uninstall),
    }
}

/// Enable live CLI + IDE hooks for every detected vendor CLI (`claude` and/or `agy`).
pub fn enable_all_detected_hooks(cli_exe: &Path) -> Result<SetupStatus, String> {
    let exe_str = cli_exe.to_string_lossy();
    let has_claude = which::which("claude").is_ok();
    let has_agy = which::which("agy").is_ok();

    if has_claude {
        setup_claude(&exe_str, false, false)?;
        setup_claude_ide(&exe_str, false, false)?;
    }
    if has_agy {
        setup_agy(&exe_str, false, false)?;
        setup_agy_ide(&exe_str, false, false)?;
    }
    if !has_claude && !has_agy {
        // Still allow Antigravity IDE/2.0 global hooks.json when only desktop IDE is used.
        setup_agy_ide(&exe_str, false, false)?;
    }

    Ok(inspect_setup_status())
}

fn read_json_object(path: &Path) -> Result<serde_json::Map<String, Value>, String> {
    match fs::read_to_string(path) {
        Ok(raw) if raw.trim().is_empty() => Ok(serde_json::Map::new()),
        Ok(raw) => {
            let val: Value = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
            val.as_object()
                .cloned()
                .ok_or_else(|| "settings file root is not a JSON object".to_string())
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

fn setup_claude(cli_exe: &str, dry_run: bool, uninstall: bool) -> Result<String, String> {
    let settings_path =
        claude_settings_path().ok_or_else(|| "unable to resolve home directory".to_string())?;
    let cfg_path = config_file_path(&app_config_dir());
    let mut cfg = AppConfig::load_from(&cfg_path).map_err(|e| e.to_string())?;
    let mut settings = read_json_object(&settings_path)?;

    if uninstall {
        if let Some(prev) = cfg.claude_statusline_passthrough.take() {
            settings.insert(
                "statusLine".to_string(),
                json!({ "type": "command", "command": prev }),
            );
        } else {
            settings.remove("statusLine");
        }
        if dry_run {
            return Ok(format!(
                "[dry-run] Would restore Claude statusLine in {}",
                redact_home_path(&settings_path.to_string_lossy())
            ));
        }
        write_json_object(&settings_path, &settings)?;
        cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
        return Ok(format!(
            "Restored Claude statusLine in {}",
            redact_home_path(&settings_path.to_string_lossy())
        ));
    }

    let ingest_cmd = format_subcommand(cli_exe, "ingest", "claude", cfg!(windows));
    if let Some(existing_cmd) = settings
        .get("statusLine")
        .and_then(|v| v.get("command"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains("ingest claude"))
    {
        cfg.claude_statusline_passthrough = Some(existing_cmd.to_string());
    }

    settings.insert(
        "statusLine".to_string(),
        json!({
            "type": "command",
            "command": ingest_cmd,
        }),
    );

    if dry_run {
        return Ok(format!(
            "[dry-run] Would update {} with statusLine wrapper (passthrough preserved: {})",
            redact_home_path(&settings_path.to_string_lossy()),
            cfg.claude_statusline_passthrough.is_some()
        ));
    }

    cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
    write_json_object(&settings_path, &settings)?;
    Ok(format!(
        "Configured Claude statusLine in {} (passthrough preserved: {})",
        redact_home_path(&settings_path.to_string_lossy()),
        cfg.claude_statusline_passthrough.is_some()
    ))
}

fn setup_agy(cli_exe: &str, dry_run: bool, uninstall: bool) -> Result<String, String> {
    let settings_path =
        agy_settings_path().ok_or_else(|| "unable to resolve home directory".to_string())?;
    let cfg_path = config_file_path(&app_config_dir());
    let mut cfg = AppConfig::load_from(&cfg_path).map_err(|e| e.to_string())?;
    let mut settings = read_json_object(&settings_path)?;

    if uninstall {
        if let Some(prev) = cfg.agy_statusline_passthrough.take() {
            settings.insert(
                "statusLine".to_string(),
                json!({ "type": "command", "command": prev, "enabled": true }),
            );
        } else {
            settings.insert(
                "statusLine".to_string(),
                json!({ "type": "", "command": "", "enabled": false }),
            );
        }
        if dry_run {
            return Ok(format!(
                "[dry-run] Would restore Antigravity statusLine in {}",
                redact_home_path(&settings_path.to_string_lossy())
            ));
        }
        write_json_object(&settings_path, &settings)?;
        cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
        return Ok(format!(
            "Restored Antigravity statusLine in {}",
            redact_home_path(&settings_path.to_string_lossy())
        ));
    }

    let ingest_cmd = format_subcommand(cli_exe, "ingest", "agy", false);
    if let Some(existing_cmd) = settings
        .get("statusLine")
        .and_then(|v| v.get("command"))
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.contains("ingest agy"))
    {
        cfg.agy_statusline_passthrough = Some(existing_cmd.to_string());
    }

    settings.insert(
        "statusLine".to_string(),
        json!({
            "type": "command",
            "command": ingest_cmd,
            "enabled": true,
            "stack_with_default": true,
        }),
    );

    if dry_run {
        return Ok(format!(
            "[dry-run] Would update {} with statusLine hook (stack_with_default: true)",
            redact_home_path(&settings_path.to_string_lossy())
        ));
    }

    cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
    write_json_object(&settings_path, &settings)?;
    Ok(format!(
        "Configured Antigravity statusLine in {} (stack_with_default: true)",
        redact_home_path(&settings_path.to_string_lossy())
    ))
}

fn setup_agy_ide(cli_exe: &str, dry_run: bool, uninstall: bool) -> Result<String, String> {
    let hooks_path =
        agy_hooks_path().ok_or_else(|| "unable to resolve home directory".to_string())?;
    let mut hooks = read_json_object(&hooks_path)?;

    if uninstall {
        hooks.remove("agentpacer");
        if dry_run {
            return Ok(format!(
                "[dry-run] Would remove AgentPacer Stop hook from {}",
                redact_home_path(&hooks_path.to_string_lossy())
            ));
        }
        write_json_object(&hooks_path, &hooks)?;
        return Ok(format!(
            "Removed AgentPacer Stop hook from {}",
            redact_home_path(&hooks_path.to_string_lossy())
        ));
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
            "[dry-run] Would add Antigravity IDE/2.0/CLI Stop hook in {}",
            redact_home_path(&hooks_path.to_string_lossy())
        ));
    }

    write_json_object(&hooks_path, &hooks)?;
    Ok(format!(
        "Configured Antigravity Stop hook in {}",
        redact_home_path(&hooks_path.to_string_lossy())
    ))
}

fn claude_entry_is_agentpacer(entry: &Value) -> bool {
    entry
        .get("hooks")
        .and_then(Value::as_array)
        .is_some_and(|arr| {
            arr.iter().any(|item| {
                item.get("command")
                    .and_then(Value::as_str)
                    .is_some_and(|cmd| cmd.contains("notify claude"))
            })
        })
}

fn setup_claude_ide(cli_exe: &str, dry_run: bool, uninstall: bool) -> Result<String, String> {
    let settings_path =
        claude_settings_path().ok_or_else(|| "unable to resolve home directory".to_string())?;
    let mut settings = read_json_object(&settings_path)?;

    let mut hooks_map = match settings.get("hooks") {
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Err("Claude settings.hooks is not a JSON object".to_string()),
        None => serde_json::Map::new(),
    };

    let mut stop_entries = match hooks_map.get("Stop") {
        Some(Value::Array(arr)) => arr.clone(),
        Some(_) => return Err("Claude settings.hooks.Stop is not a JSON array".to_string()),
        None => Vec::new(),
    };

    stop_entries.retain(|entry| !claude_entry_is_agentpacer(entry));

    if uninstall {
        if stop_entries.is_empty() {
            hooks_map.remove("Stop");
        } else {
            hooks_map.insert("Stop".to_string(), Value::Array(stop_entries));
        }
        if hooks_map.is_empty() {
            settings.remove("hooks");
        } else {
            settings.insert("hooks".to_string(), Value::Object(hooks_map));
        }

        if dry_run {
            return Ok(format!(
                "[dry-run] Would remove AgentPacer Claude Stop hook from {}",
                redact_home_path(&settings_path.to_string_lossy())
            ));
        }
        write_json_object(&settings_path, &settings)?;
        return Ok(format!(
            "Removed AgentPacer Claude Stop hook from {}",
            redact_home_path(&settings_path.to_string_lossy())
        ));
    }

    let notify_cmd = format_subcommand(cli_exe, "notify", "claude", cfg!(windows));
    stop_entries.push(json!({
        "hooks": [
            {
                "type": "command",
                "command": notify_cmd,
                "timeout": 5
            }
        ]
    }));
    hooks_map.insert("Stop".to_string(), Value::Array(stop_entries));
    settings.insert("hooks".to_string(), Value::Object(hooks_map));

    if dry_run {
        return Ok(format!(
            "[dry-run] Would configure Claude IDE/CLI Stop hook in {}",
            redact_home_path(&settings_path.to_string_lossy())
        ));
    }

    write_json_object(&settings_path, &settings)?;
    Ok(format!(
        "Configured Claude Stop hook in {}",
        redact_home_path(&settings_path.to_string_lossy())
    ))
}

fn setup_autostart(tray_exe: &Path, dry_run: bool, uninstall: bool) -> Result<String, String> {
    #[cfg(windows)]
    {
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let value_name = "AgentPacer";

        if dry_run {
            if uninstall {
                return Ok(format!(
                    "[dry-run] Would remove Windows Run entry {key}\\{value_name}"
                ));
            }
            return Ok(format!(
                "[dry-run] Would set Windows Run entry {key}\\{value_name} -> {}",
                redact_home_path(&tray_exe.to_string_lossy())
            ));
        }

        if uninstall && !check_autostart_enabled() {
            return Ok(format!(
                "Windows login autostart entry ({value_name}) is already removed."
            ));
        }

        let mut cmd = Command::new("reg");
        configure_hidden_std_command(&mut cmd);
        if uninstall {
            cmd.args(["delete", key, "/v", value_name, "/f"]);
        } else {
            let quoted = format!("\"{}\"", tray_exe.to_string_lossy());
            cmd.args([
                "add", key, "/v", value_name, "/t", "REG_SZ", "/d", &quoted, "/f",
            ]);
        }

        let out = cmd.output().map_err(|e| e.to_string())?;
        if !out.status.success() {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("reg.exe failed: {}", stderr.trim()));
        }

        if uninstall {
            Ok(format!(
                "Removed Windows login autostart entry ({value_name})."
            ))
        } else {
            Ok(format!(
                "Configured Windows login autostart ({value_name} -> {}).",
                redact_home_path(&tray_exe.to_string_lossy())
            ))
        }
    }

    #[cfg(not(windows))]
    {
        let _ = (tray_exe, dry_run, uninstall);
        Ok(
            "Autostart setup is currently implemented for Windows Run registry keys; on macOS/Linux add `agentpacer-tray` to your desktop session autostart."
                .to_string(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn omits_quotes_when_path_has_no_spaces_or_shell_metacharacters() {
        assert_eq!(
            format_subcommand(
                r"C:\tools\agentpacer\agentpacer.exe",
                "ingest",
                "agy",
                false
            ),
            r"C:\tools\agentpacer\agentpacer.exe ingest agy"
        );
        assert_eq!(
            format_subcommand(
                r"C:\tools\agentpacer\agentpacer.exe",
                "notify",
                "claude",
                true
            ),
            "C:/tools/agentpacer/agentpacer.exe notify claude"
        );
    }

    #[test]
    fn quotes_path_when_spaces_are_present() {
        assert_eq!(
            format_subcommand(
                r"C:\Program Files\AgentPacer\agentpacer.exe",
                "ingest",
                "agy",
                false
            ),
            r#""C:\Program Files\AgentPacer\agentpacer.exe" ingest agy"#
        );
        assert_eq!(
            format_subcommand(
                r"C:\Program Files\AgentPacer\agentpacer.exe",
                "ingest",
                "claude",
                true
            ),
            r#""C:/Program Files/AgentPacer/agentpacer.exe" ingest claude"#
        );
    }

    #[test]
    fn quotes_path_when_shell_metacharacters_are_present() {
        assert_eq!(
            format_subcommand(r"C:\tools\dev(x64)\agentpacer.exe", "notify", "agy", false),
            r#""C:\tools\dev(x64)\agentpacer.exe" notify agy"#
        );
        assert_eq!(
            format_subcommand(r"C:\tools\a&b\agentpacer.exe", "ingest", "agy", false),
            r#""C:\tools\a&b\agentpacer.exe" ingest agy"#
        );
        assert_eq!(
            format_subcommand(r"C:\tools\%TEMP%\agentpacer.exe", "ingest", "agy", false),
            r#""C:\tools\%TEMP%\agentpacer.exe" ingest agy"#
        );
    }

    #[test]
    fn parses_hook_target_identifiers() {
        assert_eq!(HookTarget::from_str_id("claude"), Some(HookTarget::Claude));
        assert_eq!(
            HookTarget::from_str_id("claude-ide"),
            Some(HookTarget::ClaudeIde)
        );
        assert_eq!(HookTarget::from_str_id("agy"), Some(HookTarget::Agy));
        assert_eq!(HookTarget::from_str_id("agy-ide"), Some(HookTarget::AgyIde));
        assert_eq!(
            HookTarget::from_str_id("autostart"),
            Some(HookTarget::Autostart)
        );
        assert_eq!(HookTarget::from_str_id("unknown"), None);
    }
}
