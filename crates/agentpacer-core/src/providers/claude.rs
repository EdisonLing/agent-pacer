//! Claude Code (`claude`) telemetry adapter (Phase 1 passive `statusLine` parser).

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::error::CoreError;
use crate::schema::{ProviderId, TelemetrySource};
use crate::store::{MergeMode, ProviderSnapshot, StoredWindow};

#[derive(Debug, Deserialize)]
struct ClaudeStatusLinePayload {
    rate_limits: Option<ClaudeRateLimits>,
}

#[derive(Debug, Deserialize)]
struct ClaudeRateLimits {
    five_hour: Option<ClaudeWindow>,
    seven_day: Option<ClaudeWindow>,
}

#[derive(Debug, Deserialize)]
struct ClaudeWindow {
    used_percentage: Option<f64>,
    resets_at: Option<f64>,
}

/// Parse a Claude Code `statusLine` JSON payload from `stdin`.
///
/// Returns `Ok(None)` when `rate_limits` is absent or contains no populated windows
/// (such as before the first assistant turn or in raw API-key sessions).
/// All workspace/session fields (`cwd`, `session_id`, `transcript_path`) are ignored.
pub fn parse_claude_statusline(
    input: &str,
    observed_at: DateTime<Utc>,
) -> Result<Option<ProviderSnapshot>, CoreError> {
    let payload: ClaudeStatusLinePayload = serde_json::from_str(input)?;
    let Some(limits) = payload.rate_limits else {
        return Ok(None);
    };

    let mut windows = Vec::new();
    if let Some(five) = limits.five_hour
        && let Some(used_pct) = five.used_percentage
    {
        windows.push(StoredWindow {
            name: "5h".to_string(),
            model_group: None,
            window_minutes: Some(300),
            used_pct,
            resets_at: epoch_secs_opt(five.resets_at),
        });
    }
    if let Some(seven) = limits.seven_day
        && let Some(used_pct) = seven.used_percentage
    {
        windows.push(StoredWindow {
            name: "7d".to_string(),
            model_group: None,
            window_minutes: Some(10_080),
            used_pct,
            resets_at: epoch_secs_opt(seven.resets_at),
        });
    }

    if windows.is_empty() {
        return Ok(None);
    }

    Ok(Some(ProviderSnapshot {
        provider: ProviderId::Claude,
        source: TelemetrySource::Statusline,
        observed_at,
        windows,
        merge_mode: MergeMode::ReplaceWindows,
    }))
}

fn epoch_secs_opt(raw: Option<f64>) -> Option<DateTime<Utc>> {
    let secs = raw? as i64;
    DateTime::from_timestamp(secs, 0)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use chrono::TimeZone;

    use super::*;

    fn fixture(name: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        fs::read_to_string(root.join("tests/fixtures/claude").join(name)).unwrap()
    }

    #[test]
    fn parses_full_claude_statusline_fixture() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 0, 0).unwrap();
        let snap = parse_claude_statusline(&fixture("statusline_full.json"), now)
            .unwrap()
            .expect("expected populated snapshot");

        assert_eq!(snap.provider, ProviderId::Claude);
        assert_eq!(snap.source, TelemetrySource::Statusline);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].name, "5h");
        assert_eq!(snap.windows[0].used_pct, 24.0);
        assert_eq!(snap.windows[0].window_minutes, Some(300));
        assert_eq!(snap.windows[1].name, "7d");
        assert_eq!(snap.windows[1].used_pct, 61.5);
        assert_eq!(snap.windows[1].window_minutes, Some(10_080));
    }

    #[test]
    fn returns_none_when_rate_limits_missing() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 0, 0).unwrap();
        let snap = parse_claude_statusline(&fixture("statusline_no_limits.json"), now).unwrap();
        assert!(snap.is_none());
    }
}
