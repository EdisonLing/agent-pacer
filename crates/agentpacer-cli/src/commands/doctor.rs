use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{
    agy_hooks_path, agy_settings_path, app_config_dir, app_data_dir, claude_settings_path,
    codex_sessions_dir, config_file_path, redact_home_path, state_file_path,
};
use serde::Serialize;

use super::configure_hidden_command;

#[derive(Debug, Serialize)]
struct CliCheck {
    name: &'static str,
    installed: bool,
    version: Option<String>,
}

#[derive(Debug, Serialize)]
struct HookCheck {
    provider: &'static str,
    settings_path: Option<String>,
    configured: bool,
    passthrough_saved: bool,
}

#[derive(Debug, Serialize)]
struct DoctorReport {
    clis: Vec<CliCheck>,
    hooks: Vec<HookCheck>,
    codex_sessions_dir: Option<String>,
    codex_sessions_exists: bool,
    data_dir: String,
    state_exists: bool,
    config_path: String,
    service_endpoint: String,
    service_reachable: bool,
}

/// Inspect installed vendor CLIs, hook wiring, state store, and service reachability (redacted).
pub fn run(json: bool) -> i32 {
    let data_dir = app_data_dir();
    let cfg_dir = app_config_dir();
    let cfg_path = config_file_path(&cfg_dir);
    let cfg = AppConfig::load_from(&cfg_path).unwrap_or_default();

    let clis = vec![probe_cli("claude"), probe_cli("codex"), probe_cli("agy")];

    let hooks = vec![
        check_hook(
            "claude",
            claude_settings_path().as_deref(),
            "ingest claude",
            cfg.claude_statusline_passthrough.is_some(),
        ),
        check_claude_ide_hook(claude_settings_path().as_deref()),
        check_hook(
            "agy",
            agy_settings_path().as_deref(),
            "ingest agy",
            cfg.agy_statusline_passthrough.is_some(),
        ),
        check_agy_ide_hook(agy_hooks_path().as_deref()),
    ];

    let codex_dir = codex_sessions_dir();
    let codex_exists = codex_dir.as_ref().is_some_and(|p| p.exists());
    let state_exists = state_file_path(&data_dir).exists();
    let service_endpoint = format!("{}:{}", cfg.host, cfg.port);
    let service_reachable = service_endpoint
        .parse::<SocketAddr>()
        .ok()
        .is_some_and(|addr| TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok());

    let report = DoctorReport {
        clis,
        hooks,
        codex_sessions_dir: codex_dir.map(|p| redact_home_path(&p.to_string_lossy())),
        codex_sessions_exists: codex_exists,
        data_dir: redact_home_path(&data_dir.to_string_lossy()),
        state_exists,
        config_path: redact_home_path(&cfg_path.to_string_lossy()),
        service_endpoint,
        service_reachable,
    };

    if json {
        match serde_json::to_string_pretty(&report) {
            Ok(s) => {
                println!("{s}");
                0
            }
            Err(err) => {
                eprintln!("Failed to serialize doctor report: {err}");
                1
            }
        }
    } else {
        print_human(&report);
        0
    }
}

fn print_human(r: &DoctorReport) {
    println!("AgentPacer Doctor (redacted)");
    println!("============================");
    println!(
        "Data dir:   {} (state.json: {})",
        r.data_dir,
        if r.state_exists {
            "present"
        } else {
            "not yet created"
        }
    );
    println!("Config:     {}", r.config_path);
    println!(
        "Service:    http://{} ({})",
        r.service_endpoint,
        if r.service_reachable {
            "reachable"
        } else {
            "stopped"
        }
    );
    println!();
    println!("Provider CLIs:");
    for c in &r.clis {
        let ver = c.version.as_deref().unwrap_or("not found");
        println!("  - {:<8} installed={} ({})", c.name, c.installed, ver);
    }
    println!();
    println!("Hooks & Logs:");
    for h in &r.hooks {
        let path = h.settings_path.as_deref().unwrap_or("-");
        println!(
            "  - {:<8} configured={} passthrough={} ({})",
            h.provider, h.configured, h.passthrough_saved, path
        );
    }
    println!(
        "  - codex    sessions_dir={} ({})",
        if r.codex_sessions_exists {
            "present"
        } else {
            "missing"
        },
        r.codex_sessions_dir.as_deref().unwrap_or("-")
    );
}

