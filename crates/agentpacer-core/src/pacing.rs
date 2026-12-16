//! Pacing math (linear & pool-conserving smart weekly), global weekly pool aggregation, and ranking.

use std::collections::BTreeMap;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::schema::{
    Freshness, ProviderId, ProviderReport, ProviderStatus, QuotaWindow, SCHEMA_VERSION, UsageReport,
};

/// Weekly pacing target calculation strategy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacingMode {
    /// Independent even linear burn across each window.
    #[default]
    Linear,
    /// Pool-conserving urgency-weighted weekly targets (5h windows remain linear).
    Smart,
}

impl PacingMode {
    pub fn from_str_id(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "linear" => Some(Self::Linear),
            "smart" => Some(Self::Smart),
            _ => None,
        }
    }
}

impl std::fmt::Display for PacingMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Linear => f.write_str("linear"),
            Self::Smart => f.write_str("smart"),
        }
    }
}

/// Minimum percentage remaining required by default on both `5h` and `7d` windows.
pub const MIN_PRIORITY_REMAINING_PCT: f64 = 5.0;

/// Soft `5h` headroom threshold below which automated recommendation score is dampened.
const RUNWAY_DAMPEN_5H_PCT: f64 = 25.0;

/// Pacing classification relative to an even linear burn rate across the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PacingStatus {
    Surplus,
    OnPace,
    Tight,
    Depleted,
    Unused,
    ResetUnverified,
}

/// Pacing metrics for an individual quota window (`5h`, `7d`, etc.).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowPacing {
    pub expected_remaining_pct: f64,
    pub pace_delta_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_pace_ratio: Option<f64>,
    pub status: PacingStatus,
}

/// Combined weekly pacing summary across all enabled providers with weekly quotas.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GlobalPacing {
    pub actual_remaining_pct: f64,
    pub expected_remaining_pct: f64,
    pub pace_delta_pct: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub available_pace_ratio: Option<f64>,
    pub providers_counted: usize,
    pub status: PacingStatus,
}

/// Options governing [`recommend_providers`] eligibility gates and weighting.
#[derive(Debug, Clone)]
pub struct RecommendOptions {
    pub min_5h_pct: f64,
    pub min_7d_pct: f64,
    pub min_weekly_pace_ratio: Option<f64>,
    pub max_stale_seconds: Option<i64>,
    pub allowed_providers: Option<Vec<ProviderId>>,
    pub weights: BTreeMap<ProviderId, f64>,
}

impl Default for RecommendOptions {
    fn default() -> Self {
        Self {
            min_5h_pct: MIN_PRIORITY_REMAINING_PCT,
            min_7d_pct: MIN_PRIORITY_REMAINING_PCT,
            min_weekly_pace_ratio: None,
            max_stale_seconds: None,
            allowed_providers: None,
            weights: BTreeMap::new(),
        }
    }
}

/// Single provider evaluation entry returned by `/v1/recommend` and `agentpacer recommend`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RankedProvider {
    pub provider: ProviderId,
    pub eligible: bool,
    pub score: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_5h_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_7d_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_7d_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pace_delta_7d_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weekly_pace_ratio: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burnable_weekly_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_7d_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_7d_in_human: Option<String>,
    pub freshness: Freshness,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stale_seconds: Option<i64>,
    pub reason: String,
}

/// Top-level recommendation response returned by `GET /v1/recommend` and `agentpacer recommend`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecommendationReport {
    pub schema_version: u32,
    pub generated_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pacing_mode: Option<PacingMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<ProviderId>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub burnable_weekly_pct: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub global_pacing: Option<GlobalPacing>,
    pub ranked: Vec<RankedProvider>,
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn classify_pace(actual_pct: f64, delta_pct: f64) -> PacingStatus {
    if actual_pct <= MIN_PRIORITY_REMAINING_PCT {
        PacingStatus::Depleted
    } else if delta_pct >= 5.0 {
        PacingStatus::Surplus
    } else if delta_pct <= -5.0 {
        PacingStatus::Tight
    } else {
        PacingStatus::OnPace
    }
}

fn safe_pace_ratio(remaining_pct: f64, expected_remaining_pct: f64) -> f64 {
    if remaining_pct <= 0.0 {
        0.0
    } else {
        round2((remaining_pct / expected_remaining_pct.max(1.0)).min(10.0))
    }
}

