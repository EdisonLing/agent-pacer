//! OpenAI Codex CLI (`codex`) telemetry adapter (rollout JSONL passive + `app-server` RPC active).

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime};

use chrono::{DateTime, Utc};
use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::error::CoreError;
use crate::providers::configure_hidden_tokio_command;
use crate::schema::{ProviderId, TelemetrySource};
use crate::store::{MergeMode, ProviderSnapshot, StoredResetCredits, StoredWindow};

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

#[derive(Debug, Deserialize)]
struct RpcFrame {
    id: Option<u64>,
    result: Option<CodexRpcResult>,
    error: Option<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexRpcResult {
    rate_limits: Option<CodexCamelRateLimits>,
    rate_limits_by_limit_id: Option<BTreeMap<String, CodexCamelRateLimits>>,
    rate_limit_reset_credits: Option<CodexResetCreditsSummary>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexResetCreditsSummary {
    available_count: Option<i64>,
    credits: Option<Vec<CodexResetCredit>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexResetCredit {
    status: Option<String>,
    expires_at: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexCamelRateLimits {
    primary: Option<CodexCamelWindow>,
    secondary: Option<CodexCamelWindow>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexCamelWindow {
    used_percent: Option<f64>,
    window_duration_mins: Option<u32>,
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
            reset_credits: None,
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

/// Parse NDJSON lines from `codex app-server --stdio`, skipping unsolicited notifications and
/// extracting `account/rateLimits/read` response for `expected_id`.
///
/// Sensitive/non-minimal fields (`accountId`, `credits`, and `rateLimitResetCredits.{id, title,
/// description}`) are ignored; only non-PII `available_count` and `soonest_expires_at` are kept.
pub fn parse_codex_app_server_output(
    stdout: &str,
    expected_id: u64,
    observed_at: DateTime<Utc>,
) -> Result<ProviderSnapshot, CoreError> {
    for raw_line in stdout.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(frame) = serde_json::from_str::<RpcFrame>(trimmed) else {
            continue;
        };
        if frame.id != Some(expected_id) {
            continue;
        }
        if let Some(err) = frame.error {
            return Err(CoreError::CommandFailed(format!(
                "codex app-server RPC error: {err}"
            )));
        }
        let result = frame.result.ok_or_else(|| {
            CoreError::Parse("codex app-server response missing result".to_string())
        })?;

        let limits = result
            .rate_limits_by_limit_id
            .as_ref()
            .and_then(|map| map.get("codex").or_else(|| map.values().next()))
            .or(result.rate_limits.as_ref())
            .ok_or_else(|| {
                CoreError::Parse("codex app-server response missing rateLimits".to_string())
            })?;

        let windows = build_windows_from_camel(limits);
        if windows.is_empty() {
            return Err(CoreError::Parse(
                "codex app-server response contained no rate-limit windows".to_string(),
            ));
        }

        let reset_credits =
            parse_codex_reset_credits(result.rate_limit_reset_credits.as_ref(), observed_at);

        return Ok(ProviderSnapshot {
            provider: ProviderId::Codex,
            source: TelemetrySource::Rpc,
            observed_at,
            windows,
            merge_mode: MergeMode::ReplaceWindows,
            reset_credits: Some(reset_credits),
        });
    }

    Err(CoreError::Parse(format!(
        "codex app-server did not return a response for id {expected_id}"
    )))
}

/// Spawn `codex app-server --stdio` for a zero-token `account/rateLimits/read` call.
pub async fn refresh_codex_rpc(timeout: Duration) -> Result<ProviderSnapshot, CoreError> {
    let bin = crate::providers::resolve_vendor_cli("codex").ok_or_else(|| {
        CoreError::ProviderUnavailable(
            "codex CLI not found on PATH; install OpenAI Codex CLI to refresh codex quotas"
                .to_string(),
        )
    })?;

    let mut cmd = build_codex_app_server_command(&bin);
    configure_hidden_tokio_command(&mut cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);

    let mut child = cmd.spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| CoreError::CommandFailed("failed to open codex stdin".to_string()))?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| CoreError::CommandFailed("failed to open codex stdout".to_string()))?;

    let rpc_fut = async {
        let mut reader = BufReader::new(stdout).lines();

        let init_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "clientInfo": { "name": "agentpacer", "version": env!("CARGO_PKG_VERSION") },
                "capabilities": {}
            }
        });
        stdin.write_all(init_req.to_string().as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;

        // Wait for initialize response (id: 1), skipping unsolicited notifications.
        loop {
            let Some(line) = reader.next_line().await? else {
                return Err(CoreError::CommandFailed(
                    "codex app-server closed stdout before initialize response".to_string(),
                ));
            };
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line)
                && val.get("id").and_then(|v| v.as_u64()) == Some(1)
            {
                break;
            }
        }

        let initialized_notif = serde_json::json!({
            "jsonrpc": "2.0",
            "method": "initialized",
            "params": {}
        });
        let read_req = serde_json::json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "account/rateLimits/read",
            "params": {}
        });
        stdin
            .write_all(initialized_notif.to_string().as_bytes())
            .await?;
        stdin.write_all(b"\n").await?;
        stdin.write_all(read_req.to_string().as_bytes()).await?;
        stdin.write_all(b"\n").await?;
        stdin.flush().await?;

        let mut captured = String::new();
        while let Some(line) = reader.next_line().await? {
            captured.push_str(&line);
            captured.push('\n');
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&line)
                && val.get("id").and_then(|v| v.as_u64()) == Some(2)
            {
                return parse_codex_app_server_output(&captured, 2, Utc::now());
            }
        }

        Err(CoreError::CommandFailed(
            "codex app-server closed stdout before account/rateLimits/read response".to_string(),
        ))
    };

    let result = tokio::time::timeout(timeout, rpc_fut)
        .await
        .map_err(|_| CoreError::Timeout(timeout.as_secs()))?;

    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
    result
}