fn probe_cli(name: &'static str) -> CliCheck {
    let Ok(bin) = which::which(name) else {
        return CliCheck {
            name,
            installed: false,
            version: None,
        };
    };

    let mut cmd = build_version_command(&bin);
    configure_hidden_command(&mut cmd);

    let version = cmd.output().ok().and_then(|out| {
        if !out.status.success() {
            return None;
        }
        let line = String::from_utf8_lossy(&out.stdout)
            .lines()
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        if line.is_empty() {
            None
        } else {
            Some(redact_home_path(&line))
        }
    });

    CliCheck {
        name,
        installed: true,
        version,
    }
}

fn build_version_command(bin: &Path) -> Command {
    #[cfg(windows)]
    {
        let ext = bin
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(ext.as_deref(), Some("cmd" | "bat")) {
            let mut cmd = Command::new("cmd");
            cmd.args(["/C", &bin.to_string_lossy(), "--version"]);
            return cmd;
        }
    }
    let mut cmd = Command::new(bin);
    cmd.arg("--version");
    cmd
}

fn check_hook(
    provider: &'static str,
    path: Option<&Path>,
    needle: &str,
    passthrough_saved: bool,
) -> HookCheck {
    let redacted = path.map(|p| redact_home_path(&p.to_string_lossy()));
    let configured = path
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            v.get("statusLine")
                .and_then(|sl| sl.get("command"))
                .and_then(|c| c.as_str())
                .map(|c| c.contains(needle) && sl_enabled(&v))
        })
        .unwrap_or(false);

    HookCheck {
        provider,
        settings_path: redacted,
        configured,
        passthrough_saved,
    }
}

fn sl_enabled(v: &serde_json::Value) -> bool {
    v.get("statusLine")
        .and_then(|sl| sl.get("enabled"))
        .and_then(|e| e.as_bool())
        .unwrap_or(true)
}

fn check_agy_ide_hook(path: Option<&Path>) -> HookCheck {
    let redacted = path.map(|p| redact_home_path(&p.to_string_lossy()));
    let configured = path
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            let entry = v.get("agentpacer")?;
            let enabled = entry
                .get("enabled")
                .and_then(|e| e.as_bool())
                .unwrap_or(true);
            let has_stop = entry
                .get("Stop")
                .and_then(|arr| arr.as_array())
                .is_some_and(|arr| {
                    arr.iter().any(|h| {
                        h.get("command")
                            .and_then(|c| c.as_str())
                            .is_some_and(|cmd| cmd.contains("notify agy"))
                    })
                });
            Some(enabled && has_stop)
        })
        .unwrap_or(false);

    HookCheck {
        provider: "agy-ide",
        settings_path: redacted,
        configured,
        passthrough_saved: false,
    }
}

fn check_claude_ide_hook(path: Option<&Path>) -> HookCheck {
    let redacted = path.map(|p| redact_home_path(&p.to_string_lossy()));
    let configured = path
        .and_then(|p| fs::read_to_string(p).ok())
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .and_then(|v| {
            let stop = v.get("hooks")?.get("Stop")?.as_array()?;
            Some(stop.iter().any(|group| {
                group
                    .get("hooks")
                    .and_then(|arr| arr.as_array())
                    .is_some_and(|arr| {
                        arr.iter().any(|h| {
                            h.get("command")
                                .and_then(|c| c.as_str())
                                .is_some_and(|cmd| cmd.contains("notify claude"))
                        })
                    })
            }))
        })
        .unwrap_or(false);

    HookCheck {
        provider: "claude-ide",
        settings_path: redacted,
        configured,
        passthrough_saved: false,
    }
}
