//! Provider telemetry adapters for Claude Code, Codex CLI, and Google Antigravity.

#[cfg(any(windows, test))]
use std::path::Path;
use std::path::PathBuf;

#[cfg(windows)]
use crate::paths::home_dir;

pub mod agy;
pub mod claude;
pub mod codex;

/// Locate an external vendor CLI on `PATH`, falling back to standard Windows install paths.
pub fn resolve_vendor_cli(name: &str) -> Option<PathBuf> {
    if let Ok(found) = which::which(name) {
        return Some(found);
    }

    #[cfg(windows)]
    {
        let home = home_dir();
        let appdata = std::env::var_os("APPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let local_appdata = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        windows_cli_fallback_candidates(
            name,
            home.as_deref(),
            appdata.as_deref(),
            local_appdata.as_deref(),
        )
        .into_iter()
        .find(|p| p.is_file())
    }

    #[cfg(not(windows))]
    None
}

#[cfg(any(windows, test))]
pub(crate) fn windows_cli_fallback_candidates(
    name: &str,
    home: Option<&Path>,
    appdata: Option<&Path>,
    local_appdata: Option<&Path>,
) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    match name {
        "claude" => {
            if let Some(h) = home {
                candidates.push(h.join(".local").join("bin").join("claude.exe"));
            }
            if let Some(a) = appdata {
                candidates.push(a.join("npm").join("claude.cmd"));
            }
            if let Some(l) = local_appdata {
                candidates.push(l.join("Programs").join("claude").join("claude.exe"));
            }
        }
        "codex" => {
            if let Some(a) = appdata {
                candidates.push(a.join("npm").join("codex.cmd"));
                candidates.push(a.join("npm").join("codex.exe"));
            }
            if let Some(h) = home {
                candidates.push(h.join(".local").join("bin").join("codex.exe"));
            }
        }
        "agy" => {
            if let Some(l) = local_appdata {
                candidates.push(l.join("agy").join("bin").join("agy.exe"));
            }
            if let Some(h) = home {
                candidates.push(h.join(".local").join("bin").join("agy.exe"));
            }
            if let Some(a) = appdata {
                candidates.push(a.join("npm").join("agy.cmd"));
            }
        }
        _ => {}
    }
    candidates
}

/// Apply `CREATE_NO_WINDOW` on Windows so background subprocesses never flash a console window.
pub(crate) fn configure_hidden_tokio_command(cmd: &mut tokio::process::Command) {
    #[cfg(windows)]
    {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    #[cfg(not(windows))]
    let _ = cmd;
}

#[cfg(test)]
mod tests {
    use std::fs;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn windows_fallback_candidates_cover_standard_install_locations() {
        let dir = tempdir().unwrap();
        let home = dir.path().join("home");
        let appdata = dir.path().join("appdata");
        let local = dir.path().join("local");

        let claude =
            windows_cli_fallback_candidates("claude", Some(&home), Some(&appdata), Some(&local));
        assert_eq!(
            claude,
            vec![
                home.join(".local").join("bin").join("claude.exe"),
                appdata.join("npm").join("claude.cmd"),
                local.join("Programs").join("claude").join("claude.exe"),
            ]
        );

        let codex =
            windows_cli_fallback_candidates("codex", Some(&home), Some(&appdata), Some(&local));
        assert_eq!(
            codex,
            vec![
                appdata.join("npm").join("codex.cmd"),
                appdata.join("npm").join("codex.exe"),
                home.join(".local").join("bin").join("codex.exe"),
            ]
        );

        let agy = windows_cli_fallback_candidates("agy", Some(&home), Some(&appdata), Some(&local));
        assert_eq!(
            agy,
            vec![
                local.join("agy").join("bin").join("agy.exe"),
                home.join(".local").join("bin").join("agy.exe"),
                appdata.join("npm").join("agy.cmd"),
            ]
        );

        assert!(
            windows_cli_fallback_candidates("other", Some(&home), Some(&appdata), Some(&local))
                .is_empty()
        );
    }

    #[test]
    fn windows_fallback_candidates_picks_existing_binary_in_order() {
        let dir = tempdir().unwrap();
        let appdata = dir.path().join("appdata");
        let npm_shim = appdata.join("npm").join("claude.cmd");
        fs::create_dir_all(npm_shim.parent().unwrap()).unwrap();
        fs::write(&npm_shim, "@echo off\r\n").unwrap();

        let candidates = windows_cli_fallback_candidates(
            "claude",
            Some(&dir.path().join("home")),
            Some(&appdata),
            Some(&dir.path().join("local")),
        );
        let found = candidates.into_iter().find(|p| p.is_file());
        assert_eq!(found, Some(npm_shim));
    }
}
