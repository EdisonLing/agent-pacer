//! Claude Code (`claude`) telemetry adapter (`statusLine` passive + ConPTY `/usage` active).

use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{
    DateTime, Datelike, Duration as ChronoDuration, LocalResult, NaiveDate, NaiveTime, TimeZone,
    Utc,
};
use chrono_tz::Tz;
use portable_pty::{CommandBuilder, PtySize, native_pty_system};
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
    let mut has_five = false;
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
        has_five = true;
    }
    if let Some(seven) = limits.seven_day
        && let Some(used_pct) = seven.used_percentage
    {
        if !has_five {
            windows.push(StoredWindow {
                name: "5h".to_string(),
                model_group: None,
                window_minutes: Some(300),
                used_pct: 0.0,
                resets_at: None,
            });
        }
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
        reset_credits: None,
    }))
}

/// Parse stripped or raw ANSI PTY output from `claude /usage`.
///
/// Scans top-to-bottom and upserts each `(model_group, name)` window so post-refresh
/// emissions overwrite pre-refresh cached values, while unchanged windows rendered before
/// `"Refreshing usage"` are preserved. Also handles Ink screen-reader diff re-emissions
/// that omit the `"Current session"` header when only the percentage changes.
pub fn parse_claude_usage_pty(
    raw_text: &str,
    now: DateTime<Utc>,
) -> Result<ProviderSnapshot, CoreError> {
    let stripped = strip_ansi_sequences(raw_text);
    let lines: Vec<&str> = stripped
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    let mut windows: Vec<StoredWindow> = Vec::new();
    let mut active_section: Option<(String, Option<String>, Option<u32>)> = None;
    let mut pending_used_pct: Option<f64> = None;

    for (idx, line) in lines.iter().enumerate() {
        let lower = line.to_ascii_lowercase();

        if let Some(section) = detect_usage_section(&lower, line) {
            flush_pending_window(
                &mut windows,
                &mut active_section,
                &mut pending_used_pct,
                None,
            );
            active_section = Some(section);
            continue;
        }

        if is_section_terminator(&lower) {
            flush_pending_window(
                &mut windows,
                &mut active_section,
                &mut pending_used_pct,
                None,
            );
            active_section = None;
            continue;
        }

        if let Some(pct) = parse_pct_line(&lower) {
            if active_section.is_none()
                && let Some(next_line) = lines.get(idx + 1)
                && next_line.to_ascii_lowercase().starts_with("resets ")
            {
                active_section = Some(infer_section_from_reset_line(next_line));
            }
            if active_section.is_some() {
                pending_used_pct = Some(pct);
            }
            continue;
        }

        if active_section.is_some() && lower.starts_with("resets ") {
            let resets_at = parse_claude_reset_line(line, now)?;
            flush_pending_window(
                &mut windows,
                &mut active_section,
                &mut pending_used_pct,
                Some(resets_at),
            );
            active_section = None;
        }
    }

    flush_pending_window(
        &mut windows,
        &mut active_section,
        &mut pending_used_pct,
        None,
    );

    if windows.is_empty() {
        return Err(CoreError::Parse(
            "failed to extract any usage windows from claude /usage output".to_string(),
        ));
    }

    Ok(ProviderSnapshot {
        provider: ProviderId::Claude,
        source: TelemetrySource::CliPty,
        observed_at: now,
        windows,
        merge_mode: MergeMode::ReplaceWindows,
        reset_credits: None,
    })
}

fn infer_section_from_reset_line(line: &str) -> (String, Option<String>, Option<u32>) {
    if line.contains(',') {
        ("7d".to_string(), None, Some(10_080))
    } else {
        ("5h".to_string(), None, Some(300))
    }
}

/// Spawn `claude --safe-mode --strict-mcp-config --ax-screen-reader` inside a hidden PTY,
/// issue `/usage`, wait for the two-stage `Refreshing usage` render to complete, and parse it.
pub async fn refresh_claude_pty(
    probe_dir: &Path,
    timeout: Duration,
) -> Result<ProviderSnapshot, CoreError> {
    let bin = crate::providers::resolve_vendor_cli("claude").ok_or_else(|| {
        CoreError::ProviderUnavailable(
            "claude CLI not found on PATH; install Claude Code to refresh claude quotas"
                .to_string(),
        )
    })?;
    let probe_dir = probe_dir.to_path_buf();

    let handle =
        tokio::task::spawn_blocking(move || run_claude_pty_blocking(&bin, &probe_dir, timeout));
    handle
        .await
        .map_err(|e| CoreError::CommandFailed(format!("PTY worker panicked: {e}")))?
}

