use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{app_config_dir, app_data_dir, config_file_path};
use agentpacer_core::refresh::{RefreshManager, RefreshMode};
use agentpacer_core::schema::ProviderId;
use agentpacer_core::store::StateStore;

use super::status::print_table;

/// Trigger zero-token active refresh via official CLI adapters.
pub fn run(provider: Option<ProviderId>, force: bool, json: bool) -> i32 {
    let mode = if force {
        RefreshMode::Force
    } else {
        RefreshMode::Auto
    };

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

    let store = StateStore::new(app_data_dir());
    let cfg = AppConfig::load_from(&config_file_path(&app_config_dir())).unwrap_or_default();
    let enabled = cfg.effective_enabled_providers();
    let mgr = RefreshManager::from_config(store, &cfg);

    let targets = provider.map(|p| vec![p]);
    let report = match rt.block_on(mgr.refresh_with_pacing(
        targets,
        mode,
        &enabled,
        &cfg.provider_weights,
        cfg.pacing_mode,
    )) {
        Ok((report, _updated)) => report,
        Err(err) => {
            eprintln!("Refresh failed: {err}");
            return 1;
        }
    };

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