/// Resolve the bundled native `codex.exe` adjacent to an npm `.cmd`/`.bat` shim so we can spawn
/// it directly with `CREATE_NO_WINDOW` and avoid `codex.js` launching a visible child console.
#[cfg_attr(not(windows), allow(dead_code))]
fn resolve_windows_native_codex_exe_for_arch(bin: &Path, arch: &str) -> Option<PathBuf> {
    let (pkg, triple) = match arch {
        "x86_64" => ("codex-win32-x64", "x86_64-pc-windows-msvc"),
        "aarch64" => ("codex-win32-arm64", "aarch64-pc-windows-msvc"),
        _ => return None,
    };
    let bin_dir = bin.parent()?;
    let candidates = [
        bin_dir
            .join("node_modules")
            .join("@openai")
            .join("codex")
            .join("node_modules")
            .join("@openai")
            .join(pkg)
            .join("vendor")
            .join(triple)
            .join("bin")
            .join("codex.exe"),
        bin_dir
            .join("node_modules")
            .join("@openai")
            .join(pkg)
            .join("vendor")
            .join(triple)
            .join("bin")
            .join("codex.exe"),
        bin_dir
            .join("node_modules")
            .join("@openai")
            .join("codex")
            .join("vendor")
            .join(triple)
            .join("bin")
            .join("codex.exe"),
    ];
    candidates.into_iter().find(|p| p.is_file())
}

