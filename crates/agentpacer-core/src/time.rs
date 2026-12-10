//! Countdown-first reset timing helpers for AgentPacer.

use chrono::{DateTime, Utc};

const SECONDS_PER_MINUTE: i64 = 60;
const SECONDS_PER_HOUR: i64 = 3600;
const SECONDS_PER_DAY: i64 = 86_400;

/// Format a remaining duration until reset into a compact human-readable countdown.
///
/// Examples: `"reset passed"`, `"< 1m"`, `"42m"`, `"3h"`, `"3h 45m"`, `"2d"`, `"1d 22h"`.
pub fn format_remaining_human(resets_in_seconds: i64, reset_passed: bool) -> String {
    if reset_passed || resets_in_seconds < 0 {
        return "reset passed".to_string();
    }
    if resets_in_seconds < SECONDS_PER_MINUTE {
        return "< 1m".to_string();
    }
    if resets_in_seconds < SECONDS_PER_HOUR {
        let mins = resets_in_seconds / SECONDS_PER_MINUTE;
        return format!("{mins}m");
    }
    if resets_in_seconds < SECONDS_PER_DAY {
        let hours = resets_in_seconds / SECONDS_PER_HOUR;
        let mins = (resets_in_seconds % SECONDS_PER_HOUR) / SECONDS_PER_MINUTE;
        return if mins == 0 {
            format!("{hours}h")
        } else {
            format!("{hours}h {mins}m")
        };
    }

    let days = resets_in_seconds / SECONDS_PER_DAY;
    let hours = (resets_in_seconds % SECONDS_PER_DAY) / SECONDS_PER_HOUR;
    if hours == 0 {
        format!("{days}d")
    } else {
        format!("{days}d {hours}h")
    }
}

/// Compute `(resets_in_seconds, resets_in_human, reset_passed)` relative to `now`.
///
/// When `resets_at` is `None` (such as an untouched quota bucket), returns `(None, None, false)`.
/// When `now > resets_at`, clamps `resets_in_seconds` to `Some(0)`, sets `resets_in_human` to
/// `Some("reset passed")`, and sets `reset_passed` to `true`.
pub fn compute_window_timing(
    resets_at: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> (Option<i64>, Option<String>, bool) {
    let Some(reset_ts) = resets_at else {
        return (None, None, false);
    };

    let delta = (reset_ts - now).num_seconds();
    if delta < 0 {
        (Some(0), Some("reset passed".to_string()), true)
    } else {
        (
            Some(delta),
            Some(format_remaining_human(delta, false)),
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn formats_all_countdown_ranges() {
        assert_eq!(format_remaining_human(0, true), "reset passed");
        assert_eq!(format_remaining_human(-5, false), "reset passed");
        assert_eq!(format_remaining_human(0, false), "< 1m");
        assert_eq!(format_remaining_human(59, false), "< 1m");
        assert_eq!(format_remaining_human(60, false), "1m");
        assert_eq!(format_remaining_human(42 * 60 + 15, false), "42m");
        assert_eq!(format_remaining_human(3 * 3600, false), "3h");
        assert_eq!(format_remaining_human(3 * 3600 + 45 * 60, false), "3h 45m");
        assert_eq!(format_remaining_human(2 * 86_400, false), "2d");
        assert_eq!(
            format_remaining_human(86_400 + 22 * 3600 + 10 * 60, false),
            "1d 22h"
        );
    }

    #[test]
    fn computes_window_timing_for_none_future_and_past() {
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 22, 15, 0).unwrap();

        assert_eq!(compute_window_timing(None, now), (None, None, false));

        let future = Utc.with_ymd_and_hms(2026, 12, 11, 2, 0, 0).unwrap();
        assert_eq!(
            compute_window_timing(Some(future), now),
            (Some(13_500), Some("3h 45m".to_string()), false)
        );

        let exact = now;
        assert_eq!(
            compute_window_timing(Some(exact), now),
            (Some(0), Some("< 1m".to_string()), false)
        );

        let past = Utc.with_ymd_and_hms(2026, 12, 10, 22, 14, 0).unwrap();
        assert_eq!(
            compute_window_timing(Some(past), now),
            (Some(0), Some("reset passed".to_string()), true)
        );
    }
}
