//! Persistent TOML configuration (`config.toml`) for AgentPacer.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::pacing::PacingMode;
use crate::paths::{agy_conversations_dir, claude_settings_path, codex_home_dir};
use crate::providers::resolve_vendor_cli;
use crate::schema::ProviderId;

fn default_enabled_providers() -> Vec<ProviderId> {
    vec![ProviderId::Claude, ProviderId::Codex, ProviderId::Agy]
}

/// Detect which AI coding agent vendors appear installed on this machine.
///
/// Falls back to [`default_enabled_providers`] when none are detected so a clean
/// first-run UI still shows the full vendor lineup rather than an empty view.
pub fn detect_installed_providers() -> Vec<ProviderId> {
    let mut detected = Vec::new();
    if resolve_vendor_cli("claude").is_some() || claude_settings_path().is_some_and(|p| p.exists())
    {
        detected.push(ProviderId::Claude);
    }
    if resolve_vendor_cli("codex").is_some() || codex_home_dir().is_some_and(|p| p.exists()) {
        detected.push(ProviderId::Codex);
    }
    if resolve_vendor_cli("agy").is_some() || agy_conversations_dir().is_some_and(|p| p.exists()) {
        detected.push(ProviderId::Agy);
    }
    if detected.is_empty() {
        default_enabled_providers()
    } else {
        detected
    }
}

fn default_true() -> bool {
    true
}

/// Persisted desktop window geometry, monitor-relative ratios, and visibility/overlay mode (`[window]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowStateConfig {
    pub x: Option<i32>,
    pub y: Option<i32>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub rel_x: Option<f64>,
    pub rel_y: Option<f64>,
    pub rel_w: Option<f64>,
    pub rel_h: Option<f64>,
    pub visible: bool,
    pub overlay_mode: bool,
}

/// User configuration stored in `config.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub cooldown_seconds: u64,
    pub hard_floor_seconds: u64,
    pub allowed_origins: Vec<String>,
    pub threshold_alert_pct: f64,
    pub reset_alerts_enabled: bool,
    pub auto_refresh_on_reset: bool,
    pub overlay_fade_on_monitor: bool,
    #[serde(default = "default_true")]
    pub agy_ide_watcher_enabled: bool,
    #[serde(default = "default_enabled_providers")]
    pub enabled_providers: Vec<ProviderId>,
    #[serde(default)]
    pub provider_weights: BTreeMap<ProviderId, f64>,
    #[serde(default)]
    pub pacing_mode: PacingMode,
    #[serde(default)]
    pub window: WindowStateConfig,
    pub claude_statusline_passthrough: Option<String>,
    pub agy_statusline_passthrough: Option<String>,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".to_string(),
            port: 47821,
            cooldown_seconds: 30,
            hard_floor_seconds: 10,
            allowed_origins: Vec::new(),
            threshold_alert_pct: 85.0,
            reset_alerts_enabled: true,
            auto_refresh_on_reset: true,
            overlay_fade_on_monitor: false,
            agy_ide_watcher_enabled: true,
            enabled_providers: default_enabled_providers(),
            provider_weights: BTreeMap::new(),
            pacing_mode: PacingMode::Linear,
            window: WindowStateConfig::default(),
            claude_statusline_passthrough: None,
            agy_statusline_passthrough: None,
        }
    }
}

impl AppConfig {
    /// Return deduplicated active providers in canonical order, falling back to all 3 if empty.
    pub fn effective_enabled_providers(&self) -> Vec<ProviderId> {
        let mut out = Vec::new();
        for p in default_enabled_providers() {
            if self.enabled_providers.contains(&p) && !out.contains(&p) {
                out.push(p);
            }
        }
        if out.is_empty() {
            default_enabled_providers()
        } else {
            out
        }
    }

    /// Load configuration from `path`, returning [`AppConfig::default()`] if the file does not exist.
    pub fn load_from(path: &Path) -> Result<Self, CoreError> {
        match fs::read_to_string(path) {
            Ok(raw) => Ok(toml::from_str(&raw)?),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(err) => Err(CoreError::Io(err)),
        }
    }

    /// Load configuration from `path`, or initialize first-run defaults from detected tools
    /// when `path` does not yet exist (opening visible on first launch and persisting `config.toml`).
    pub fn load_or_init_detected(path: &Path) -> Result<Self, CoreError> {
        if path.exists() {
            return Self::load_from(path);
        }
        let detected = detect_installed_providers();
        let agy_detected = resolve_vendor_cli("agy").is_some()
            || agy_conversations_dir().is_some_and(|p| p.exists());
        let cfg = Self {
            enabled_providers: detected,
            agy_ide_watcher_enabled: agy_detected,
            window: WindowStateConfig {
                visible: true,
                ..WindowStateConfig::default()
            },
            ..Self::default()
        };
        let _ = cfg.save_to(path);
        Ok(cfg)
    }