fn build_claude_pty_command(bin: &Path, probe_dir: &Path) -> CommandBuilder {
    build_claude_pty_command_for_os(bin, probe_dir, cfg!(windows))
}

fn build_claude_pty_command_for_os(
    bin: &Path,
    probe_dir: &Path,
    is_windows: bool,
) -> CommandBuilder {
    let ext = bin
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase);
    let mut cmd = if is_windows && matches!(ext.as_deref(), Some("cmd" | "bat")) {
        let mut c = CommandBuilder::new("cmd");
        c.args([
            "/C",
            &bin.to_string_lossy(),
            "--safe-mode",
            "--strict-mcp-config",
            "--ax-screen-reader",
        ]);
        c
    } else {
        let mut c = CommandBuilder::new(bin);
        c.args(["--safe-mode", "--strict-mcp-config", "--ax-screen-reader"]);
        c
    };
    cmd.env("DISABLE_AUTOUPDATER", "1");
    cmd.cwd(probe_dir);
    cmd
}

fn run_claude_pty_blocking(
    bin: &Path,
    probe_dir: &Path,
    timeout: Duration,
) -> Result<ProviderSnapshot, CoreError> {
    fs::create_dir_all(probe_dir)?;

    let pty_system = native_pty_system();
    let pair = pty_system
        .openpty(PtySize {
            rows: 40,
            cols: 120,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| CoreError::CommandFailed(format!("failed to open PTY: {e}")))?;

    let cmd = build_claude_pty_command(bin, probe_dir);

    let mut child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|e| CoreError::CommandFailed(format!("failed to spawn claude PTY: {e}")))?;
    drop(pair.slave);

    let mut reader = pair
        .master
        .try_clone_reader()
        .map_err(|e| CoreError::CommandFailed(format!("failed to clone PTY reader: {e}")))?;
    let mut writer = pair
        .master
        .take_writer()
        .map_err(|e| CoreError::CommandFailed(format!("failed to open PTY writer: {e}")))?;

    let captured = Arc::new(Mutex::new(String::new()));
    let captured_bg = Arc::clone(&captured);
    let reader_thread = std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&buf[..n]);
                    if let Ok(mut guard) = captured_bg.lock() {
                        guard.push_str(&chunk);
                    }
                }
            }
        }
    });

    let start = Instant::now();
    let mut dsr_handled = 0usize;
    let mut sent_trust = false;
    let mut sent_usage = false;
    let mut refresh_seen_at: Option<Instant> = None;

    let outcome = loop {
        if start.elapsed() >= timeout {
            break Err(CoreError::Timeout(timeout.as_secs()));
        }

        std::thread::sleep(Duration::from_millis(200));

        let raw_snapshot = captured.lock().map(|g| g.clone()).unwrap_or_default();

        // Reply to Terminal Device Status Report (ESC[6n) queries if emitted.
        let dsr_count = raw_snapshot.matches("\x1b[6n").count();
        if dsr_count > dsr_handled {
            for _ in 0..(dsr_count - dsr_handled) {
                let _ = writer.write_all(b"\x1b[1;1R");
            }
            let _ = writer.flush();
            dsr_handled = dsr_count;
        }

        let clean = strip_ansi_sequences(&raw_snapshot);
        let lower = clean.to_ascii_lowercase();

        if !sent_trust
            && (lower.contains("enter y/n:")
                || lower.contains("trust this folder")
                || lower.contains("quick safety check"))
        {
            let _ = writer.write_all(b"y\r");
            let _ = writer.flush();
            sent_trust = true;
            std::thread::sleep(Duration::from_millis(800));
            continue;
        }

        if !sent_usage && (lower.contains("safe mode:") || lower.contains("try \"")) {
            std::thread::sleep(Duration::from_millis(350));
            let _ = writer.write_all(b"/usage");
            let _ = writer.flush();
            std::thread::sleep(Duration::from_millis(300));
            let _ = writer.write_all(b"\r");
            let _ = writer.flush();
            std::thread::sleep(Duration::from_millis(250));
            let _ = writer.write_all(b"\r");
            let _ = writer.flush();
            sent_usage = true;
            continue;
        }

        if sent_usage {
            if lower.contains("failed to load") {
                break Err(CoreError::CommandFailed(
                    "claude /usage reported failed to load".to_string(),
                ));
            }
            let has_windows = lower.contains("current session")
                && lower.contains("% used")
                && lower.contains("resets ");

            if has_windows && lower.contains("refreshing usage") && refresh_seen_at.is_none() {
                refresh_seen_at = Some(Instant::now());
            }

            let settled = has_windows
                && (lower.contains("usage credits")
                    || refresh_seen_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(2400)));

            if settled {
                std::thread::sleep(Duration::from_millis(300));
                let final_raw = captured.lock().map(|g| g.clone()).unwrap_or_default();
                break parse_claude_usage_pty(&final_raw, Utc::now());
            }
        }
    };

    drop(writer);
    drop(pair.master);
    let _ = child.kill();
    let _ = child.wait();
    let _ = reader_thread.join();

    outcome
}

