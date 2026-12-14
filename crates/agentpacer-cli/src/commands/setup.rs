use agentpacer_core::paths::{codex_sessions_dir, redact_home_path};
use agentpacer_core::setup::{
    HookTarget, apply_setup, resolve_cli_executable, resolve_tray_executable,
};

use crate::SetupTarget;

/// Non-destructively configure `statusLine` wrapper hooks, IDE `Stop` hooks, or login autostart.
pub fn run(target: SetupTarget, dry_run: bool, uninstall: bool) -> i32 {
    if matches!(target, SetupTarget::Codex) {
        match setup_codex() {
            Ok(()) => return 0,
            Err(err) => {
                eprintln!("Setup failed: {err}");
                return 1;
            }
        }
    }

    let hook_target = match target {
        SetupTarget::Claude => HookTarget::Claude,
        SetupTarget::ClaudeIde => HookTarget::ClaudeIde,
        SetupTarget::Agy => HookTarget::Agy,
        SetupTarget::AgyIde => HookTarget::AgyIde,
        SetupTarget::Autostart => HookTarget::Autostart,
        SetupTarget::Codex => unreachable!(),
    };

    let cli_exe = std::env::current_exe()
        .ok()
        .or_else(resolve_cli_executable)
        .unwrap_or_else(|| std::path::PathBuf::from("agentpacer"));
    let tray_exe = resolve_tray_executable();

    match apply_setup(hook_target, &cli_exe, &tray_exe, dry_run, uninstall) {
        Ok(msg) => {
            println!("{msg}");
            0
        }
        Err(err) => {
            eprintln!("Setup failed: {err}");
            1
        }
    }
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
