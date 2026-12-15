use std::process::Command;

use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{app_config_dir, app_data_dir, config_file_path};
use agentpacer_core::store::StateStore;
use agentpacer_server::{ServerConfig, serve};

use super::configure_hidden_command;

/// Start the loopback HTTP/SSE server (`--no-tray`) or launch the native tray app.
pub fn run(port: u16, no_tray: bool) -> i32 {
    if !no_tray && let Ok(exe) = std::env::current_exe() {
        let tray_bin = exe.with_file_name(if cfg!(windows) {
            "agentpacer-tray.exe"
        } else {
            "agentpacer-tray"
        });
        if tray_bin.exists() {
            let mut cmd = Command::new(&tray_bin);
            configure_hidden_command(&mut cmd);
            cmd.arg("--port").arg(port.to_string());
            if cmd.spawn().is_ok() {
                println!("Launched AgentPacer tray on http://127.0.0.1:{port}");
                return 0;
            }
        }
    }

    let cfg_path = config_file_path(&app_config_dir());
    let cfg = AppConfig::load_or_init_detected(&cfg_path).unwrap_or_default();
    let mut srv_cfg = ServerConfig::from(&cfg);
    srv_cfg.port = port;
    srv_cfg.config_path = Some(cfg_path);

    let store = StateStore::new(app_data_dir());

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(err) => {
            eprintln!("Failed to initialize server runtime: {err}");
            return 1;
        }
    };

    println!(
        "AgentPacer loopback server listening on http://{}:{}",
        srv_cfg.host, srv_cfg.port
    );

    match rt.block_on(serve(srv_cfg, store, None, async {
        let _ = tokio::signal::ctrl_c().await;
    })) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("Server error: {err}");
            1
        }
    }
}