fn build_codex_app_server_command(bin: &Path) -> tokio::process::Command {
    #[cfg(windows)]
    {
        let ext = bin
            .extension()
            .and_then(|s| s.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(ext.as_deref(), Some("cmd" | "bat")) {
            if let Some(native_exe) =
                resolve_windows_native_codex_exe_for_arch(bin, std::env::consts::ARCH)
            {
                let mut cmd = tokio::process::Command::new(native_exe);
                cmd.args(["app-server", "--stdio"]);
                return cmd;
            }
            let mut cmd = tokio::process::Command::new("cmd");
            cmd.args(["/C", &bin.to_string_lossy(), "app-server", "--stdio"]);
            return cmd;
        }
    }
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(["app-server", "--stdio"]);
    cmd
}

fn parse_codex_reset_credits(
    summary: Option<&CodexResetCreditsSummary>,
    observed_at: DateTime<Utc>,
) -> StoredResetCredits {
    let Some(summary) = summary else {
        return StoredResetCredits {
            available_count: 0,
            soonest_expires_at: None,
        };
    };
    let raw_i64 = summary.available_count.unwrap_or(0);
    if raw_i64 <= 0 {
        return StoredResetCredits {
            available_count: 0,
            soonest_expires_at: None,
        };
    }
    let raw_count = u32::try_from(raw_i64).unwrap_or(u32::MAX);

    let Some(rows) = summary.credits.as_ref() else {
        return StoredResetCredits {
            available_count: raw_count,
            soonest_expires_at: None,
        };
    };

    let mut active_count = 0usize;
    let mut soonest_expires_at: Option<DateTime<Utc>> = None;
    for row in rows {
        let is_available = row
            .status
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("available"));
        if !is_available {
            continue;
        }
        let exp = row.expires_at.and_then(|s| DateTime::from_timestamp(s, 0));
        if exp.is_some_and(|dt| dt <= observed_at) {
            continue;
        }
        active_count += 1;
        if let Some(dt) = exp {
            soonest_expires_at = Some(match soonest_expires_at {
                Some(prev) => prev.min(dt),
                None => dt,
            });
        }
    }

    if !rows.is_empty() && active_count == 0 && rows.len() >= raw_count as usize {
        return StoredResetCredits {
            available_count: 0,
            soonest_expires_at: None,
        };
    }

    StoredResetCredits {
        available_count: raw_count,
        soonest_expires_at,
    }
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

fn build_windows_from_camel(limits: &CodexCamelRateLimits) -> Vec<StoredWindow> {
    let mut windows = Vec::new();
    if let Some(primary) = &limits.primary
        && let Some(used_pct) = primary.used_percent
    {
        let mins = primary.window_duration_mins.or(Some(300));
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
        let mins = secondary.window_duration_mins.or(Some(10_080));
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
        Some(m) if m.is_multiple_of(1440) => format!("{}d", m / 1440),
        Some(m) if m.is_multiple_of(60) => format!("{}h", m / 60),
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

    #[test]
    fn parses_codex_app_server_response_skipping_notifications() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 10, 0).unwrap();
        let snap = parse_codex_app_server_output(
            &fixture("app_server_rate_limits_response.jsonl"),
            2,
            now,
        )
        .unwrap();

        assert_eq!(snap.provider, ProviderId::Codex);
        assert_eq!(snap.source, TelemetrySource::Rpc);
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].name, "5h");
        assert_eq!(snap.windows[0].used_pct, 32.0);
        assert_eq!(snap.windows[1].name, "7d");
        assert_eq!(snap.windows[1].used_pct, 19.0);
        assert_eq!(
            snap.reset_credits,
            Some(StoredResetCredits {
                available_count: 1,
                soonest_expires_at: Some(Utc.with_ymd_and_hms(2026, 12, 17, 9, 33, 20).unwrap()),
            })
        );
    }

    #[test]
    fn parses_codex_reset_credits_edge_cases() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 10, 0).unwrap();
        let now_ts = now.timestamp();

        // Picks soonest active available expiry, ignoring redeemed and already-expired entries.
        let mixed = format!(
            r#"{{"id":2,"result":{{"rateLimits":{{"primary":{{"usedPercent":10,"windowDurationMins":300,"resetsAt":{}}},"secondary":{{"usedPercent":5,"windowDurationMins":10080,"resetsAt":{}}}}},"rateLimitResetCredits":{{"availableCount":2,"credits":[{{"id":"c1","status":"redeemed","expiresAt":{}}},{{"id":"c2","status":"available","expiresAt":{}}},{{"id":"c3","status":"available","expiresAt":{}}},{{"id":"c4","status":"available","expiresAt":{}}}]}}}}}}"#,
            now_ts + 3600,
            now_ts + 86400,
            now_ts + 60,
            now_ts - 60,
            now_ts + 7200,
            now_ts + 3600,
        );
        let snap_mixed = parse_codex_app_server_output(&mixed, 2, now).unwrap();
        assert_eq!(
            snap_mixed.reset_credits,
            Some(StoredResetCredits {
                available_count: 2,
                soonest_expires_at: DateTime::from_timestamp(now_ts + 3600, 0),
            })
        );

        // `credits: null` preserves `availableCount` with unknown expiry.
        let count_only = format!(
            r#"{{"id":2,"result":{{"rateLimits":{{"primary":{{"usedPercent":10,"windowDurationMins":300,"resetsAt":{}}}}},"rateLimitResetCredits":{{"availableCount":2,"credits":null}}}}}}"#,
            now_ts + 3600,
        );
        let snap_count_only = parse_codex_app_server_output(&count_only, 2, now).unwrap();
        assert_eq!(
            snap_count_only.reset_credits,
            Some(StoredResetCredits {
                available_count: 2,
                soonest_expires_at: None,
            })
        );

        // `availableCount: 0` and missing field both return authoritative 0 (clearing prior credits).
        let zero_json = format!(
            r#"{{"id":2,"result":{{"rateLimits":{{"primary":{{"usedPercent":10,"windowDurationMins":300,"resetsAt":{}}}}},"rateLimitResetCredits":{{"availableCount":0,"credits":[]}}}}}}"#,
            now_ts + 3600,
        );
        let snap_zero = parse_codex_app_server_output(&zero_json, 2, now).unwrap();
        assert_eq!(
            snap_zero.reset_credits,
            Some(StoredResetCredits {
                available_count: 0,
                soonest_expires_at: None,
            })
        );

        let missing_json = format!(
            r#"{{"id":2,"result":{{"rateLimits":{{"primary":{{"usedPercent":10,"windowDurationMins":300,"resetsAt":{}}}}}}}}}"#,
            now_ts + 3600,
        );
        let snap_missing = parse_codex_app_server_output(&missing_json, 2, now).unwrap();
        assert_eq!(
            snap_missing.reset_credits,
            Some(StoredResetCredits {
                available_count: 0,
                soonest_expires_at: None,
            })
        );
    }

    #[test]
    fn resolves_native_codex_exe_from_nested_npm_layout() {
        let dir = tempdir().unwrap();
        let shim = dir.path().join("codex.cmd");
        fs::write(&shim, "@echo off\n").unwrap();

        let native = dir
            .path()
            .join("node_modules/@openai/codex/node_modules/@openai/codex-win32-x64/vendor/x86_64-pc-windows-msvc/bin/codex.exe");
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(&native, b"").unwrap();

        assert_eq!(
            resolve_windows_native_codex_exe_for_arch(&shim, "x86_64"),
            Some(native)
        );
    }

    #[test]
    fn resolves_native_codex_exe_from_hoisted_npm_layout() {
        let dir = tempdir().unwrap();
        let shim = dir.path().join("codex.cmd");
        fs::write(&shim, "@echo off\n").unwrap();

        let native = dir.path().join(
            "node_modules/@openai/codex-win32-arm64/vendor/aarch64-pc-windows-msvc/bin/codex.exe",
        );
        fs::create_dir_all(native.parent().unwrap()).unwrap();
        fs::write(&native, b"").unwrap();

        assert_eq!(
            resolve_windows_native_codex_exe_for_arch(&shim, "aarch64"),
            Some(native)
        );
    }

    #[test]
    fn returns_none_when_native_codex_exe_is_missing() {
        let dir = tempdir().unwrap();
        let shim = dir.path().join("codex.cmd");
        fs::write(&shim, "@echo off\n").unwrap();

        assert_eq!(
            resolve_windows_native_codex_exe_for_arch(&shim, "x86_64"),
            None
        );
        assert_eq!(
            resolve_windows_native_codex_exe_for_arch(&shim, "unknown"),
            None
        );
    }
}