/// Compute linear burn-rate pacing metrics for a single quota window.
pub fn compute_window_pacing(
    remaining_pct: f64,
    window_minutes: Option<u32>,
    resets_in_seconds: Option<i64>,
    resets_at_present: bool,
    reset_passed: bool,
) -> Option<WindowPacing> {
    if reset_passed {
        return Some(WindowPacing {
            expected_remaining_pct: 100.0,
            pace_delta_pct: 0.0,
            available_pace_ratio: None,
            status: PacingStatus::ResetUnverified,
        });
    }

    if !resets_at_present {
        return Some(WindowPacing {
            expected_remaining_pct: 100.0,
            pace_delta_pct: 0.0,
            available_pace_ratio: None,
            status: PacingStatus::Unused,
        });
    }

    let mins = window_minutes.filter(|&m| m > 0)?;
    let secs_left = resets_in_seconds?;
    let total_secs = f64::from(mins) * 60.0;
    let frac_left = (secs_left as f64 / total_secs).clamp(0.0, 1.0);
    let expected = round2(frac_left * 100.0);
    let rem = remaining_pct.clamp(0.0, 100.0);
    let delta = round2(rem - expected);
    let ratio = safe_pace_ratio(rem, expected);
    let status = classify_pace(rem, delta);

    Some(WindowPacing {
        expected_remaining_pct: expected,
        pace_delta_pct: delta,
        available_pace_ratio: Some(ratio),
        status,
    })
}

/// Select the primary `(5h, 7d)` windows for a provider (ignoring Antigravity's optional `claude_gpt` pool).
pub(crate) fn primary_windows(p: &ProviderReport) -> (Option<&QuotaWindow>, Option<&QuotaWindow>) {
    let (i5h, i7d) = primary_window_indices(p);
    (i5h.map(|i| &p.windows[i]), i7d.map(|i| &p.windows[i]))
}

fn primary_window_indices(p: &ProviderReport) -> (Option<usize>, Option<usize>) {
    let mut c5h = None;
    let mut c7d = None;
    let has_ungrouped =
        p.provider != ProviderId::Agy && p.windows.iter().any(|w| w.model_group.is_none());

    for (idx, w) in p.windows.iter().enumerate() {
        let eligible = match p.provider {
            ProviderId::Agy => w.model_group.as_deref() != Some("claude_gpt"),
            _ if has_ungrouped => w.model_group.is_none(),
            _ => true,
        };
        if !eligible {
            continue;
        }
        if c5h.is_none() && w.name == "5h" {
            c5h = Some(idx);
        } else if c7d.is_none() && w.name == "7d" {
            c7d = Some(idx);
        }
    }

    (c5h, c7d)
}

/// Redistribute total weekly expected usage across active enabled providers weighted by
/// elapsed urgency (`weight * elapsed_fraction^2`) with water-filling `[0, 100]` clamps.
///
/// Leaves all `5h` windows untouched (linear) and collapses to linear when fewer than
/// two active weekly providers exist or reset schedules are identical.
pub fn apply_smart_weekly_pacing(
    providers: &mut [ProviderReport],
    weights: &BTreeMap<ProviderId, f64>,
) {
    struct ActiveWeekly {
        prov_idx: usize,
        win_idx: usize,
        weight: f64,
        linear_used: f64,
        urgency: f64,
        allocated_used: f64,
        capped: bool,
    }

    let mut active: Vec<ActiveWeekly> = Vec::new();
    for (prov_idx, p) in providers.iter().enumerate() {
        if p.status == ProviderStatus::Unavailable {
            continue;
        }
        let (_, Some(win_idx)) = primary_window_indices(p) else {
            continue;
        };
        let w = &p.windows[win_idx];
        if w.reset_passed || w.resets_at.is_none() {
            continue;
        }
        let Some(ref lin_pacing) = w.pacing else {
            continue;
        };
        let weight = weights
            .get(&p.provider)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);
        let linear_used = (100.0 - lin_pacing.expected_remaining_pct).clamp(0.0, 100.0);
        let elapsed_frac = linear_used / 100.0;
        let urgency = weight * elapsed_frac * elapsed_frac;

        active.push(ActiveWeekly {
            prov_idx,
            win_idx,
            weight,
            linear_used,
            urgency,
            allocated_used: linear_used,
            capped: false,
        });
    }

    if active.len() < 2 {
        return;
    }

    let total_pool_used: f64 = active.iter().map(|a| a.weight * a.linear_used).sum();
    let total_urgency: f64 = active.iter().map(|a| a.urgency).sum();
    if total_pool_used <= 0.0 || total_urgency <= 0.0 {
        return;
    }

    let mut remaining_budget = total_pool_used;
    for _ in 0..active.len() {
        let uncapped_urgency: f64 = active.iter().filter(|a| !a.capped).map(|a| a.urgency).sum();
        if uncapped_urgency <= 0.0 {
            break;
        }

        let mut capped_any = false;
        for item in &mut active {
            if item.capped {
                continue;
            }
            let tentative_used = remaining_budget * (item.urgency / uncapped_urgency) / item.weight;
            if tentative_used >= 100.0 {
                item.allocated_used = 100.0;
                item.capped = true;
                remaining_budget -= item.weight * 100.0;
                capped_any = true;
            } else {
                item.allocated_used = tentative_used.max(0.0);
            }
        }

        if !capped_any {
            break;
        }
    }

    for item in active {
        let win = &mut providers[item.prov_idx].windows[item.win_idx];
        let expected = round2((100.0 - item.allocated_used).clamp(0.0, 100.0));
        let rem = win.remaining_pct.clamp(0.0, 100.0);
        let delta = round2(rem - expected);
        let ratio = safe_pace_ratio(rem, expected);
        let status = classify_pace(rem, delta);
        win.pacing = Some(WindowPacing {
            expected_remaining_pct: expected,
            pace_delta_pct: delta,
            available_pace_ratio: Some(ratio),
            status,
        });
    }
}

