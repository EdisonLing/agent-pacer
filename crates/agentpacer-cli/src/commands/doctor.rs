use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use agentpacer_core::agy_ide::{
    AgyIdeTriggerKind, active_agy_ide_backend, check_agy_hooks_json_stop,
};
use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{
    agy_hooks_path, agy_settings_path, app_config_dir, app_data_dir, claude_settings_path,
    codex_sessions_dir, config_file_path, redact_home_path, state_file_path,
};
use agentpacer_core::setup::{check_agy_hook, check_claude_hook, check_claude_ide_hook};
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
    legacy_agy_hooks_entry: bool,
}

/// Inspect installed vendor CLIs, hook wiring, state store, and service reachability (redacted).
pub fn run(json: bool) -> i32 {
    let data_dir = app_data_dir();
    let cfg_dir = app_config_dir();
    let cfg_path = config_file_path(&cfg_dir);
    let cfg = AppConfig::load_from(&cfg_path).unwrap_or_default();

    let clis = vec![probe_cli("claude"), probe_cli("codex"), probe_cli("agy")];

    let claude_path = claude_settings_path();
    let agy_path = agy_settings_path();
    let agy_ide_path = agy_hooks_path();
    let agy_ide = active_agy_ide_backend();
    let legacy_agy_hooks_entry = agy_ide.kind() == AgyIdeTriggerKind::ConversationsWatcher
        && check_agy_hooks_json_stop(agy_ide_path.as_deref());

    let hooks = vec![
        HookCheck {
            provider: "claude",
            settings_path: claude_path
                .as_deref()
                .map(|p| redact_home_path(&p.to_string_lossy())),
            configured: check_claude_hook(claude_path.as_deref()),
            passthrough_saved: cfg.claude_statusline_passthrough.is_some(),
        },
        HookCheck {
            provider: "claude-ide",
            settings_path: claude_path
                .as_deref()
                .map(|p| redact_home_path(&p.to_string_lossy())),
            configured: check_claude_ide_hook(claude_path.as_deref()),
            passthrough_saved: false,
        },
        HookCheck {
            provider: "agy",
            settings_path: agy_path
                .as_deref()
                .map(|p| redact_home_path(&p.to_string_lossy())),
            configured: check_agy_hook(agy_path.as_deref()),
            passthrough_saved: cfg.agy_statusline_passthrough.is_some(),
        },
        HookCheck {
            provider: "agy-ide",
            settings_path: agy_ide
                .target_path()
                .as_deref()
                .map(|p| redact_home_path(&p.to_string_lossy())),
            configured: agy_ide.is_configured(),
            passthrough_saved: false,
        },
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
        legacy_agy_hooks_entry,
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
    if r.legacy_agy_hooks_entry {
        println!(
            "  note: legacy hooks.json Stop entry detected; run 'agentpacer setup agy-ide' to clean up"
        );
    }
}

fn probe_cli(name: &'static str) -> CliCheck {
    let Some(bin) = agentpacer_core::providers::resolve_vendor_cli(name) else {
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
