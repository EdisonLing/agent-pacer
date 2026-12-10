//! Native frameless tray popover shell (Tauri 2 integration scheduled for Phase 3).

use agentpacer_server::ServerConfig;

fn main() {
    let config = ServerConfig::default();
    eprintln!(
        "agentpacer-tray (target loopback http://{}:{}) is a Phase 0 stub; Tauri 2 tray shell is scheduled for Phase 3.",
        config.host, config.port
    );
}
