use std::io::{self, Read, Write};
#[cfg(any(windows, test))]
use std::path::Path;
use std::process::{Command, Stdio};

use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{app_config_dir, app_data_dir, config_file_path};
use agentpacer_core::providers::{agy::parse_agy_statusline, claude::parse_claude_statusline};
use agentpacer_core::store::StateStore;
use chrono::Utc;

use super::configure_hidden_command;
use crate::IngestProviderArg;

/// Execute `agentpacer ingest <claude|agy>`, silently updating `state.json` and running any saved
/// passthrough `statusLine` command. Always returns cleanly so user terminal prompts are never blocked.
pub fn run(provider: IngestProviderArg) {
    let mut raw_stdin = Vec::new();
    if io::stdin().read_to_end(&mut raw_stdin).is_err() {
        return;
    }

    let stdin_str = String::from_utf8_lossy(&raw_stdin);
    if !stdin_str.trim().is_empty() {
        let now = Utc::now();
        let parsed = match provider {
            IngestProviderArg::Claude => parse_claude_statusline(&stdin_str, now),
            IngestProviderArg::Agy => parse_agy_statusline(&stdin_str, now),
        };
        if let Ok(Some(snapshot)) = parsed {
            let store = StateStore::new(app_data_dir());
            let _ = store.merge_snapshot(snapshot);
        }
    }

    let cfg_path = config_file_path(&app_config_dir());
    let Ok(cfg) = AppConfig::load_from(&cfg_path) else {
        return;
    };

    let passthrough = match provider {
        IngestProviderArg::Claude => cfg.claude_statusline_passthrough,
        IngestProviderArg::Agy => cfg.agy_statusline_passthrough,
    };

    if let Some(cmd_str) = passthrough.filter(|s| !s.trim().is_empty()) {
        run_passthrough(provider, &cmd_str, &raw_stdin);
    }
}

fn run_passthrough(provider: IngestProviderArg, command_line: &str, raw_stdin: &[u8]) {
    let mut cmd = build_shell_command(provider, command_line);
    configure_hidden_command(&mut cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());

    let Ok(mut child) = cmd.spawn() else {
        return;
    };

    if let Some(mut child_stdin) = child.stdin.take() {
        let _ = child_stdin.write_all(raw_stdin);
    }

    if let Ok(output) = child.wait_with_output()
        && !output.stdout.is_empty()
    {
        let _ = io::stdout().write_all(&output.stdout);
        let _ = io::stdout().flush();
    }
}

#[cfg(any(windows, test))]
fn is_windows_wsl_bash_stub(path: &Path) -> bool {
    let lower = path.to_string_lossy().to_ascii_lowercase();
    lower.contains("\\system32\\")
        || lower.contains("/system32/")
        || lower.contains("\\windowsapps\\")
        || lower.contains("/windowsapps/")
}

#[cfg(any(windows, test))]
fn pick_first_non_wsl_bash<I: IntoIterator<Item = std::path::PathBuf>>(
    candidates: I,
) -> Option<std::path::PathBuf> {
    candidates
        .into_iter()
        .find(|p| !is_windows_wsl_bash_stub(p))
}

#[cfg(windows)]
fn resolve_windows_git_bash() -> Option<std::path::PathBuf> {
    if let Some(explicit) = std::env::var_os("CLAUDE_CODE_GIT_BASH_PATH") {
        let p = std::path::PathBuf::from(explicit);
        if p.is_file() {
            return Some(p);
        }
    }

    if let Ok(git_exe) = which::which("git") {
        for ancestor in git_exe.ancestors().skip(1) {
            for rel in ["bin\\bash.exe", "usr\\bin\\bash.exe"] {
                let candidate = ancestor.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    for env_key in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
        if let Some(base) = std::env::var_os(env_key) {
            let root = std::path::PathBuf::from(base);
            for rel in [
                "Git\\bin\\bash.exe",
                "Git\\usr\\bin\\bash.exe",
                "Programs\\Git\\bin\\bash.exe",
                "Programs\\Git\\usr\\bin\\bash.exe",
            ] {
                let candidate = root.join(rel);
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }

    which::which_all("bash")
        .ok()
        .and_then(pick_first_non_wsl_bash)
}

fn build_shell_command(provider: IngestProviderArg, command_line: &str) -> Command {
    #[cfg(windows)]
    {
        if matches!(provider, IngestProviderArg::Claude)
            && let Some(bash_path) = resolve_windows_git_bash()
        {
            let mut cmd = Command::new(bash_path);
            cmd.args(["-c", command_line]);
            return cmd;
        }
        let mut cmd = Command::new("cmd");
        cmd.args(["/C", command_line]);
        cmd
    }
    #[cfg(not(windows))]
    {
        let _ = provider;
        let mut cmd = Command::new("sh");
        cmd.args(["-c", command_line]);
        cmd
    }
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{is_windows_wsl_bash_stub, pick_first_non_wsl_bash};

    #[test]
    fn identifies_windows_wsl_bash_stubs() {
        assert!(is_windows_wsl_bash_stub(Path::new(
            r"C:\Windows\System32\bash.exe"
        )));
        assert!(is_windows_wsl_bash_stub(Path::new(
            r"C:\Users\<user>\AppData\Local\Microsoft\WindowsApps\bash.exe"
        )));
        assert!(!is_windows_wsl_bash_stub(Path::new(
            r"C:\Program Files\Git\bin\bash.exe"
        )));
    }

    #[test]
    fn skips_wsl_stubs_and_picks_git_bash() {
        let picked = pick_first_non_wsl_bash([
            PathBuf::from(r"C:\Windows\System32\bash.exe"),
            PathBuf::from(r"C:\Users\<user>\AppData\Local\Microsoft\WindowsApps\bash.exe"),
            PathBuf::from(r"C:\Program Files\Git\bin\bash.exe"),
        ]);
        assert_eq!(
            picked.as_deref(),
            Some(Path::new(r"C:\Program Files\Git\bin\bash.exe"))
        );

        let only_stubs = pick_first_non_wsl_bash([
            PathBuf::from(r"C:\Windows\System32\bash.exe"),
            PathBuf::from(r"C:\Users\<user>\AppData\Local\Microsoft\WindowsApps\bash.exe"),
        ]);
        assert!(only_stubs.is_none());
    }
}