/// Compute global weekly pacing across all available providers in `providers`, accounting for
/// staggered reset schedules by comparing weighted actual remaining % to weighted expected remaining %.
pub fn compute_global_pacing(
    providers: &[ProviderReport],
    weights: &BTreeMap<ProviderId, f64>,
) -> Option<GlobalPacing> {
    let mut weight_sum = 0.0;
    let mut actual_weighted_sum = 0.0;
    let mut expected_weighted_sum = 0.0;
    let mut counted = 0usize;

    for p in providers {
        if p.status == ProviderStatus::Unavailable {
            continue;
        }
        let (_, Some(w7d)) = primary_windows(p) else {
            continue;
        };

        let w = weights
            .get(&p.provider)
            .copied()
            .filter(|v| v.is_finite() && *v > 0.0)
            .unwrap_or(1.0);

        let (actual, expected) = if w7d.reset_passed || w7d.resets_at.is_none() {
            (100.0, 100.0)
        } else {
            let exp = w7d
                .pacing
                .as_ref()
                .map(|p| p.expected_remaining_pct)
                .or_else(|| {
                    compute_window_pacing(
                        w7d.remaining_pct,
                        w7d.window_minutes,
                        w7d.resets_in_seconds,
                        w7d.resets_at.is_some(),
                        w7d.reset_passed,
                    )
                    .map(|p| p.expected_remaining_pct)
                })
                .unwrap_or(w7d.remaining_pct.clamp(0.0, 100.0));
            (w7d.remaining_pct.clamp(0.0, 100.0), exp)
        };

        weight_sum += w;
        actual_weighted_sum += w * actual;
        expected_weighted_sum += w * expected;
        counted += 1;
    }

    if counted == 0 || weight_sum <= 0.0 {
        return None;
    }

    let actual_remaining_pct = round2(actual_weighted_sum / weight_sum);
    let expected_remaining_pct = round2(expected_weighted_sum / weight_sum);
    let pace_delta_pct = round2(actual_remaining_pct - expected_remaining_pct);
    let ratio = safe_pace_ratio(actual_remaining_pct, expected_remaining_pct);
    let status = classify_pace(actual_remaining_pct, pace_delta_pct);

    Some(GlobalPacing {
        actual_remaining_pct,
        expected_remaining_pct,
        pace_delta_pct,
        available_pace_ratio: Some(ratio),
        providers_counted: counted,
        status,
    })
}

fn effective_window_seconds_left(w: &QuotaWindow, now: DateTime<Utc>) -> Option<i64> {
    if let Some(secs) = w.resets_in_seconds {
        return Some(secs);
    }
    w.resets_at.map(|at| (at - now).num_seconds().max(0))
}