fn flush_pending_window(
    windows: &mut Vec<StoredWindow>,
    active_section: &mut Option<(String, Option<String>, Option<u32>)>,
    pending_used_pct: &mut Option<f64>,
    resets_at: Option<DateTime<Utc>>,
) {
    if let (Some((name, model_group, window_minutes)), Some(used_pct)) =
        (active_section.as_ref(), *pending_used_pct)
    {
        let next = StoredWindow {
            name: name.clone(),
            model_group: model_group.clone(),
            window_minutes: *window_minutes,
            used_pct,
            resets_at,
        };
        if let Some(existing) = windows
            .iter_mut()
            .find(|w| w.model_group == next.model_group && w.name == next.name)
        {
            *existing = next;
        } else {
            windows.push(next);
        }
    }
    *pending_used_pct = None;
}

fn detect_usage_section(
    lower: &str,
    original: &str,
) -> Option<(String, Option<String>, Option<u32>)> {
    if lower == "current session" {
        return Some(("5h".to_string(), None, Some(300)));
    }
    if lower == "current week (all models)" {
        return Some(("7d".to_string(), None, Some(10_080)));
    }
    if lower.starts_with("current week (")
        && let Some(start) = original.find('(')
        && let Some(end) = original[start + 1..].find(')')
    {
        let model = original[start + 1..start + 1 + end]
            .trim()
            .to_ascii_lowercase();
        if !model.is_empty() {
            return Some(("7d".to_string(), Some(model), Some(10_080)));
        }
    }
    None
}

fn is_section_terminator(lower: &str) -> bool {
    lower.starts_with("what's contributing")
        || lower.starts_with("usage credits")
        || lower.starts_with("last 24h")
        || lower.starts_with("subagents")
        || lower.starts_with("mcp servers")
}

fn parse_pct_line(lower: &str) -> Option<f64> {
    if let Some(idx) = lower.find("% used") {
        let prefix = lower[..idx].trim();
        let num_str = prefix
            .rsplit(|c: char| !c.is_ascii_digit() && c != '.')
            .next()?;
        return num_str.parse::<f64>().ok();
    }
    if let Some(idx) = lower.find("% left") {
        let prefix = lower[..idx].trim();
        let num_str = prefix
            .rsplit(|c: char| !c.is_ascii_digit() && c != '.')
            .next()?;
        let left = num_str.parse::<f64>().ok()?;
        return Some((100.0 - left).clamp(0.0, 100.0));
    }
    None
}

