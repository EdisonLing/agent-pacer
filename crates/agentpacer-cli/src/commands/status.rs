use agentpacer_core::config::AppConfig;
use agentpacer_core::pacing::PacingMode;
use agentpacer_core::paths::{app_config_dir, app_data_dir, codex_sessions_dir, config_file_path};
use agentpacer_core::providers::codex::read_latest_codex_rollout;
use agentpacer_core::refresh::{RefreshManager, RefreshMode};
use agentpacer_core::schema::{
    Freshness, ProviderId, ProviderReport, TelemetrySource, UsageReport,
};
use agentpacer_core::store::{StateStore, recommend_priority_provider};
use chrono::Utc;

/// Sync passive Codex rollout logs (or trigger active refresh if `--refresh`) and display usage.
pub fn run(json: bool, filter: Option<ProviderId>, refresh: bool) -> i32 {
    let store = StateStore::new(app_data_dir());
    let cfg = AppConfig::load_from(&config_file_path(&app_config_dir())).unwrap_or_default();
    let enabled = cfg.effective_enabled_providers();

    if refresh {
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                eprintln!("Failed to initialize async runtime: {err}");
                return 1;
            }
        };
        let mgr = RefreshManager::from_config(store, &cfg);
        let targets = filter.map(|p| vec![p]);
        return match rt.block_on(mgr.refresh_with_pacing(
            targets,
            RefreshMode::Auto,
            &enabled,
            &cfg.provider_weights,
            cfg.pacing_mode,
        )) {
            Ok((report, _)) => emit_report(&report, json),
            Err(err) => {
                eprintln!("Refresh failed: {err}");
                1
            }
        };
    }

    if matches!(filter, None | Some(ProviderId::Codex))
        && (filter.is_some() || enabled.contains(&ProviderId::Codex))
        && let Some(sessions_dir) = codex_sessions_dir()
        && let Ok(Some(snapshot)) = read_latest_codex_rollout(&sessions_dir)
    {
        let _ = store.merge_snapshot(snapshot);
    }

    let state = match store.load() {
        Ok(s) => s,
        Err(err) => {
            eprintln!("Failed to read state store: {err}");
            return 1;
        }
    };

    let report = state.to_usage_report_with_pacing(
        Utc::now(),
        filter,
        &enabled,
        &cfg.provider_weights,
        cfg.pacing_mode,
    );
    emit_report(&report, json)
}

fn emit_report(report: &UsageReport, json: bool) -> i32 {
    if json {
        match serde_json::to_string_pretty(report) {
            Ok(out) => {
                println!("{out}");
                0
            }
            Err(err) => {
                eprintln!("Failed to serialize report: {err}");
                1
            }
        }
    } else {
        print_table(report);
        0
    }
}

pub fn print_table(report: &UsageReport) {
    println!(
        "{:<10} {:<16} {:>8} {:<14} {:<13} {:<11}",
        "Provider", "Window", "Left", "Resets In", "Freshness", "Source"
    );
    println!("{}", "-".repeat(77));

    for provider in &report.providers {
        print_provider_rows(provider);
    }

    if let Some(gp) = &report.global_pacing {
        let sign = if gp.pace_delta_pct >= 0.0 { "+" } else { "" };
        let mode_tag = if report.pacing_mode == Some(PacingMode::Smart) {
            " [smart]"
        } else {
            ""
        };
        println!(
            "\nGlobal 7d pool{mode_tag}: {:.1}% left vs {:.1}% target ({}{:.1}% pace)",
            gp.actual_remaining_pct, gp.expected_remaining_pct, sign, gp.pace_delta_pct
        );
    }

    if report.providers.len() > 1
        && let Some(priority) = report
            .recommended
            .or_else(|| recommend_priority_provider(report))
    {
        println!("Suggested next: {priority} (highest weekly pace surplus with >5% left)");
    }

    let free_resets: Vec<String> = report
        .providers
        .iter()
        .filter_map(|p| {
            let rc = p.reset_credits.as_ref()?;
            if rc.available_count == 0 {
                return None;
            }
            let detail = match rc.expires_in_human.as_deref() {
                Some(human) => {
                    format!(
                        "{} ({}, expires in {})",
                        p.provider, rc.available_count, human
                    )
                }
                None => format!("{} ({}, no expiry)", p.provider, rc.available_count),
            };
            Some(detail)
        })
        .collect();
    if !free_resets.is_empty() {
        println!("Free resets available: {}", free_resets.join(", "));
    }
}

fn print_provider_rows(p: &ProviderReport) {
    let freshness = format_freshness(p.freshness);
    let source = p
        .source
        .map(|s| match s {
            TelemetrySource::Statusline => "statusline",
            TelemetrySource::SessionLog => "session_log",
            TelemetrySource::Rpc => "rpc",
            TelemetrySource::CliJson => "cli_json",
            TelemetrySource::CliPty => "cli_pty",
        })
        .unwrap_or("-");

    if p.windows.is_empty() {
        println!(
            "{:<10} {:<16} {:>8} {:<14} {:<13} {:<11}",
            p.provider.to_string(),
            "-",
            "-",
            "-",
            freshness,
            source
        );
        return;
    }

    for w in &p.windows {
        let win_label = match &w.model_group {
            Some(group) => format!("{group}/{}", w.name),
            None => w.name.clone(),
        };
        let resets_in = w.resets_in_human.as_deref().unwrap_or("-");
        println!(
            "{:<10} {:<16} {:>7.1}% {:<14} {:<13} {:<11}",
            p.provider.to_string(),
            win_label,
            w.remaining_pct,
            resets_in,
            freshness,
            source
        );
    }
}

fn format_freshness(freshness: Freshness) -> &'static str {
    match freshness {
        Freshness::Live => "live",
        Freshness::Recent => "recent",
        Freshness::Stale => "stale",
        Freshness::ResetPassed => "reset_passed",
        Freshness::Unavailable => "unavailable",
    }
}
