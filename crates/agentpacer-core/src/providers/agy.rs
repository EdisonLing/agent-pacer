//! Google Antigravity (`agy`) telemetry adapter (Phase 1 passive `statusLine` parser).

use std::collections::BTreeMap;

use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;

use crate::error::CoreError;
use crate::schema::{ProviderId, TelemetrySource};
use crate::store::{MergeMode, ProviderSnapshot, StoredWindow};

#[derive(Debug, Deserialize)]
struct AgyStatusLinePayload {
    quota: Option<BTreeMap<String, AgyStatusLineBucket>>,
}

#[derive(Debug, Deserialize)]
struct AgyStatusLineBucket {
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
    reset_in_seconds: Option<i64>,
    #[serde(default)]
    disabled: bool,
}

/// Normalize a bucket ID prefix or group label into canonical `model_group`.
pub fn normalize_model_group(raw: &str) -> String {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.starts_with("gemini") {
        "gemini".to_string()
    } else if lower.starts_with("3p") || lower.contains("claude") || lower.contains("gpt") {
        "claude_gpt".to_string()
    } else {
        lower
    }
}

/// Normalize a bucket ID (e.g. `gemini-weekly`, `3p-5h`) into `(model_group, window_name, window_minutes)`.
pub fn parse_bucket_identity(bucket_id: &str) -> (Option<String>, String, Option<u32>) {
    if let Some((prefix, suffix)) = bucket_id.rsplit_once('-') {
        let group = Some(normalize_model_group(prefix));
        let (name, mins) = normalize_window_label(suffix);
        (group, name, mins)
    } else {
        let (name, mins) = normalize_window_label(bucket_id);
        (None, name, mins)
    }
}

/// Normalize window labels (`"weekly"` / `"7d"` -> `"7d"`, `"5h"` -> `"5h"`).
pub fn normalize_window_label(raw: &str) -> (String, Option<u32>) {
    let lower = raw.trim().to_ascii_lowercase();
    match lower.as_str() {
        "5h" | "five_hour" => ("5h".to_string(), Some(300)),
        "weekly" | "7d" | "seven_day" => ("7d".to_string(), Some(10_080)),
        _ => (lower, None),
    }
}

/// Parse an Antigravity `statusLine` JSON payload from `stdin`.
///
/// Returns `Ok(None)` when `quota` is absent, `null`, or contains no enabled numeric buckets.
/// All PII/workspace fields (`email`, `cwd`, `transcript_path`, `conversation_id`, `session_id`)
/// are ignored.
pub fn parse_agy_statusline(
    input: &str,
    observed_at: DateTime<Utc>,
) -> Result<Option<ProviderSnapshot>, CoreError> {
    let payload: AgyStatusLinePayload = serde_json::from_str(input)?;
    let Some(quota_map) = payload.quota else {
        return Ok(None);
    };

    let mut windows = Vec::new();
    for (bucket_id, bucket) in quota_map {
        if bucket.disabled {
            continue;
        }
        let Some(remaining_fraction) = bucket.remaining_fraction else {
            continue;
        };

        let used_pct = (1.0 - remaining_fraction).clamp(0.0, 1.0) * 100.0;
        let (model_group, name, window_minutes) = parse_bucket_identity(&bucket_id);
        let resets_at = parse_reset_time_or_seconds(
            bucket.reset_time.as_deref(),
            bucket.reset_in_seconds,
            observed_at,
        );

        windows.push(StoredWindow {
            name,
            model_group,
            window_minutes,
            used_pct,
            resets_at,
        });
    }

    if windows.is_empty() {
        return Ok(None);
    }

    // Sort deterministically: gemini before claude_gpt, 5h before 7d.
    windows.sort_by(|a, b| {
        a.model_group
            .cmp(&b.model_group)
            .then_with(|| a.window_minutes.cmp(&b.window_minutes))
            .then_with(|| a.name.cmp(&b.name))
    });

    Ok(Some(ProviderSnapshot {
        provider: ProviderId::Agy,
        source: TelemetrySource::Statusline,
        observed_at,
        windows,
        merge_mode: MergeMode::MergeBuckets,
    }))
}

fn parse_reset_time_or_seconds(
    reset_time: Option<&str>,
    reset_in_seconds: Option<i64>,
    observed_at: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    if let Some(ts_str) = reset_time
        && !ts_str.trim().is_empty()
        && let Ok(dt) = DateTime::parse_from_rfc3339(ts_str.trim())
    {
        return Some(dt.with_timezone(&Utc));
    }

    reset_in_seconds.map(|secs| observed_at + Duration::seconds(secs.max(0)))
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
        fs::read_to_string(root.join("tests/fixtures/agy").join(name)).unwrap()
    }

    #[test]
    fn parses_agy_statusline_with_quota_fixture() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 0, 0).unwrap();
        let snap = parse_agy_statusline(&fixture("statusline_with_quota.json"), now)
            .unwrap()
            .expect("expected agy snapshot");

        assert_eq!(snap.provider, ProviderId::Agy);
        assert_eq!(snap.source, TelemetrySource::Statusline);
        assert_eq!(snap.merge_mode, MergeMode::MergeBuckets);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].name, "5h");
        assert_eq!(snap.windows[0].model_group.as_deref(), Some("gemini"));
        assert!((snap.windows[0].used_pct - 18.0).abs() < 1e-6);
        assert_eq!(snap.windows[1].name, "7d");
        assert!((snap.windows[1].used_pct - 42.0).abs() < 1e-6);
    }

    #[test]
    fn returns_none_when_agy_quota_absent() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 0, 0).unwrap();
        let snap = parse_agy_statusline(&fixture("statusline_startup_no_quota.json"), now).unwrap();
        assert!(snap.is_none());
    }
}