/// Parse Claude `/usage` reset strings like:
/// - `Resets 9:30pm (America/New_York)`
/// - `Resets Dec 14, 2pm (America/New_York)`
pub fn parse_claude_reset_line(line: &str, now: DateTime<Utc>) -> Result<DateTime<Utc>, CoreError> {
    let trimmed = line.trim();
    let rest = trimmed
        .strip_prefix("Resets ")
        .or_else(|| trimmed.strip_prefix("resets "))
        .ok_or_else(|| CoreError::Parse(format!("invalid reset line: {trimmed}")))?
        .trim();

    let (time_part, tz) = if let Some(open) = rest.rfind('(')
        && let Some(close) = rest[open + 1..].find(')')
    {
        let tz_name = rest[open + 1..open + 1 + close].trim();
        let tz: Tz = tz_name.parse().map_err(|_| {
            CoreError::Parse(format!("unknown IANA timezone '{tz_name}' in '{trimmed}'"))
        })?;
        (rest[..open].trim(), tz)
    } else {
        return Err(CoreError::Parse(format!(
            "missing IANA timezone in reset line: '{trimmed}'"
        )));
    };

    let now_local = now.with_timezone(&tz);

    if let Some((date_str, clock_str)) = time_part.split_once(',') {
        let (month, day) = parse_month_day(date_str.trim())?;
        let naive_time = parse_12h_clock(clock_str.trim())?;

        // Pick the year closest to `now_local` (handles Dec -> Jan rollover cleanly).
        let base_year = now_local.year();
        let mut best: Option<DateTime<Utc>> = None;
        for year in [base_year - 1, base_year, base_year + 1] {
            if let Some(date) = NaiveDate::from_ymd_opt(year, month, day) {
                let dt_utc = resolve_local_datetime(tz, date, naive_time)?;
                let diff = (dt_utc - now).num_days().abs();
                if diff <= 185 {
                    best = Some(dt_utc);
                    break;
                }
            }
        }
        best.ok_or_else(|| CoreError::Parse(format!("invalid reset date '{time_part}'")))
    } else {
        let naive_time = parse_12h_clock(time_part)?;
        let today = now_local.date_naive();
        let mut candidate = resolve_local_datetime(tz, today, naive_time)?;
        if candidate <= now {
            let tomorrow = today + ChronoDuration::days(1);
            candidate = resolve_local_datetime(tz, tomorrow, naive_time)?;
        }
        Ok(candidate)
    }
}

fn resolve_local_datetime(
    tz: Tz,
    date: NaiveDate,
    time: NaiveTime,
) -> Result<DateTime<Utc>, CoreError> {
    let naive = date.and_time(time);
    match tz.from_local_datetime(&naive) {
        LocalResult::Single(dt) => Ok(dt.with_timezone(&Utc)),
        LocalResult::Ambiguous(first, _) => Ok(first.with_timezone(&Utc)),
        LocalResult::None => {
            // Spring-forward gap: nudge forward 1 hour.
            let nudged = naive + ChronoDuration::hours(1);
            match tz.from_local_datetime(&nudged) {
                LocalResult::Single(dt) | LocalResult::Ambiguous(dt, _) => {
                    Ok(dt.with_timezone(&Utc))
                }
                LocalResult::None => Err(CoreError::Parse(format!(
                    "non-existent local datetime {naive} in {tz}"
                ))),
            }
        }
    }
}

fn parse_12h_clock(raw: &str) -> Result<NaiveTime, CoreError> {
    let lower = raw.trim().to_ascii_lowercase();
    let (digits, is_pm) = if let Some(s) = lower.strip_suffix("am") {
        (s.trim(), false)
    } else if let Some(s) = lower.strip_suffix("pm") {
        (s.trim(), true)
    } else {
        return Err(CoreError::Parse(format!("missing am/pm in clock '{raw}'")));
    };

    let (hour_str, min_str) = match digits.split_once(':') {
        Some((h, m)) => (h.trim(), m.trim()),
        None => (digits, "0"),
    };

    let hour12: u32 = hour_str
        .parse()
        .map_err(|_| CoreError::Parse(format!("invalid hour in '{raw}'")))?;
    let minute: u32 = min_str
        .parse()
        .map_err(|_| CoreError::Parse(format!("invalid minute in '{raw}'")))?;

    if !(1..=12).contains(&hour12) || minute >= 60 {
        return Err(CoreError::Parse(format!("out-of-range clock '{raw}'")));
    }

    let hour24 = match (hour12, is_pm) {
        (12, false) => 0,
        (12, true) => 12,
        (h, false) => h,
        (h, true) => h + 12,
    };

    NaiveTime::from_hms_opt(hour24, minute, 0)
        .ok_or_else(|| CoreError::Parse(format!("invalid NaiveTime '{raw}'")))
}

