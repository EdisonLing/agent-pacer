//! OpenAI Codex CLI (`codex`) telemetry adapter (Phase 1 passive rollout JSONL reader).

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use chrono::{DateTime, Utc};
use serde::Deserialize;

use crate::error::CoreError;
use crate::schema::{ProviderId, TelemetrySource};
use crate::store::{MergeMode, ProviderSnapshot, StoredWindow};

const TAIL_READ_BYTES: u64 = 256 * 1024;
const MAX_ROLLOUT_FILES_TO_SCAN: usize = 10;

#[derive(Debug, Deserialize)]
struct RolloutLine {
    timestamp: Option<String>,
    #[serde(rename = "type")]
    event_type: Option<String>,
    payload: Option<RolloutPayload>,
}

#[derive(Debug, Deserialize)]
struct RolloutPayload {
    #[serde(rename = "type")]
    payload_type: Option<String>,
    rate_limits: Option<CodexSnakeRateLimits>,
}

#[derive(Debug, Deserialize)]
struct CodexSnakeRateLimits {
    primary: Option<CodexSnakeWindow>,
    secondary: Option<CodexSnakeWindow>,
}

#[derive(Debug, Deserialize)]
struct CodexSnakeWindow {
    used_percent: Option<f64>,
    window_minutes: Option<u32>,
    resets_at: Option<i64>,
}

/// Parse a Codex `rollout-*.jsonl` slice/file, scanning backward for the newest
/// `event_msg` (`payload.type == "token_count"`) with non-null `payload.rate_limits`.
pub fn parse_codex_rollout_jsonl(
    content: &str,
    fallback_observed_at: DateTime<Utc>,
) -> Result<Option<ProviderSnapshot>, CoreError> {
    for raw_line in content.lines().rev() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(entry) = serde_json::from_str::<RolloutLine>(trimmed) else {
            continue;
        };
        if entry.event_type.as_deref() != Some("event_msg") {
            continue;
        }
        let Some(payload) = entry.payload else {
            continue;
        };
        if payload.payload_type.as_deref() != Some("token_count") {
            continue;
        }
        let Some(limits) = payload.rate_limits else {
            continue;
        };

        let windows = build_windows_from_snake(&limits);
        if windows.is_empty() {
            continue;
        }

        let observed_at = entry
            .timestamp
            .as_deref()
            .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or(fallback_observed_at);

        return Ok(Some(ProviderSnapshot {
            provider: ProviderId::Codex,
            source: TelemetrySource::SessionLog,
            observed_at,
            windows,
            merge_mode: MergeMode::ReplaceWindows,
        }));
    }

    Ok(None)
}

/// Discover and tail-read the newest `rollout-*.jsonl` files under `sessions_dir`.
pub fn read_latest_codex_rollout(
    sessions_dir: &Path,
) -> Result<Option<ProviderSnapshot>, CoreError> {
    if !sessions_dir.exists() {
        return Ok(None);
    }

    let mut files = Vec::new();
    collect_rollout_files(sessions_dir, &mut files)?;
    files.sort_by_key(|a| std::cmp::Reverse(a.1));

    for (path, mtime) in files.into_iter().take(MAX_ROLLOUT_FILES_TO_SCAN) {
        let fallback_obs: DateTime<Utc> = mtime.into();
        let tail = read_tail(&path, TAIL_READ_BYTES)?;
        if let Some(snapshot) = parse_codex_rollout_jsonl(&tail, fallback_obs)? {
            return Ok(Some(snapshot));
        }
    }

    Ok(None)
}

