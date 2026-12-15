use agentpacer_core::config::AppConfig;
use agentpacer_core::pacing::{PacingMode, RecommendOptions, recommend_providers};
use agentpacer_core::paths::{app_config_dir, app_data_dir, codex_sessions_dir, config_file_path};
use agentpacer_core::providers::codex::read_latest_codex_rollout;
use agentpacer_core::refresh::{RefreshManager, RefreshMode};
use agentpacer_core::schema::ProviderId;
use agentpacer_core::store::StateStore;
use chrono::Utc;

pub struct RecommendArgs {
    pub json: bool,
    pub live: bool,
    pub providers: Vec<ProviderId>,
    pub min_5h_pct: Option<f64>,
    pub min_7d_pct: Option<f64>,
    pub min_weekly_pace_ratio: Option<f64>,
    pub max_stale_seconds: Option<i64>,
}

/// Rank enabled providers by weekly pacing surplus and return the recommended provider.
pub fn run(args: RecommendArgs) -> i32 {
    let store = StateStore::new(app_data_dir());
    let cfg = AppConfig::load_from(&config_file_path(&app_config_dir())).unwrap_or_default();
    let enabled = cfg.effective_enabled_providers();

    let report = if args.live {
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
        let targets = if args.providers.is_empty() {
            None
        } else {
            Some(args.providers.clone())
        };
        match rt.block_on(mgr.refresh_with_pacing(
            targets,
            RefreshMode::Auto,
            &enabled,
            &cfg.provider_weights,
            cfg.pacing_mode,
        )) {
            Ok((r, _)) => r,
            Err(err) => {
                eprintln!("Refresh failed: {err}");
                return 1;
            }
        }
    } else {
        if enabled.contains(&ProviderId::Codex)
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
        state.to_usage_report_with_pacing(
            Utc::now(),
            None,
            &enabled,
            &cfg.provider_weights,
            cfg.pacing_mode,
        )
    };

    let mut opts = RecommendOptions {
        allowed_providers: if args.providers.is_empty() {
            Some(enabled)
        } else {
            Some(args.providers)
        },
        weights: cfg.provider_weights,
        min_weekly_pace_ratio: args.min_weekly_pace_ratio,
        max_stale_seconds: args.max_stale_seconds,
        ..RecommendOptions::default()
    };
    if let Some(v) = args.min_5h_pct {
        opts.min_5h_pct = v;
    }
    if let Some(v) = args.min_7d_pct {
        opts.min_7d_pct = v;
    }

    let rec = recommend_providers(&report, &opts);

    if args.json {
        match serde_json::to_string_pretty(&rec) {
            Ok(s) => {
                println!("{s}");
                0
            }
            Err(err) => {
                eprintln!("Failed to serialize recommendation: {err}");
                1
            }
        }
    } else {
        match rec.recommended {
            Some(p) => println!("Recommended: {p} ({})", rec.reason),
            None => println!("Recommended: none ({})", rec.reason),
        }
        if let Some(gp) = &rec.global_pacing {
            let sign = if gp.pace_delta_pct >= 0.0 { "+" } else { "" };
            let mode_tag = if rec.pacing_mode == Some(PacingMode::Smart) {
                " [smart]"
            } else {
                ""
            };
            println!(
                "Global 7d pool{mode_tag}: {:.1}% left vs {:.1}% target ({}{:.1}% pace, {} providers)",
                gp.actual_remaining_pct,
                gp.expected_remaining_pct,
                sign,
                gp.pace_delta_pct,
                gp.providers_counted
            );
        }
        println!();
        for r in &rec.ranked {
            println!(
                "  - {:<8} eligible={:<5} score={:<5.2} ({})",
                r.provider.to_string(),
                r.eligible,
                r.score,
                r.reason
            );
        }
        0
    }
}
