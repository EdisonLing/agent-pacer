use agentpacer_core::paths::{app_data_dir, codex_sessions_dir};
use agentpacer_core::providers::codex::read_latest_codex_rollout;
use agentpacer_core::schema::{Freshness, ProviderId, ProviderReport, UsageReport};
use agentpacer_core::store::StateStore;
use chrono::Utc;

/// Sync passive Codex rollout logs and display normalized usage (`--json` or human table).
pub fn run(json: bool, filter: Option<ProviderId>, refresh: bool) -> i32 {
    if refresh {
        eprintln!(
            "Note: `--refresh` active refresh will be wired in Phase 2; showing cached/passive data."
        );
    }

    let store = StateStore::new(app_data_dir());

    if matches!(filter, None | Some(ProviderId::Codex))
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

    let report = state.to_usage_report(Utc::now(), filter);
    if json {
        match serde_json::to_string_pretty(&report) {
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
        print_table(&report);
        0
    }
}

pub fn print_table(report: &UsageReport) {
    println!(
        "{:<10} {:<16} {:>7} {:>7} {:<14} {:<13} {:<11}",
        "Provider", "Window", "Used", "Left", "Resets In", "Freshness", "Source"
    );
    println!("{}", "-".repeat(84));

    for provider in &report.providers {
        print_provider_rows(provider);
    }
}

fn print_provider_rows(p: &ProviderReport) {
    let freshness = format_freshness(p.freshness);
    let source = p
        .source
        .map(|s| match s {
            agentpacer_core::schema::TelemetrySource::Statusline => "statusline",
            agentpacer_core::schema::TelemetrySource::SessionLog => "session_log",
            agentpacer_core::schema::TelemetrySource::Rpc => "rpc",
            agentpacer_core::schema::TelemetrySource::CliJson => "cli_json",
            agentpacer_core::schema::TelemetrySource::CliPty => "cli_pty",
        })
        .unwrap_or("-");

    if p.windows.is_empty() {
        println!(
            "{:<10} {:<16} {:>7} {:>7} {:<14} {:<13} {:<11}",
            p.provider.to_string(),
            "-",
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
            "{:<10} {:<16} {:>6.1}% {:>6.1}% {:<14} {:<13} {:<11}",
            p.provider.to_string(),
            win_label,
            w.used_pct,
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