fn build_windows_from_snake(limits: &CodexSnakeRateLimits) -> Vec<StoredWindow> {
    let mut windows = Vec::new();
    if let Some(primary) = &limits.primary
        && let Some(used_pct) = primary.used_percent
    {
        let mins = primary.window_minutes.or(Some(300));
        windows.push(StoredWindow {
            name: window_name_from_minutes(mins, "5h"),
            model_group: None,
            window_minutes: mins,
            used_pct,
            resets_at: primary
                .resets_at
                .and_then(|s| DateTime::from_timestamp(s, 0)),
        });
    }
    if let Some(secondary) = &limits.secondary
        && let Some(used_pct) = secondary.used_percent
    {
        let mins = secondary.window_minutes.or(Some(10_080));
        windows.push(StoredWindow {
            name: window_name_from_minutes(mins, "7d"),
            model_group: None,
            window_minutes: mins,
            used_pct,
            resets_at: secondary
                .resets_at
                .and_then(|s| DateTime::from_timestamp(s, 0)),
        });
    }
    windows
}

pub(crate) fn window_name_from_minutes(minutes: Option<u32>, default_name: &str) -> String {
    match minutes {
        Some(300) => "5h".to_string(),
        Some(10_080) => "7d".to_string(),
        Some(m) if m % 1440 == 0 => format!("{}d", m / 1440),
        Some(m) if m % 60 == 0 => format!("{}h", m / 60),
        Some(m) => format!("{m}m"),
        None => default_name.to_string(),
    }
}

fn collect_rollout_files(
    dir: &Path,
    out: &mut Vec<(PathBuf, SystemTime)>,
) -> Result<(), CoreError> {
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(CoreError::Io(err)),
    };

    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_dir() {
            collect_rollout_files(&path, out)?;
        } else if ft.is_file()
            && let Some(name) = path.file_name().and_then(|n| n.to_str())
            && name.starts_with("rollout-")
            && name.ends_with(".jsonl")
        {
            let mtime = entry
                .metadata()
                .and_then(|m| m.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH);
            out.push((path, mtime));
        }
    }

    Ok(())
}

fn read_tail(path: &Path, max_bytes: u64) -> Result<String, CoreError> {
    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let offset = len.saturating_sub(max_bytes);
    if offset > 0 {
        file.seek(SeekFrom::Start(offset))?;
    }

    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);

    // If we started mid-line, drop the partial first line cleanly.
    if offset > 0
        && let Some(idx) = text.find('\n')
    {
        return Ok(text[idx + 1..].to_string());
    }

    Ok(text.into_owned())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;

    use chrono::TimeZone;
    use tempfile::tempdir;

    use super::*;

    fn fixture(name: &str) -> String {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        fs::read_to_string(root.join("tests/fixtures/codex").join(name)).unwrap()
    }

    #[test]
    fn parses_codex_rollout_sample_fixture() {
        let fallback = Utc.with_ymd_and_hms(2026, 12, 10, 22, 0, 0).unwrap();
        let snap = parse_codex_rollout_jsonl(&fixture("rollout_sample.jsonl"), fallback)
            .unwrap()
            .expect("expected codex snapshot");

        assert_eq!(snap.provider, ProviderId::Codex);
        assert_eq!(snap.source, TelemetrySource::SessionLog);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].name, "5h");
        assert_eq!(snap.windows[0].used_pct, 32.0);
        assert_eq!(snap.windows[0].window_minutes, Some(300));
        assert_eq!(snap.windows[1].name, "7d");
        assert_eq!(snap.windows[1].used_pct, 19.0);
        assert_eq!(snap.windows[1].window_minutes, Some(10_080));
    }

    #[test]
    fn reads_latest_rollout_from_nested_sessions_tree() {
        let dir = tempdir().unwrap();
        let nested = dir.path().join("2026").join("12").join("10");
        fs::create_dir_all(&nested).unwrap();
        let file_path = nested.join("rollout-0001.jsonl");
        fs::write(&file_path, fixture("rollout_sample.jsonl")).unwrap();

        let snap = read_latest_codex_rollout(dir.path())
            .unwrap()
            .expect("expected rollout from sessions dir");
        assert_eq!(snap.windows[0].used_pct, 32.0);
    }
}