fn parse_month_day(raw: &str) -> Result<(u32, u32), CoreError> {
    let mut parts = raw.split_whitespace();
    let month_str = parts
        .next()
        .ok_or_else(|| CoreError::Parse(format!("missing month in '{raw}'")))?;
    let day_str = parts
        .next()
        .ok_or_else(|| CoreError::Parse(format!("missing day in '{raw}'")))?;

    let month = match month_str.to_ascii_lowercase().as_str() {
        "jan" | "january" => 1,
        "feb" | "february" => 2,
        "mar" | "march" => 3,
        "apr" | "april" => 4,
        "may" => 5,
        "jun" | "june" => 6,
        "jul" | "july" => 7,
        "aug" | "august" => 8,
        "sep" | "sept" | "september" => 9,
        "oct" | "october" => 10,
        "nov" | "november" => 11,
        "dec" | "december" => 12,
        _ => return Err(CoreError::Parse(format!("unknown month '{month_str}'"))),
    };

    let day: u32 = day_str
        .trim_end_matches([',', '.'])
        .parse()
        .map_err(|_| CoreError::Parse(format!("invalid day '{day_str}'")))?;

    Ok((month, day))
}

/// Strip ANSI/VT escape sequences from ConPTY / PTY output cleanly.
pub fn strip_ansi_sequences(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = String::with_capacity(raw.len());
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 >= bytes.len() {
                break;
            }
            match bytes[i + 1] {
                b'[' => {
                    // CSI sequence: ESC [ <params> <final 0x40..=0x7E>
                    let start = i + 2;
                    let mut j = start;
                    while j < bytes.len() && !(0x40..=0x7e).contains(&bytes[j]) {
                        j += 1;
                    }
                    if j < bytes.len() {
                        let final_byte = bytes[j];
                        let params = std::str::from_utf8(&bytes[start..j]).unwrap_or("");
                        match final_byte {
                            b'C' => {
                                let count = params.parse::<usize>().unwrap_or(1).min(40);
                                for _ in 0..count {
                                    out.push(' ');
                                }
                            }
                            b'H' | b'f' => out.push('\n'),
                            _ => {}
                        }
                        i = j + 1;
                        continue;
                    }
                    break;
                }
                b']' => {
                    // OSC sequence: terminated by BEL (0x07) or ST (ESC \)
                    let mut j = i + 2;
                    while j < bytes.len() {
                        if bytes[j] == 0x07 {
                            j += 1;
                            break;
                        }
                        if bytes[j] == 0x1b && j + 1 < bytes.len() && bytes[j + 1] == b'\\' {
                            j += 2;
                            break;
                        }
                        j += 1;
                    }
                    i = j;
                    continue;
                }
                _ => {
                    i += 2;
                    continue;
                }
            }
        }

        if bytes[i] == b'\r' {
            out.push('\n');
            i += 1;
            continue;
        }

        // Decode UTF-8 character safely from current byte index.
        let rest = &raw[i..];
        if let Some(ch) = rest.chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }

    out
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

    #[test]
    fn parses_two_stage_claude_usage_pty_fixture() {
        // 2026-12-10 23:00 UTC = 18:00 America/New_York (EST, UTC-5)
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 23, 0, 0).unwrap();
        let snap = parse_claude_usage_pty(&fixture("usage_pty_screen_reader.txt"), now).unwrap();

        assert_eq!(snap.provider, ProviderId::Claude);
        assert_eq!(snap.source, TelemetrySource::CliPty);
        assert_eq!(snap.windows.len(), 2);

        // Must pick post-refresh 24% & 61%, not pre-refresh 21% & 58%.
        assert_eq!(snap.windows[0].name, "5h");
        assert_eq!(snap.windows[0].used_pct, 24.0);
        assert_eq!(
            snap.windows[0].resets_at,
            Some(Utc.with_ymd_and_hms(2026, 12, 11, 2, 30, 0).unwrap())
        );

        assert_eq!(snap.windows[1].name, "7d");
        assert_eq!(snap.windows[1].used_pct, 61.0);
        assert_eq!(
            snap.windows[1].resets_at,
            Some(Utc.with_ymd_and_hms(2026, 12, 14, 19, 0, 0).unwrap())
        );
    }

    #[test]
    fn parses_reset_time_rollover_and_year_boundary() {
        // 2026-12-30 23:30 EST = 2026-12-31 04:30 UTC
        let now = Utc.with_ymd_and_hms(2026, 12, 31, 4, 30, 0).unwrap();

        let next_day = parse_claude_reset_line("Resets 1:00am (America/New_York)", now).unwrap();
        assert_eq!(
            next_day,
            Utc.with_ymd_and_hms(2026, 12, 31, 6, 0, 0).unwrap()
        );

        let next_year =
            parse_claude_reset_line("Resets Jan 3, 2pm (America/New_York)", now).unwrap();
        assert_eq!(
            next_year,
            Utc.with_ymd_and_hms(2027, 1, 3, 19, 0, 0).unwrap()
        );
    }

    #[test]
    fn handles_headerless_diff_and_unchanged_post_refresh_render() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 23, 0, 0).unwrap();

        // Case A: Ink diff updates 5h from 2% to 3% without repeating "Current session" header.
        let diff_text = "\
Current session
2% used
Resets 9:30pm (America/New_York)
Current week (all models)
14% used
Resets Dec 14, 2pm (America/New_York)
Refreshing usage…
←/→ to switch · esc to close
3% used
Resets 9:30pm (America/New_York)
Usage credits
Usage credits are off
";
        let snap_a = parse_claude_usage_pty(diff_text, now).unwrap();
        assert_eq!(snap_a.windows.len(), 2);
        assert_eq!(snap_a.windows[0].name, "5h");
        assert_eq!(snap_a.windows[0].used_pct, 3.0);
        assert_eq!(snap_a.windows[1].name, "7d");
        assert_eq!(snap_a.windows[1].used_pct, 14.0);

        // Case B: Values did not change, so nothing after Refreshing usage repeats percentages.
        let unchanged_text = "\
Current session
4% used
Resets 9:30pm (America/New_York)
Current week (all models)
14% used
Resets Dec 14, 2pm (America/New_York)
Refreshing usage…
Usage credits
Usage credits are off
";
        let snap_b = parse_claude_usage_pty(unchanged_text, now).unwrap();
        assert_eq!(snap_b.windows.len(), 2);
        assert_eq!(snap_b.windows[0].used_pct, 4.0);
        assert_eq!(snap_b.windows[1].used_pct, 14.0);
    }

    #[test]
    fn builds_cmd_wrapper_for_windows_shims_only() {
        let probe = Path::new("/tmp/probe");

        let cmd_shim = Path::new(r"C:\Users\<user>\AppData\Roaming\npm\claude.cmd");
        let built_cmd = build_claude_pty_command_for_os(cmd_shim, probe, true);
        let argv_cmd: Vec<String> = built_cmd
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv_cmd,
            vec![
                "cmd",
                "/C",
                r"C:\Users\<user>\AppData\Roaming\npm\claude.cmd",
                "--safe-mode",
                "--strict-mcp-config",
                "--ax-screen-reader",
            ]
        );

        let bat_shim = Path::new(r"C:\Users\<user>\bin\CLAUDE.BAT");
        let built_bat = build_claude_pty_command_for_os(bat_shim, probe, true);
        let argv_bat: Vec<String> = built_bat
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv_bat[0], "cmd");
        assert_eq!(argv_bat[1], "/C");
        assert_eq!(argv_bat[2], r"C:\Users\<user>\bin\CLAUDE.BAT");

        let native_exe = Path::new(r"C:\Users\<user>\.local\bin\claude.exe");
        let built_exe = build_claude_pty_command_for_os(native_exe, probe, true);
        let argv_exe: Vec<String> = built_exe
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv_exe,
            vec![
                r"C:\Users\<user>\.local\bin\claude.exe",
                "--safe-mode",
                "--strict-mcp-config",
                "--ax-screen-reader",
            ]
        );

        let posix = Path::new("/usr/local/bin/claude.cmd");
        let built_posix = build_claude_pty_command_for_os(posix, probe, false);
        let argv_posix: Vec<String> = built_posix
            .get_argv()
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(argv_posix[0], "/usr/local/bin/claude.cmd");
        assert_eq!(
            built_exe.get_env("DISABLE_AUTOUPDATER"),
            Some(std::ffi::OsStr::new("1"))
        );
    }

    #[test]
    fn synthesizes_untouched_5h_when_statusline_only_reports_7d() {
        let now = Utc.with_ymd_and_hms(2026, 12, 15, 22, 0, 0).unwrap();
        let input = r#"{
            "rate_limits": {
                "seven_day": {
                    "used_percentage": 12.5,
                    "resets_at": 1797879600
                }
            }
        }"#;
        let snap = parse_claude_statusline(input, now)
            .unwrap()
            .expect("expected snapshot");
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].name, "5h");
        assert_eq!(snap.windows[0].used_pct, 0.0);
        assert_eq!(snap.windows[0].resets_at, None);
        assert_eq!(snap.windows[1].name, "7d");
        assert_eq!(snap.windows[1].used_pct, 12.5);
        assert!(snap.windows[1].resets_at.is_some());
    }
}
