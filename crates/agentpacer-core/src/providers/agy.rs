//! Google Antigravity (`agy`) telemetry adapter (`statusLine` passive + `agy usage --json` active).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use chrono::{DateTime, Duration as ChronoDuration, Utc};
use serde::Deserialize;

use crate::error::CoreError;
use crate::providers::configure_hidden_tokio_command;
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

#[derive(Debug, Deserialize)]
struct AgyUsageCliResponse {
    status: Option<String>,
    command: Option<AgyUsageCommand>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageCommand {
    data: Option<AgyUsageData>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageData {
    #[serde(default)]
    groups: Vec<AgyUsageGroup>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageGroup {
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<AgyUsageBucket>,
}

#[derive(Debug, Deserialize)]
struct AgyUsageBucket {
    id: Option<String>,
    window: Option<String>,
    remaining_fraction: Option<f64>,
    reset_time: Option<String>,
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

    sort_agy_windows(&mut windows);

    Ok(Some(ProviderSnapshot {
        provider: ProviderId::Agy,
        source: TelemetrySource::Statusline,
        observed_at,
        windows,
        merge_mode: MergeMode::MergeBuckets,
        reset_credits: None,
    }))
}

/// Parse `agy usage --json` stdout into a [`ProviderSnapshot`].
pub fn parse_agy_usage_json(
    input: &str,
    observed_at: DateTime<Utc>,
) -> Result<ProviderSnapshot, CoreError> {
    let parsed: AgyUsageCliResponse = serde_json::from_str(input)?;
    if let Some(status) = parsed.status.as_deref()
        && !status.eq_ignore_ascii_case("SUCCESS")
    {
        return Err(CoreError::CommandFailed(format!(
            "agy usage returned status '{status}'"
        )));
    }

    let data = parsed
        .command
        .and_then(|c| c.data)
        .ok_or_else(|| CoreError::Parse("missing command.data in agy usage output".to_string()))?;

    let mut windows = Vec::new();
    for group in data.groups {
        let group_fallback = group.name.as_deref().map(normalize_model_group);
        for bucket in group.buckets {
            let Some(remaining_fraction) = bucket.remaining_fraction else {
                continue;
            };
            let used_pct = (1.0 - remaining_fraction).clamp(0.0, 1.0) * 100.0;

            let (id_group, id_name, id_mins) = bucket
                .id
                .as_deref()
                .map(parse_bucket_identity)
                .unwrap_or((None, "quota".to_string(), None));

            let (name, window_minutes) = match bucket.window.as_deref() {
                Some(w) => normalize_window_label(w),
                None => (id_name, id_mins),
            };
            let model_group = id_group.or_else(|| group_fallback.clone());
            let resets_at =
                parse_reset_time_or_seconds(bucket.reset_time.as_deref(), None, observed_at);

            windows.push(StoredWindow {
                name,
                model_group,
                window_minutes,
                used_pct,
                resets_at,
            });
        }
    }

    if windows.is_empty() {
        return Err(CoreError::Parse(
            "agy usage --json returned no quota buckets".to_string(),
        ));
    }

    sort_agy_windows(&mut windows);

    Ok(ProviderSnapshot {
        provider: ProviderId::Agy,
        source: TelemetrySource::CliJson,
        observed_at,
        windows,
        merge_mode: MergeMode::ReplaceWindows,
        reset_credits: None,
    })
}

pub(crate) fn agy_usage_program_and_args(
    bin: &Path,
    is_windows: bool,
) -> (OsString, Vec<OsString>) {
    let ext = bin
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    if is_windows && matches!(ext.as_deref(), Some("cmd" | "bat")) {
        (
            OsString::from("cmd"),
            vec![
                OsString::from("/C"),
                bin.as_os_str().to_os_string(),
                OsString::from("usage"),
                OsString::from("--json"),
            ],
        )
    } else {
        (
            bin.as_os_str().to_os_string(),
            vec![OsString::from("usage"), OsString::from("--json")],
        )
    }
}

fn build_agy_usage_command(bin: &Path) -> tokio::process::Command {
    let (program, args) = agy_usage_program_and_args(bin, cfg!(windows));
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .current_dir(std::env::temp_dir());
    cmd
}

/// Run `agy usage --json` as a bounded zero-token child process.
pub async fn refresh_agy_cli_json(timeout: Duration) -> Result<ProviderSnapshot, CoreError> {
    let bin = crate::providers::resolve_vendor_cli("agy").ok_or_else(|| {
        CoreError::ProviderUnavailable(
            "agy CLI not found on PATH; install Antigravity CLI to refresh agy quotas".to_string(),
        )
    })?;

    let mut cmd = build_agy_usage_command(&bin);
    configure_hidden_tokio_command(&mut cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let child = cmd.spawn()?;
    let output = tokio::time::timeout(timeout, child.wait_with_output())
        .await
        .map_err(|_| CoreError::Timeout(timeout.as_secs()))??;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CoreError::CommandFailed(format!(
            "agy usage --json exited with {}: {}",
            output.status,
            stderr.trim()
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_agy_usage_json(&stdout, Utc::now())
}

fn sort_agy_windows(windows: &mut [StoredWindow]) {
    windows.sort_by(|a, b| {
        a.model_group
            .cmp(&b.model_group)
            .then_with(|| a.window_minutes.cmp(&b.window_minutes))
            .then_with(|| a.name.cmp(&b.name))
    });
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

    reset_in_seconds.map(|secs| observed_at + ChronoDuration::seconds(secs.max(0)))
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

    #[test]
    fn parses_agy_usage_json_fixture() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 14, 55).unwrap();
        let snap = parse_agy_usage_json(&fixture("usage_json.json"), now).unwrap();

        assert_eq!(snap.provider, ProviderId::Agy);
        assert_eq!(snap.source, TelemetrySource::CliJson);
        assert_eq!(snap.merge_mode, MergeMode::ReplaceWindows);
        assert_eq!(snap.windows.len(), 4);

        // Sorted: claude_gpt (5h, 7d) then gemini (5h, 7d)
        assert_eq!(snap.windows[0].model_group.as_deref(), Some("claude_gpt"));
        assert_eq!(snap.windows[0].name, "5h");
        assert_eq!(snap.windows[0].used_pct, 0.0);
        assert_eq!(snap.windows[0].resets_at, None);

        assert_eq!(snap.windows[2].model_group.as_deref(), Some("gemini"));
        assert_eq!(snap.windows[2].name, "5h");
        assert!((snap.windows[2].used_pct - 18.0).abs() < 1e-6);
        assert!(snap.windows[2].resets_at.is_some());

        assert_eq!(snap.windows[3].model_group.as_deref(), Some("gemini"));
        assert_eq!(snap.windows[3].name, "7d");
        assert!((snap.windows[3].used_pct - 42.0).abs() < 1e-6);
        assert!(snap.windows[3].resets_at.is_some());
    }

    #[test]
    fn agy_usage_command_wraps_windows_cmd_and_bat_shims() {
        let cmd_path = Path::new(r"C:\tools\npm\agy.cmd");
        let (prog, args) = agy_usage_program_and_args(cmd_path, true);
        assert_eq!(prog, OsString::from("cmd"));
        assert_eq!(
            args,
            vec![
                OsString::from("/C"),
                OsString::from(r"C:\tools\npm\agy.cmd"),
                OsString::from("usage"),
                OsString::from("--json"),
            ]
        );

        let bat_path = Path::new(r"C:\tools\agy.BAT");
        let (prog_bat, args_bat) = agy_usage_program_and_args(bat_path, true);
        assert_eq!(prog_bat, OsString::from("cmd"));
        assert_eq!(args_bat[1], OsString::from(r"C:\tools\agy.BAT"));

        let exe_path = Path::new(r"C:\tools\agy.exe");
        let (prog_exe, args_exe) = agy_usage_program_and_args(exe_path, true);
        assert_eq!(prog_exe, OsString::from(r"C:\tools\agy.exe"));
        assert_eq!(
            args_exe,
            vec![OsString::from("usage"), OsString::from("--json")]
        );

        let (prog_posix, args_posix) = agy_usage_program_and_args(cmd_path, false);
        assert_eq!(prog_posix, OsString::from(r"C:\tools\npm\agy.cmd"));
        assert_eq!(
            args_posix,
            vec![OsString::from("usage"), OsString::from("--json")]
        );
    }

    #[test]
    fn build_agy_usage_command_disables_auto_updater_and_uses_temp_cwd() {
        let cmd = build_agy_usage_command(Path::new("agy"));
        let std_cmd = cmd.as_std();
        let disable_update = std_cmd
            .get_envs()
            .find(|(k, _)| *k == std::ffi::OsStr::new("AGY_CLI_DISABLE_AUTO_UPDATE"))
            .and_then(|(_, v)| v);
        assert_eq!(disable_update, Some(std::ffi::OsStr::new("true")));
        assert_eq!(
            std_cmd.get_current_dir(),
            Some(std::env::temp_dir().as_path())
        );
    }
}
