//! Normalized `v1` telemetry schema for AgentPacer.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::pacing::{GlobalPacing, PacingMode, WindowPacing};

/// Current normalized report schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Supported v1 AI coding agent providers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderId {
    Claude,
    Codex,
    Agy,
}

impl ProviderId {
    pub fn from_str_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "claude" => Some(Self::Claude),
            "codex" => Some(Self::Codex),
            "agy" => Some(Self::Agy),
            _ => None,
        }
    }
}

impl std::fmt::Display for ProviderId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Claude => f.write_str("claude"),
            Self::Codex => f.write_str("codex"),
            Self::Agy => f.write_str("agy"),
        }
    }
}

/// High-level availability status for a provider adapter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStatus {
    Ok,
    Degraded,
    Unavailable,
    Error,
}

/// Freshness state of a provider's latest observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Freshness {
    Live,
    Recent,
    Stale,
    ResetPassed,
    Unavailable,
}

/// Telemetry source that produced the latest snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TelemetrySource {
    Statusline,
    SessionLog,
    Rpc,
    CliJson,
    CliPty,
}

/// Normalized quota window entry inside a provider report.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QuotaWindow {
    pub name: String,
    pub model_group: Option<String>,
    pub window_minutes: Option<u32>,
    pub used_pct: f64,
    pub remaining_pct: f64,
    pub resets_at: Option<DateTime<Utc>>,
    pub resets_in_seconds: Option<i64>,
    pub resets_in_human: Option<String>,
    pub reset_passed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing: Option<WindowPacing>,
}

/// Normalized summary of available claimable free-reset credits for a provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResetCreditsInfo {
    pub available_count: u32,
    pub soonest_expires_at: Option<DateTime<Utc>>,
    pub expires_in_seconds: Option<i64>,
    pub expires_in_human: Option<String>,
}

/// Normalized quota snapshot for a single provider.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProviderReport {
    pub provider: ProviderId,
    pub status: ProviderStatus,
    pub freshness: Freshness,
    pub source: Option<TelemetrySource>,
    pub observed_at: Option<DateTime<Utc>>,
    pub stale_seconds: Option<i64>,
    pub windows: Vec<QuotaWindow>,
    pub error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_credits: Option<ResetCreditsInfo>,
}

/// Top-level normalized `v1` usage report returned by the CLI and HTTP API.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageReport {
    pub schema_version: u32,
    pub generated_at: DateTime<Utc>,
    pub providers: Vec<ProviderReport>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing_mode: Option<PacingMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_pacing: Option<GlobalPacing>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<ProviderId>,
}