/// Rank providers using weekly pacing (`available_pace_ratio`), `5h` runway dampening, and explicit eligibility gates.
pub fn recommend_providers(report: &UsageReport, opts: &RecommendOptions) -> RecommendationReport {
    let mut ranked = Vec::with_capacity(report.providers.len());

    for p in &report.providers {
        if let Some(allowed) = &opts.allowed_providers
            && !allowed.contains(&p.provider)
        {
            continue;
        }

        if p.status == ProviderStatus::Unavailable || p.windows.is_empty() {
            ranked.push(RankedProvider {
                provider: p.provider,
                eligible: false,
                score: 0.0,
                remaining_5h_pct: None,
                remaining_7d_pct: None,
                expected_7d_pct: None,
                pace_delta_7d_pct: None,
                weekly_pace_ratio: None,
                burnable_weekly_pct: None,
                resets_7d_at: None,
                resets_7d_in_human: None,
                freshness: p.freshness,
                stale_seconds: p.stale_seconds,
                reason: "provider unavailable or no quota recorded".to_string(),
            });
            continue;
        }

        let (w5h_opt, w7d_opt) = primary_windows(p);
        let rem_5h = match w5h_opt {
            Some(w) if w.reset_passed => Some(100.0),
            Some(w) => Some(w.remaining_pct.clamp(0.0, 100.0)),
            None if w7d_opt.is_some() => Some(100.0),
            None => None,
        };
        let rem_7d = w7d_opt.map(|w| w.remaining_pct.clamp(0.0, 100.0));
        let resets_7d_at = w7d_opt.and_then(|w| w.resets_at);
        let resets_7d_in_human = w7d_opt.and_then(|w| w.resets_in_human.clone());

        let pacing_7d = w7d_opt.and_then(|w7d| {
            w7d.pacing.clone().or_else(|| {
                compute_window_pacing(
                    w7d.remaining_pct,
                    w7d.window_minutes.or(Some(10_080)),
                    effective_window_seconds_left(w7d, report.generated_at),
                    w7d.resets_at.is_some(),
                    w7d.reset_passed,
                )
            })
        });

        let expected_7d = pacing_7d.as_ref().map(|x| x.expected_remaining_pct);
        let pace_delta_7d = pacing_7d.as_ref().map(|x| x.pace_delta_pct);
        let weekly_pace_ratio = pacing_7d.as_ref().and_then(|x| x.available_pace_ratio);
        let burnable = match (rem_7d, expected_7d) {
            (Some(r), Some(e)) => Some(round2((r - e).max(0.0))),
            _ => None,
        };

        let mut ineligible_reason: Option<String> = None;

        if let Some(max_stale) = opts.max_stale_seconds
            && p.stale_seconds.is_none_or(|s| s > max_stale)
        {
            ineligible_reason = Some(format!("snapshot older than {max_stale}s"));
        } else if w7d_opt.is_none() {
            ineligible_reason = Some("missing 7d window".to_string());
        } else if rem_5h.is_none_or(|v| v <= opts.min_5h_pct) {
            ineligible_reason = Some(format!(
                "5h remaining ({:.0}%) <= {:.0}% floor",
                rem_5h.unwrap_or(0.0),
                opts.min_5h_pct
            ));
        } else if let Some(w7d) = w7d_opt {
            if w7d.resets_at.is_none() {
                ineligible_reason = Some("7d pool untouched (no active reset clock)".to_string());
            } else if w7d.reset_passed {
                ineligible_reason = Some("7d reset passed (unverified)".to_string());
            } else if w7d.remaining_pct <= opts.min_7d_pct {
                ineligible_reason = Some(format!(
                    "7d remaining ({:.0}%) <= {:.0}% floor",
                    w7d.remaining_pct, opts.min_7d_pct
                ));
            } else if let Some(min_ratio) = opts.min_weekly_pace_ratio
                && weekly_pace_ratio.is_none_or(|r| r < min_ratio)
            {
                ineligible_reason = Some(format!(
                    "weekly pace ratio ({:.2}x) < {:.2}x minimum",
                    weekly_pace_ratio.unwrap_or(0.0),
                    min_ratio
                ));
            }
        }

        if let Some(reason) = ineligible_reason {
            ranked.push(RankedProvider {
                provider: p.provider,
                eligible: false,
                score: 0.0,
                remaining_5h_pct: rem_5h,
                remaining_7d_pct: rem_7d,
                expected_7d_pct: expected_7d,
                pace_delta_7d_pct: pace_delta_7d,
                weekly_pace_ratio,
                burnable_weekly_pct: burnable,
                resets_7d_at,
                resets_7d_in_human,
                freshness: p.freshness,
                stale_seconds: p.stale_seconds,
                reason,
            });
            continue;
        }

        let r5 = rem_5h.unwrap_or(0.0);
        let base_ratio = weekly_pace_ratio.unwrap_or(1.0);
        let runway_factor = if r5 < RUNWAY_DAMPEN_5H_PCT {
            0.5 + 0.5 * (r5 / RUNWAY_DAMPEN_5H_PCT)
        } else {
            1.0
        };
        let score = round2(base_ratio * runway_factor);

        let delta = pace_delta_7d.unwrap_or(0.0);
        let delta_label = if delta >= 0.0 {
            format!("+{delta:.1}% surplus")
        } else {
            format!("{delta:.1}% pace")
        };
        let reason = format!(
            "{base_ratio:.2}x weekly pace ({delta_label}), 5h {:.0}% left",
            r5
        );

        ranked.push(RankedProvider {
            provider: p.provider,
            eligible: true,
            score,
            remaining_5h_pct: rem_5h,
            remaining_7d_pct: rem_7d,
            expected_7d_pct: expected_7d,
            pace_delta_7d_pct: pace_delta_7d,
            weekly_pace_ratio,
            burnable_weekly_pct: burnable,
            resets_7d_at,
            resets_7d_in_human,
            freshness: p.freshness,
            stale_seconds: p.stale_seconds,
            reason,
        });
    }

    ranked.sort_by(|a, b| {
        b.eligible
            .cmp(&a.eligible)
            .then_with(|| {
                b.score
                    .partial_cmp(&a.score)
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| match (a.resets_7d_at, b.resets_7d_at) {
                (Some(ta), Some(tb)) => ta.cmp(&tb),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => std::cmp::Ordering::Equal,
            })
            .then_with(|| {
                b.remaining_5h_pct
                    .unwrap_or(0.0)
                    .partial_cmp(&a.remaining_5h_pct.unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
            })
            .then_with(|| {
                a.stale_seconds
                    .unwrap_or(i64::MAX)
                    .cmp(&b.stale_seconds.unwrap_or(i64::MAX))
            })
    });

    let top = ranked.iter().find(|r| r.eligible);
    let recommended = top.map(|r| r.provider);
    let burnable_weekly_pct = top.and_then(|r| r.burnable_weekly_pct);
    let reason = top
        .map(|r| format!("{}: {}", r.provider, r.reason))
        .unwrap_or_else(|| "no eligible provider matches constraints".to_string());

    let global_pacing = report
        .global_pacing
        .clone()
        .or_else(|| compute_global_pacing(&report.providers, &opts.weights));

    RecommendationReport {
        schema_version: SCHEMA_VERSION,
        generated_at: report.generated_at,
        pacing_mode: report.pacing_mode,
        recommended,
        reason,
        burnable_weekly_pct,
        global_pacing,
        ranked,
    }
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    fn mk_win(
        name: &str,
        model_group: Option<&str>,
        remaining_pct: f64,
        resets_at: Option<DateTime<Utc>>,
        now: DateTime<Utc>,
        reset_passed: bool,
    ) -> QuotaWindow {
        let mins = if name == "5h" { 300 } else { 10_080 };
        let secs = resets_at.map(|at| (at - now).num_seconds().max(0));
        let pacing = compute_window_pacing(
            remaining_pct,
            Some(mins),
            secs,
            resets_at.is_some(),
            reset_passed,
        );
        QuotaWindow {
            name: name.to_string(),
            model_group: model_group.map(str::to_string),
            window_minutes: Some(mins),
            used_pct: round2((100.0 - remaining_pct).clamp(0.0, 100.0)),
            remaining_pct,
            resets_at,
            resets_in_seconds: secs,
            resets_in_human: None,
            reset_passed,
            pacing,
        }
    }

    #[test]
    fn computes_linear_window_pacing_and_special_states() {
        // Halfway through 7d window -> expected 50%; actual 70% -> +20% surplus, 1.4x ratio.
        let p = compute_window_pacing(70.0, Some(10_080), Some(302_400), true, false).unwrap();
        assert_eq!(p.expected_remaining_pct, 50.0);
        assert_eq!(p.pace_delta_pct, 20.0);
        assert_eq!(p.available_pace_ratio, Some(1.4));
        assert_eq!(p.status, PacingStatus::Surplus);

        // Untouched pool -> Unused.
        let unused = compute_window_pacing(100.0, Some(10_080), None, false, false).unwrap();
        assert_eq!(unused.status, PacingStatus::Unused);
        assert_eq!(unused.available_pace_ratio, None);

        // Reset passed -> ResetUnverified.
        let reset = compute_window_pacing(20.0, Some(300), Some(0), true, true).unwrap();
        assert_eq!(reset.status, PacingStatus::ResetUnverified);
    }

    #[test]
    fn computes_staggered_reset_global_weekly_pacing_and_weights() {
        let now = Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap();
        let providers = vec![
            // Claude: 3.5d left (expected 50%), 70% actual (+20% surplus)
            ProviderReport {
                provider: ProviderId::Claude,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    70.0,
                    Some(now + chrono::Duration::hours(84)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
            // Codex: 1.75d left (expected 25%), 25% actual (0% on pace)
            ProviderReport {
                provider: ProviderId::Codex,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    25.0,
                    Some(now + chrono::Duration::hours(42)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
        ];

        // Equal weights: actual avg (70 + 25)/2 = 47.5%, expected avg (50 + 25)/2 = 37.5%, delta = +10.0%.
        let gp = compute_global_pacing(&providers, &BTreeMap::new()).unwrap();
        assert_eq!(gp.providers_counted, 2);
        assert_eq!(gp.actual_remaining_pct, 47.5);
        assert_eq!(gp.expected_remaining_pct, 37.5);
        assert_eq!(gp.pace_delta_pct, 10.0);
        assert_eq!(gp.status, PacingStatus::Surplus);

        // Double weight on Claude (2.0 vs 1.0): actual = 55.0%, expected = 41.67%, delta = +13.33%.
        let mut weights = BTreeMap::new();
        weights.insert(ProviderId::Claude, 2.0);
        let gp_weighted = compute_global_pacing(&providers, &weights).unwrap();
        assert_eq!(gp_weighted.actual_remaining_pct, 55.0);
        assert_eq!(gp_weighted.expected_remaining_pct, 41.67);
        assert_eq!(gp_weighted.pace_delta_pct, 13.33);
    }

    #[test]
    fn recommend_ranks_by_weekly_pace_ratio_and_dampens_low_5h_runway() {
        let now = Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap();
        let report = UsageReport {
            schema_version: SCHEMA_VERSION,
            generated_at: now,
            providers: vec![
                // Claude: 2d left (~28.57% expected), 60% actual -> 2.1x pace ratio, 80% 5h -> full 2.10 score
                ProviderReport {
                    provider: ProviderId::Claude,
                    status: ProviderStatus::Ok,
                    freshness: Freshness::Live,
                    source: None,
                    observed_at: Some(now),
                    stale_seconds: Some(0),
                    windows: vec![
                        mk_win(
                            "5h",
                            None,
                            80.0,
                            Some(now + chrono::Duration::hours(3)),
                            now,
                            false,
                        ),
                        mk_win(
                            "7d",
                            None,
                            60.0,
                            Some(now + chrono::Duration::days(2)),
                            now,
                            false,
                        ),
                    ],
                    error: None,
                    reset_credits: None,
                },
                // Codex: 2d left (~28.57% expected), 70% actual -> 2.45x ratio, BUT 5h is 8% (<25%) -> dampened score (~1.62)
                ProviderReport {
                    provider: ProviderId::Codex,
                    status: ProviderStatus::Ok,
                    freshness: Freshness::Live,
                    source: None,
                    observed_at: Some(now),
                    stale_seconds: Some(0),
                    windows: vec![
                        mk_win(
                            "5h",
                            None,
                            8.0,
                            Some(now + chrono::Duration::hours(1)),
                            now,
                            false,
                        ),
                        mk_win(
                            "7d",
                            None,
                            70.0,
                            Some(now + chrono::Duration::days(2)),
                            now,
                            false,
                        ),
                    ],
                    error: None,
                    reset_credits: None,
                },
            ],
            pacing_mode: None,
            global_pacing: None,
            recommended: None,
        };

        let rec = recommend_providers(&report, &RecommendOptions::default());
        assert_eq!(rec.recommended, Some(ProviderId::Claude));

        // Requiring min_5h_pct = 20 disqualifies Codex cleanly.
        let strict = recommend_providers(
            &report,
            &RecommendOptions {
                min_5h_pct: 20.0,
                ..RecommendOptions::default()
            },
        );
        assert_eq!(strict.recommended, Some(ProviderId::Claude));
        assert!(!strict.ranked[1].eligible);
    }

    #[test]
    fn smart_weekly_pacing_conserves_total_pool_and_increases_ambition_for_soonest_reset() {
        let now = Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap();
        let mut providers = vec![
            // Agy: 1d left (~14.29% linear expected), 5h also present to verify 5h stays linear
            ProviderReport {
                provider: ProviderId::Agy,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![
                    mk_win(
                        "5h",
                        Some("gemini"),
                        50.0,
                        Some(now + chrono::Duration::minutes(150)),
                        now,
                        false,
                    ),
                    mk_win(
                        "7d",
                        Some("gemini"),
                        40.0,
                        Some(now + chrono::Duration::days(1)),
                        now,
                        false,
                    ),
                ],
                error: None,
                reset_credits: None,
            },
            // Claude: 4d left (~57.14% linear expected)
            ProviderReport {
                provider: ProviderId::Claude,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    60.0,
                    Some(now + chrono::Duration::days(4)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
            // Codex: 6.5d left (~92.86% linear expected)
            ProviderReport {
                provider: ProviderId::Codex,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    90.0,
                    Some(now + chrono::Duration::hours(156)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
        ];

        let linear_global = compute_global_pacing(&providers, &BTreeMap::new()).unwrap();
        let agy_5h_linear = providers[0].windows[0]
            .pacing
            .as_ref()
            .unwrap()
            .expected_remaining_pct;
        let agy_lin = providers[0].windows[1]
            .pacing
            .as_ref()
            .unwrap()
            .expected_remaining_pct;
        let codex_lin = providers[2].windows[0]
            .pacing
            .as_ref()
            .unwrap()
            .expected_remaining_pct;

        apply_smart_weekly_pacing(&mut providers, &BTreeMap::new());
        let smart_global = compute_global_pacing(&providers, &BTreeMap::new()).unwrap();

        // Total pool expectation is conserved across smart redistribution.
        assert!(
            (linear_global.expected_remaining_pct - smart_global.expected_remaining_pct).abs()
                <= 0.05
        );
        // 5h window stays linear.
        assert_eq!(
            providers[0].windows[0]
                .pacing
                .as_ref()
                .unwrap()
                .expected_remaining_pct,
            agy_5h_linear
        );
        // Expiring vendor (Agy, 1d left) expects fewer % remaining; freshly reset (Codex, 6.5d) expects more % remaining.
        let agy_smart = providers[0].windows[1]
            .pacing
            .as_ref()
            .unwrap()
            .expected_remaining_pct;
        let codex_smart = providers[2].windows[0]
            .pacing
            .as_ref()
            .unwrap()
            .expected_remaining_pct;
        assert!(
            agy_smart < agy_lin,
            "agy_smart={agy_smart} agy_lin={agy_lin}"
        );
        assert!(
            codex_smart > codex_lin,
            "codex_smart={codex_smart} codex_lin={codex_lin}"
        );
    }

    #[test]
    fn smart_weekly_pacing_waterfills_clamped_vendors_and_collapses_on_ties() {
        let now = Utc.with_ymd_and_hms(2026, 12, 14, 12, 0, 0).unwrap();
        // Extreme stagger: vendor A has 12h left (linear used ~92.86%), vendor B has 1d left (used ~85.71%), vendor C has 6.5d left.
        let mut extreme = vec![
            ProviderReport {
                provider: ProviderId::Agy,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    Some("gemini"),
                    20.0,
                    Some(now + chrono::Duration::hours(12)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
            ProviderReport {
                provider: ProviderId::Claude,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    30.0,
                    Some(now + chrono::Duration::days(1)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
            ProviderReport {
                provider: ProviderId::Codex,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    95.0,
                    Some(now + chrono::Duration::days(3)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
        ];

        let lin_pool = compute_global_pacing(&extreme, &BTreeMap::new()).unwrap();
        apply_smart_weekly_pacing(&mut extreme, &BTreeMap::new());
        let smart_pool = compute_global_pacing(&extreme, &BTreeMap::new()).unwrap();
        assert_eq!(
            extreme[0].windows[0]
                .pacing
                .as_ref()
                .unwrap()
                .expected_remaining_pct,
            0.0
        );
        assert!(
            (lin_pool.expected_remaining_pct - smart_pool.expected_remaining_pct).abs() <= 0.05
        );

        // Identical reset times collapse cleanly to linear.
        let mut tied = vec![
            ProviderReport {
                provider: ProviderId::Claude,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    60.0,
                    Some(now + chrono::Duration::days(3)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
            ProviderReport {
                provider: ProviderId::Codex,
                status: ProviderStatus::Ok,
                freshness: Freshness::Live,
                source: None,
                observed_at: Some(now),
                stale_seconds: Some(0),
                windows: vec![mk_win(
                    "7d",
                    None,
                    40.0,
                    Some(now + chrono::Duration::days(3)),
                    now,
                    false,
                )],
                error: None,
                reset_credits: None,
            },
        ];
        let claude_lin = tied[0].windows[0]
            .pacing
            .as_ref()
            .unwrap()
            .expected_remaining_pct;
        apply_smart_weekly_pacing(&mut tied, &BTreeMap::new());
        assert_eq!(
            tied[0].windows[0]
                .pacing
                .as_ref()
                .unwrap()
                .expected_remaining_pct,
            claude_lin
        );

        // Recommend updates to reflect Smart weekly pace ratio.
        let report = UsageReport {
            schema_version: SCHEMA_VERSION,
            generated_at: now,
            pacing_mode: Some(PacingMode::Smart),
            global_pacing: Some(smart_pool),
            recommended: None,
            providers: extreme
                .into_iter()
                .map(|mut p| {
                    p.windows.push(mk_win(
                        "5h",
                        (p.provider == ProviderId::Agy).then_some("gemini"),
                        80.0,
                        Some(now + chrono::Duration::hours(3)),
                        now,
                        false,
                    ));
                    p
                })
                .collect(),
        };
        let rec = recommend_providers(&report, &RecommendOptions::default());
        assert_eq!(rec.pacing_mode, Some(PacingMode::Smart));
        assert_eq!(rec.recommended, Some(ProviderId::Agy));
    }

    #[test]
    fn recommend_treats_omitted_5h_window_as_full_runway() {
        let now = Utc.with_ymd_and_hms(2026, 12, 15, 22, 0, 0).unwrap();
        let make_providers = || {
            vec![
                // Claude Code: statusLine omitted five_hour (untouched 5h), 7d at 100% with 5d 16h left
                ProviderReport {
                    provider: ProviderId::Claude,
                    status: ProviderStatus::Ok,
                    freshness: Freshness::Recent,
                    source: None,
                    observed_at: Some(now - chrono::Duration::minutes(30)),
                    stale_seconds: Some(1800),
                    windows: vec![mk_win(
                        "7d",
                        None,
                        100.0,
                        Some(now + chrono::Duration::hours(5 * 24 + 16)),
                        now,
                        false,
                    )],
                    error: None,
                    reset_credits: None,
                },
                // Codex CLI: 5h & 7d both 100%, 7d resets later (6d 20h left)
                ProviderReport {
                    provider: ProviderId::Codex,
                    status: ProviderStatus::Ok,
                    freshness: Freshness::Recent,
                    source: None,
                    observed_at: Some(now - chrono::Duration::hours(3)),
                    stale_seconds: Some(10_800),
                    windows: vec![
                        mk_win(
                            "5h",
                            None,
                            100.0,
                            Some(now + chrono::Duration::minutes(95)),
                            now,
                            false,
                        ),
                        mk_win(
                            "7d",
                            None,
                            100.0,
                            Some(now + chrono::Duration::hours(6 * 24 + 20)),
                            now,
                            false,
                        ),
                    ],
                    error: None,
                    reset_credits: None,
                },
                // Antigravity: 5h 100%, 7d behind pace (42% remaining, 4d 14h left)
                ProviderReport {
                    provider: ProviderId::Agy,
                    status: ProviderStatus::Ok,
                    freshness: Freshness::Recent,
                    source: None,
                    observed_at: Some(now - chrono::Duration::hours(2)),
                    stale_seconds: Some(7200),
                    windows: vec![
                        mk_win(
                            "5h",
                            Some("gemini"),
                            100.0,
                            Some(now + chrono::Duration::minutes(47)),
                            now,
                            false,
                        ),
                        mk_win(
                            "7d",
                            Some("gemini"),
                            42.0,
                            Some(now + chrono::Duration::hours(4 * 24 + 14)),
                            now,
                            false,
                        ),
                    ],
                    error: None,
                    reset_credits: None,
                },
            ]
        };

        let linear_report = UsageReport {
            schema_version: SCHEMA_VERSION,
            generated_at: now,
            pacing_mode: Some(PacingMode::Linear),
            global_pacing: None,
            recommended: None,
            providers: make_providers(),
        };
        let linear_rec = recommend_providers(&linear_report, &RecommendOptions::default());
        assert_eq!(linear_rec.recommended, Some(ProviderId::Claude));
        let claude_entry = linear_rec
            .ranked
            .iter()
            .find(|r| r.provider == ProviderId::Claude)
            .unwrap();
        assert!(claude_entry.eligible);
        assert_eq!(claude_entry.remaining_5h_pct, Some(100.0));

        let mut smart_providers = make_providers();
        apply_smart_weekly_pacing(&mut smart_providers, &BTreeMap::new());
        let smart_report = UsageReport {
            schema_version: SCHEMA_VERSION,
            generated_at: now,
            pacing_mode: Some(PacingMode::Smart),
            global_pacing: None,
            recommended: None,
            providers: smart_providers,
        };
        let smart_rec = recommend_providers(&smart_report, &RecommendOptions::default());
        assert_eq!(smart_rec.recommended, Some(ProviderId::Claude));
    }
}