    /// Persist configuration atomically to `path`.
    pub fn save_to(&self, path: &Path) -> Result<(), CoreError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }

        let body = toml::to_string_pretty(self)?;
        let tmp_name = format!(
            ".{}.tmp.{}",
            path.file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("config.toml"),
            std::process::id()
        );
        let tmp_path = path.with_file_name(tmp_name);
        {
            use std::io::Write;
            let mut file = fs::File::create(&tmp_path)?;
            file.write_all(body.as_bytes())?;
            file.sync_all()?;
        }
        rename_with_retry(&tmp_path, path)?;
        Ok(())
    }
}

pub(crate) fn rename_with_retry(src: &Path, dst: &Path) -> Result<(), std::io::Error> {
    let mut last_err = None;
    for attempt in 0..5 {
        match fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied && attempt < 4 => {
                last_err = Some(err);
                std::thread::sleep(std::time::Duration::from_millis(15));
            }
            Err(err) => {
                let _ = fs::remove_file(src);
                return Err(err);
            }
        }
    }
    let _ = fs::remove_file(src);
    Err(last_err.unwrap_or_else(|| std::io::Error::other("atomic rename failed")))
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn loads_defaults_when_missing_and_roundtrips() {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");

        let default_cfg = AppConfig::load_from(&cfg_path).unwrap();
        assert_eq!(default_cfg, AppConfig::default());
        assert!(default_cfg.auto_refresh_on_reset);
        assert!(!default_cfg.overlay_fade_on_monitor);
        assert!(default_cfg.agy_ide_watcher_enabled);
        assert_eq!(default_cfg.pacing_mode, PacingMode::Linear);
        assert_eq!(default_cfg.window, WindowStateConfig::default());

        let custom = AppConfig {
            port: 48000,
            allowed_origins: vec!["http://localhost:5173".to_string()],
            auto_refresh_on_reset: false,
            overlay_fade_on_monitor: true,
            agy_ide_watcher_enabled: false,
            pacing_mode: PacingMode::Smart,
            window: WindowStateConfig {
                x: Some(120),
                y: Some(240),
                width: Some(460),
                height: Some(600),
                rel_x: Some(0.0625),
                rel_y: Some(0.222222),
                rel_w: Some(0.239583),
                rel_h: Some(0.555556),
                visible: true,
                overlay_mode: true,
            },
            claude_statusline_passthrough: Some("echo ok".to_string()),
            ..AppConfig::default()
        };
        custom.save_to(&cfg_path).unwrap();

        let reloaded = AppConfig::load_from(&cfg_path).unwrap();
        assert_eq!(reloaded, custom);
    }

    #[test]
    fn older_config_without_auto_refresh_defaults_to_true() {
        let dir = tempdir().unwrap();
        let cfg_path = dir.path().join("config.toml");
        fs::write(&cfg_path, "port = 47821\nreset_alerts_enabled = true\n").unwrap();

        let loaded = AppConfig::load_from(&cfg_path).unwrap();
        assert!(loaded.auto_refresh_on_reset);
        assert!(!loaded.overlay_fade_on_monitor);
        assert!(loaded.agy_ide_watcher_enabled);
        assert_eq!(
            loaded.effective_enabled_providers(),
            vec![ProviderId::Claude, ProviderId::Codex, ProviderId::Agy]
        );
        assert!(loaded.provider_weights.is_empty());
        assert_eq!(loaded.pacing_mode, PacingMode::Linear);
        assert_eq!(loaded.window, WindowStateConfig::default());
    }

    #[test]
    fn load_or_init_detected_preserves_existing_file_and_never_returns_empty_providers() {
        let dir = tempdir().unwrap();
        let missing_cfg = dir.path().join("missing.toml");
        let fresh = AppConfig::load_or_init_detected(&missing_cfg).unwrap();
        assert!(!fresh.enabled_providers.is_empty());
        assert!(fresh.window.visible);
        assert!(missing_cfg.exists());
        assert_eq!(AppConfig::load_from(&missing_cfg).unwrap(), fresh);

        let existing_cfg = dir.path().join("existing.toml");
        let custom = AppConfig {
            enabled_providers: vec![ProviderId::Codex],
            agy_ide_watcher_enabled: false,
            ..AppConfig::default()
        };
        custom.save_to(&existing_cfg).unwrap();

        let loaded = AppConfig::load_or_init_detected(&existing_cfg).unwrap();
        assert_eq!(loaded.enabled_providers, vec![ProviderId::Codex]);
        assert!(!loaded.agy_ide_watcher_enabled);
        assert!(!loaded.window.visible);
    }
}
