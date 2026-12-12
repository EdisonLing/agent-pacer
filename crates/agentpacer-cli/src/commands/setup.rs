use std::fs;
use std::path::Path;

use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{
    agy_settings_path, app_config_dir, claude_settings_path, codex_sessions_dir, config_file_path,
    redact_home_path,
};
use serde_json::{Value, json};

use crate::SetupTarget;

/// Non-destructively configure `statusLine` wrapper hooks or login autostart.
pub fn run(target: SetupTarget, dry_run: bool, uninstall: bool) -> i32 {
    let res = match target {
        SetupTarget::Claude => setup_claude(dry_run, uninstall),
        SetupTarget::Agy => setup_agy(dry_run, uninstall),
        SetupTarget::Codex => setup_codex(),
        SetupTarget::Autostart => setup_autostart(dry_run, uninstall),
    };

    match res {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Setup failed: {err}");
            1
        }
    }
}

fn self_ingest_command(subprovider: &str, posix_slashes: bool) -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| "agentpacer".to_string());
    format_ingest_command(&exe, subprovider, posix_slashes)
}

fn format_ingest_command(exe: &str, subprovider: &str, posix_slashes: bool) -> String {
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
        format!("\"{formatted}\" ingest {subprovider}")
    } else {
        format!("{formatted} ingest {subprovider}")
    }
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

fn setup_claude(dry_run: bool, uninstall: bool) -> Result<(), String> {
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
            println!(
                "[dry-run] Would restore Claude statusLine in {}",
                redact_home_path(&settings_path.to_string_lossy())
            );
            return Ok(());
        }
        write_json_object(&settings_path, &settings)?;
        cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
        println!(
            "Restored Claude statusLine in {}",
            redact_home_path(&settings_path.to_string_lossy())
        );
        return Ok(());
    }

    let ingest_cmd = self_ingest_command("claude", cfg!(windows));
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
        println!(
            "[dry-run] Would update {} with statusLine wrapper (passthrough preserved: {})",
            redact_home_path(&settings_path.to_string_lossy()),
            cfg.claude_statusline_passthrough.is_some()
        );
        return Ok(());
    }

    cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
    write_json_object(&settings_path, &settings)?;
    println!(
        "Configured Claude statusLine in {} (passthrough preserved: {})",
        redact_home_path(&settings_path.to_string_lossy()),
        cfg.claude_statusline_passthrough.is_some()
    );
    Ok(())
}

fn setup_agy(dry_run: bool, uninstall: bool) -> Result<(), String> {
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
            println!(
                "[dry-run] Would restore Antigravity statusLine in {}",
                redact_home_path(&settings_path.to_string_lossy())
            );
            return Ok(());
        }
        write_json_object(&settings_path, &settings)?;
        cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
        println!(
            "Restored Antigravity statusLine in {}",
            redact_home_path(&settings_path.to_string_lossy())
        );
        return Ok(());
    }

    let ingest_cmd = self_ingest_command("agy", false);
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
        println!(
            "[dry-run] Would update {} with statusLine hook (stack_with_default: true)",
            redact_home_path(&settings_path.to_string_lossy())
        );
        return Ok(());
    }

    cfg.save_to(&cfg_path).map_err(|e| e.to_string())?;
    write_json_object(&settings_path, &settings)?;
    println!(
        "Configured Antigravity statusLine in {} (stack_with_default: true)",
        redact_home_path(&settings_path.to_string_lossy())
    );
    Ok(())
}

fn setup_codex() -> Result<(), String> {
    let Some(dir) = codex_sessions_dir() else {
        return Err("unable to resolve Codex sessions directory".to_string());
    };
    let redacted = redact_home_path(&dir.to_string_lossy());
    if dir.exists() {
        println!("Codex requires no hook edits; rollout logs detected at {redacted}");
    } else {
        println!(
            "Codex requires no hook edits; rollout logs will be read from {redacted} once created."
        );
    }
    Ok(())
}

fn setup_autostart(dry_run: bool, uninstall: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        use std::process::Command;

        let tray_exe = std::env::current_exe()
            .map(|p| p.with_file_name("agentpacer-tray.exe"))
            .unwrap_or_else(|_| std::path::PathBuf::from("agentpacer-tray.exe"));
        let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
        let value_name = "AgentPacer";

        if dry_run {
            if uninstall {
                println!("[dry-run] Would remove Windows Run entry {key}\\{value_name}");
            } else {
                println!(
                    "[dry-run] Would set Windows Run entry {key}\\{value_name} -> {}",
                    redact_home_path(&tray_exe.to_string_lossy())
                );
            }
            return Ok(());
        }

        let mut cmd = Command::new("reg");
        super::configure_hidden_command(&mut cmd);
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
            println!("Removed Windows login autostart entry ({value_name}).");
        } else {
            println!(
                "Configured Windows login autostart ({value_name} -> {}).",
                redact_home_path(&tray_exe.to_string_lossy())
            );
        }
        Ok(())
    }

    #[cfg(not(windows))]
    {
        let _ = (dry_run, uninstall);
        println!(
            "Autostart setup is currently implemented for Windows Run registry keys; on macOS/Linux add `agentpacer-tray` to your desktop session autostart."
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::format_ingest_command;

    #[test]
    fn omits_quotes_when_path_has_no_spaces_or_shell_metacharacters() {
        assert_eq!(
            format_ingest_command(r"C:\tools\agentpacer\agentpacer.exe", "agy", false),
            r"C:\tools\agentpacer\agentpacer.exe ingest agy"
        );
        assert_eq!(
            format_ingest_command(r"C:\tools\agentpacer\agentpacer.exe", "claude", true),
            "C:/tools/agentpacer/agentpacer.exe ingest claude"
        );
    }

    #[test]
    fn quotes_path_when_spaces_are_present() {
        assert_eq!(
            format_ingest_command(r"C:\Program Files\AgentPacer\agentpacer.exe", "agy", false),
            r#""C:\Program Files\AgentPacer\agentpacer.exe" ingest agy"#
        );
        assert_eq!(
            format_ingest_command(
                r"C:\Program Files\AgentPacer\agentpacer.exe",
                "claude",
                true
            ),
            r#""C:/Program Files/AgentPacer/agentpacer.exe" ingest claude"#
        );
    }

    #[test]
    fn quotes_path_when_shell_metacharacters_are_present() {
        assert_eq!(
            format_ingest_command(r"C:\tools\dev(x64)\agentpacer.exe", "agy", false),
            r#""C:\tools\dev(x64)\agentpacer.exe" ingest agy"#
        );
        assert_eq!(
            format_ingest_command(r"C:\tools\a&b\agentpacer.exe", "agy", false),
            r#""C:\tools\a&b\agentpacer.exe" ingest agy"#
        );
        assert_eq!(
            format_ingest_command(r"C:\tools\%TEMP%\agentpacer.exe", "agy", false),
            r#""C:\tools\%TEMP%\agentpacer.exe" ingest agy"#
        );
    }
}
