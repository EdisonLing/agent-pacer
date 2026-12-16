//! OS-standard paths and public-safe path redaction helpers.

use std::path::{Path, PathBuf};

const APP_DIR_NAME: &str = "agentpacer";

/// Resolve the current user's home directory across Windows, macOS, and Linux.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .or_else(
                || match (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH")) {
                    (Some(drive), Some(path)) => {
                        let mut p = PathBuf::from(drive);
                        p.push(path);
                        Some(p)
                    }
                    _ => None,
                },
            )
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("HOME").map(PathBuf::from)
    }
}

/// Resolve the OS-standard AgentPacer data directory (`AGENTPACER_DATA_DIR` override supported).
pub fn app_data_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("AGENTPACER_DATA_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(override_dir);
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local).join(APP_DIR_NAME);
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = home_dir() {
            return home
                .join("Library")
                .join("Application Support")
                .join(APP_DIR_NAME);
        }
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join(APP_DIR_NAME);
        }
        if let Some(home) = home_dir() {
            return home.join(".local").join("share").join(APP_DIR_NAME);
        }
    }

    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(format!(".{APP_DIR_NAME}"))
}

/// Resolve the OS-standard AgentPacer configuration directory (`AGENTPACER_CONFIG_DIR` override supported).
pub fn app_config_dir() -> PathBuf {
    if let Some(override_dir) = std::env::var_os("AGENTPACER_CONFIG_DIR").filter(|v| !v.is_empty())
    {
        return PathBuf::from(override_dir);
    }

    #[cfg(target_os = "windows")]
    {
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            return PathBuf::from(local).join(APP_DIR_NAME);
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(home) = home_dir() {
            return home
                .join("Library")
                .join("Application Support")
                .join(APP_DIR_NAME);
        }
    }

    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join(APP_DIR_NAME);
        }
        if let Some(home) = home_dir() {
            return home.join(".config").join(APP_DIR_NAME);
        }
    }

    app_data_dir()
}

pub fn state_file_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state.json")
}

pub fn state_lock_path(data_dir: &Path) -> PathBuf {
    data_dir.join("state.lock")
}

pub fn config_file_path(config_dir: &Path) -> PathBuf {
    config_dir.join("config.toml")
}

pub fn claude_probe_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("claude-probe")
}

pub fn codex_home_dir() -> Option<PathBuf> {
    if let Some(codex_home) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(codex_home));
    }
    home_dir().map(|h| h.join(".codex"))
}

pub fn codex_sessions_dir() -> Option<PathBuf> {
    codex_home_dir().map(|h| h.join("sessions"))
}

pub fn claude_settings_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".claude").join("settings.json"))
}

pub fn claude_projects_dir() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".claude").join("projects"))
}

pub fn agy_settings_path() -> Option<PathBuf> {
    home_dir().map(|h| {
        h.join(".gemini")
            .join("antigravity-cli")
            .join("settings.json")
    })
}

pub fn agy_hooks_path() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".gemini").join("config").join("hooks.json"))
}

pub fn agy_conversations_dir() -> Option<PathBuf> {
    home_dir().map(|h| h.join(".gemini").join("antigravity").join("conversations"))
}

/// Redact the current user's home directory prefix (slash-insensitive, and case-insensitive on
/// Windows) with `~` so diagnostic output can be shared safely in public issues.
pub fn redact_home_path(raw: &str) -> String {
    let Some(home) = home_dir() else {
        return raw.to_string();
    };
    redact_with_home_str(raw, &home.to_string_lossy())
}

/// Redact an explicit home directory string from `raw` with `~`.
pub fn redact_with_home_str(raw: &str, home_raw: &str) -> String {
    let home_trimmed = home_raw.trim_end_matches(['/', '\\']);
    if home_trimmed.is_empty() {
        return raw.to_string();
    }

    let fwd = home_trimmed.replace('\\', "/");
    let bck = home_trimmed.replace('/', "\\");

    let mut out = raw.to_string();
    for needle in [&bck, &fwd] {
        out = replace_prefix_aware(&out, needle);
    }

    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let local_s = local.to_string_lossy();
        let local_trimmed = local_s.trim_end_matches(['/', '\\']);
        if !local_trimmed.is_empty() {
            let l_fwd = local_trimmed.replace('\\', "/");
            let l_bck = local_trimmed.replace('/', "\\");
            for needle in [&l_bck, &l_fwd] {
                out = replace_env_aware(&out, needle, "%LOCALAPPDATA%");
            }
        }
    }

    out
}

fn replace_prefix_aware(haystack: &str, needle: &str) -> String {
    replace_env_aware(haystack, needle, "~")
}

fn replace_env_aware(haystack: &str, needle: &str, replacement: &str) -> String {
    if needle.is_empty() {
        return haystack.to_string();
    }

    #[cfg(windows)]
    let (h_cmp, n_cmp) = (haystack.to_ascii_lowercase(), needle.to_ascii_lowercase());
    #[cfg(not(windows))]
    let (h_cmp, n_cmp) = (haystack.to_string(), needle.to_string());

    let mut out = String::with_capacity(haystack.len());
    let mut cursor = 0usize;
    while let Some(rel_idx) = h_cmp[cursor..].find(&n_cmp) {
        let match_start = cursor + rel_idx;
        let match_end = match_start + needle.len();
        out.push_str(&haystack[cursor..match_start]);
        out.push_str(replacement);
        cursor = match_end;
    }
    out.push_str(&haystack[cursor..]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_home_paths_with_both_separators() {
        let synthetic_home = ["/ho", "me/", "<user>"].concat();
        let input = format!("{synthetic_home}/.claude/settings.json");
        assert_eq!(
            redact_with_home_str(&input, &synthetic_home),
            "~/.claude/settings.json"
        );
    }

    #[test]
    fn redacts_windows_style_backslash_and_forward_slash() {
        let synthetic_home = ["Z:", "\\Us", "ers\\<user>"].concat();
        let input_bck = format!("{synthetic_home}\\.codex\\sessions");
        let input_fwd = format!("{}/.codex/sessions", synthetic_home.replace('\\', "/"));
        assert_eq!(
            redact_with_home_str(&input_bck, &synthetic_home),
            "~\\.codex\\sessions"
        );
        assert_eq!(
            redact_with_home_str(&input_fwd, &synthetic_home),
            "~/.codex/sessions"
        );
    }
}
