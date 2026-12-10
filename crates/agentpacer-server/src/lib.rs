//! Loopback HTTP/SSE server configuration and refresh guardrails for AgentPacer.

pub use agentpacer_core::schema::{ProviderId, UsageReport};

/// Default loopback bind host (never `0.0.0.0` by default).
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Default loopback TCP port.
pub const DEFAULT_PORT: u16 = 47821;

/// Default per-provider cooldown in seconds for automatic/default refreshes.
pub const DEFAULT_COOLDOWN_SECONDS: u64 = 30;

/// Hard minimum safety floor in seconds between forced refreshes per provider.
pub const HARD_REFRESH_FLOOR_SECONDS: u64 = 10;

/// Configuration for the local loopback HTTP/SSE server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub cooldown_seconds: u64,
    pub hard_floor_seconds: u64,
    pub allowed_origins: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
            cooldown_seconds: DEFAULT_COOLDOWN_SECONDS,
            hard_floor_seconds: HARD_REFRESH_FLOOR_SECONDS,
            allowed_origins: Vec::new(),
        }
    }
}
