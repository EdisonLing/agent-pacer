//! Loopback HTTP/SSE service, DNS-rebinding protection, and refresh guardrails.

pub mod watchers;

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use agentpacer_core::config::AppConfig;
use agentpacer_core::error::CoreError;
use agentpacer_core::pacing::{PacingMode, RecommendOptions, recommend_providers};
use agentpacer_core::paths::codex_sessions_dir;
use agentpacer_core::providers::codex::read_latest_codex_rollout;
use agentpacer_core::refresh::{ProviderRunner, RefreshManager, RefreshMode};
pub use agentpacer_core::schema::{ProviderId, UsageReport};
use agentpacer_core::store::{ALL_PROVIDERS, StateStore};
use axum::body::Bytes;
use axum::extract::{Query, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, HOST,
    ORIGIN, RETRY_AFTER, VARY,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;

/// Default loopback bind host (never `0.0.0.0` by default).
pub const DEFAULT_HOST: &str = "127.0.0.1";

/// Default loopback TCP port.
pub const DEFAULT_PORT: u16 = 47821;

/// Default per-provider cooldown in seconds for automatic/default refreshes.
pub const DEFAULT_COOLDOWN_SECONDS: u64 = 30;

/// Hard minimum safety floor in seconds between forced refreshes per provider.
pub const HARD_REFRESH_FLOOR_SECONDS: u64 = 10;

/// Configuration for the local loopback HTTP/SSE server.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub cooldown_seconds: u64,
    pub hard_floor_seconds: u64,
    pub allowed_origins: Vec<String>,
    pub enabled_providers: Vec<ProviderId>,
    pub provider_weights: BTreeMap<ProviderId, f64>,
    pub pacing_mode: PacingMode,
    pub agy_ide_watcher_enabled: bool,
    pub config_path: Option<PathBuf>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            host: DEFAULT_HOST.to_string(),
            port: DEFAULT_PORT,
            cooldown_seconds: DEFAULT_COOLDOWN_SECONDS,
            hard_floor_seconds: HARD_REFRESH_FLOOR_SECONDS,
            allowed_origins: Vec::new(),
            enabled_providers: ALL_PROVIDERS.to_vec(),
            provider_weights: BTreeMap::new(),
            pacing_mode: PacingMode::Linear,
            agy_ide_watcher_enabled: true,
            config_path: None,
        }
    }
}

impl From<&AppConfig> for ServerConfig {
    fn from(cfg: &AppConfig) -> Self {
        Self {
            host: cfg.host.clone(),
            port: cfg.port,
            cooldown_seconds: cfg.cooldown_seconds,
            hard_floor_seconds: cfg.hard_floor_seconds,
            allowed_origins: cfg.allowed_origins.clone(),
            enabled_providers: cfg.effective_enabled_providers(),
            provider_weights: cfg.provider_weights.clone(),
            pacing_mode: cfg.pacing_mode,
            agy_ide_watcher_enabled: cfg.agy_ide_watcher_enabled,
            config_path: None,
        }
    }
}

/// Shared application state for HTTP and SSE handlers.
#[derive(Clone)]
pub struct AppState {
    pub store: StateStore,
    pub refresh: RefreshManager,
    pub config: Arc<ServerConfig>,
    pub started_at: Instant,
    pub events_tx: broadcast::Sender<UsageReport>,
}

impl AppState {
    pub fn new(
        store: StateStore,
        config: ServerConfig,
        custom_runner: Option<Arc<dyn ProviderRunner>>,
    ) -> Self {
        let app_cfg = AppConfig {
            host: config.host.clone(),
            port: config.port,
            cooldown_seconds: config.cooldown_seconds,
            hard_floor_seconds: config.hard_floor_seconds,
            allowed_origins: config.allowed_origins.clone(),
            ..AppConfig::default()
        };

        let refresh = match custom_runner {
            Some(runner) => RefreshManager::with_runner(
                store.clone(),
                runner,
                std::time::Duration::from_secs(config.cooldown_seconds),
                std::time::Duration::from_secs(config.hard_floor_seconds),
            ),
            None => RefreshManager::from_config(store.clone(), &app_cfg),
        };

        let (events_tx, _) = broadcast::channel(64);
        Self {
            store,
            refresh,
            config: Arc::new(config),
            started_at: Instant::now(),
            events_tx,
        }
    }

    pub fn active_report_options(
        &self,
    ) -> (Vec<ProviderId>, BTreeMap<ProviderId, f64>, PacingMode) {
        if let Some(ref cfg_path) = self.config.config_path
            && let Ok(cfg) = AppConfig::load_from(cfg_path)
        {
            return (
                cfg.effective_enabled_providers(),
                cfg.provider_weights,
                cfg.pacing_mode,
            );
        }
        let enabled = if self.config.enabled_providers.is_empty() {
            ALL_PROVIDERS.to_vec()
        } else {
            self.config.enabled_providers.clone()
        };
        (
            enabled,
            self.config.provider_weights.clone(),
            self.config.pacing_mode,
        )
    }

    pub fn active_enabled_and_weights(&self) -> (Vec<ProviderId>, BTreeMap<ProviderId, f64>) {
        let (enabled, weights, _) = self.active_report_options();
        (enabled, weights)
    }

    pub fn is_agy_ide_watcher_enabled(&self) -> bool {
        if let Some(ref cfg_path) = self.config.config_path
            && let Ok(cfg) = AppConfig::load_from(cfg_path)
        {
            return cfg.agy_ide_watcher_enabled;
        }
        self.config.agy_ide_watcher_enabled
    }

    pub fn broadcast_current(&self) {
        let (enabled, weights, pacing_mode) = self.active_report_options();
        if let Ok(state) = self.store.load() {
            let _ = self.events_tx.send(state.to_usage_report_with_pacing(
                Utc::now(),
                None,
                &enabled,
                &weights,
                pacing_mode,
            ));
        }
    }
}

/// Build the Axum router with `Host`-header DNS-rebinding guard and restrictive CORS.
pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/v1/health", get(handle_health))
        .route("/v1/usage", get(handle_usage))
        .route("/v1/recommend", get(handle_recommend))
        .route("/v1/refresh", post(handle_refresh))
        .route("/v1/events", get(handle_events))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            security_middleware,
        ))
        .with_state(state)
}

/// Bind the loopback TCP listener, start passive watchers, and serve `/v1` HTTP/SSE until `shutdown`.
pub async fn serve<F>(
    config: ServerConfig,
    store: StateStore,
    custom_runner: Option<Arc<dyn ProviderRunner>>,
    shutdown: F,
) -> Result<(), std::io::Error>
where
    F: Future<Output = ()> + Send + 'static,
{
    let bind_addr: SocketAddr = format!("{}:{}", config.host, config.port)
        .parse()
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;

    let listener = TcpListener::bind(bind_addr).await?;
    let actual_port = listener.local_addr()?.port();
    let mut resolved_cfg = config;
    resolved_cfg.port = actual_port;

    let state = AppState::new(store.clone(), resolved_cfg, custom_runner);
    let _watcher_guard = watchers::spawn_watchers(store, state.clone());
    let router = build_router(state);

    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown)
        .await
}

async fn security_middleware(State(state): State<AppState>, req: Request, next: Next) -> Response {
    let port = state.config.port;
    let host_ok = req
        .headers()
        .get(HOST)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|h| is_allowed_host(h, port));

    if !host_ok {
        return (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({ "error": "forbidden_host" })),
        )
            .into_response();
    }

    let allowed_origin = req
        .headers()
        .get(ORIGIN)
        .and_then(|v| v.to_str().ok())
        .filter(|o| is_allowed_origin(o, &state.config))
        .and_then(|o| HeaderValue::from_str(o).ok());

    if req.method() == Method::OPTIONS {
        let mut resp = StatusCode::NO_CONTENT.into_response();
        apply_cors_headers(resp.headers_mut(), allowed_origin.as_ref());
        return resp;
    }

    let mut resp = next.run(req).await;
    apply_cors_headers(resp.headers_mut(), allowed_origin.as_ref());
    resp
}

fn is_allowed_host(host: &str, port: u16) -> bool {
    let trimmed = host.trim();
    trimmed.eq_ignore_ascii_case("127.0.0.1")
        || trimmed.eq_ignore_ascii_case("localhost")
        || trimmed.eq_ignore_ascii_case(&format!("127.0.0.1:{port}"))
        || trimmed.eq_ignore_ascii_case(&format!("localhost:{port}"))
}

fn is_allowed_origin(origin: &str, cfg: &ServerConfig) -> bool {
    let trimmed = origin.trim();
    if trimmed == "http://tauri.localhost"
        || trimmed == "https://tauri.localhost"
        || trimmed == "tauri://localhost"
        || trimmed == format!("http://127.0.0.1:{}", cfg.port)
        || trimmed == format!("http://localhost:{}", cfg.port)
    {
        return true;
    }
    cfg.allowed_origins.iter().any(|o| o.trim() == trimmed)
}

fn apply_cors_headers(headers: &mut HeaderMap, allowed_origin: Option<&HeaderValue>) {
    headers.insert(VARY, HeaderValue::from_static("Origin"));
    if let Some(origin) = allowed_origin {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin.clone());
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type"),
        );
    }
}

#[derive(Debug, Serialize)]
struct HealthResponse {
    status: &'static str,
    version: &'static str,
    uptime_seconds: u64,
    providers: Vec<ProviderId>,
}

async fn handle_health(State(state): State<AppState>) -> Json<HealthResponse> {
    let (enabled, _) = state.active_enabled_and_weights();
    Json(HealthResponse {
        status: "ok",
        version: env!("CARGO_PKG_VERSION"),
        uptime_seconds: state.started_at.elapsed().as_secs(),
        providers: enabled,
    })
}

#[derive(Debug, Deserialize)]
struct UsageQuery {
    #[serde(default)]
    cached: bool,
    provider: Option<String>,
    pacing: Option<String>,
}

async fn handle_usage(State(state): State<AppState>, Query(query): Query<UsageQuery>) -> Response {
    let filter = match parse_provider_filter(query.provider.as_deref()) {
        Ok(f) => f,
        Err(err_resp) => return *err_resp,
    };

    let (enabled, weights, default_pacing) = state.active_report_options();
    let pacing_mode = match parse_pacing_mode(query.pacing.as_deref(), default_pacing) {
        Ok(m) => m,
        Err(err_resp) => return *err_resp,
    };

    if query.cached {
        if matches!(filter, None | Some(ProviderId::Codex))
            && (filter.is_some() || enabled.contains(&ProviderId::Codex))
            && let Some(sessions_dir) = codex_sessions_dir()
            && let Ok(Ok(Some(snap))) =
                tokio::task::spawn_blocking(move || read_latest_codex_rollout(&sessions_dir)).await
        {
            let _ = state.store.merge_snapshot(snap);
        }

        return match state.store.load() {
            Ok(stored) => Json(stored.to_usage_report_with_pacing(
                Utc::now(),
                filter,
                &enabled,
                &weights,
                pacing_mode,
            ))
            .into_response(),
            Err(err) => (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({ "error": err.to_string() })),
            )
                .into_response(),
        };
    }

    let targets = filter.map(|p| vec![p]);
    match state
        .refresh
        .refresh_with_pacing(targets, RefreshMode::Auto, &enabled, &weights, pacing_mode)
        .await
    {
        Ok((report, updated)) => {
            if !updated.is_empty() {
                state.broadcast_current();
            }
            Json(report).into_response()
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Debug, Deserialize)]
struct RecommendQuery {
    cached: Option<bool>,
    providers: Option<String>,
    pacing: Option<String>,
    min_5h_pct: Option<f64>,
    min_7d_pct: Option<f64>,
    min_weekly_pace_ratio: Option<f64>,
    max_stale_seconds: Option<i64>,
}

async fn handle_recommend(
    State(state): State<AppState>,
    Query(query): Query<RecommendQuery>,
) -> Response {
    let (enabled, weights, default_pacing) = state.active_report_options();
    let pacing_mode = match parse_pacing_mode(query.pacing.as_deref(), default_pacing) {
        Ok(m) => m,
        Err(err_resp) => return *err_resp,
    };

    let requested_providers = match parse_provider_list(query.providers.as_deref()) {
        Ok(list) => list,
        Err(err_resp) => return *err_resp,
    };

    let cached = query.cached.unwrap_or(true);
    let report = if cached {
        if enabled.contains(&ProviderId::Codex)
            && let Some(sessions_dir) = codex_sessions_dir()
            && let Ok(Ok(Some(snap))) =
                tokio::task::spawn_blocking(move || read_latest_codex_rollout(&sessions_dir)).await
        {
            let _ = state.store.merge_snapshot(snap);
        }
        match state.store.load() {
            Ok(stored) => stored.to_usage_report_with_pacing(
                Utc::now(),
                None,
                &enabled,
                &weights,
                pacing_mode,
            ),
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": err.to_string() })),
                )
                    .into_response();
            }
        }
    } else {
        let targets = requested_providers.clone();
        match state
            .refresh
            .refresh_with_pacing(targets, RefreshMode::Auto, &enabled, &weights, pacing_mode)
            .await
        {
            Ok((report, updated)) => {
                if !updated.is_empty() {
                    state.broadcast_current();
                }
                report
            }
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(serde_json::json!({ "error": err.to_string() })),
                )
                    .into_response();
            }
        }
    };

    let mut opts = RecommendOptions {
        allowed_providers: requested_providers.or(Some(enabled)),
        weights,
        ..RecommendOptions::default()
    };
    if let Some(v) = query.min_5h_pct {
        opts.min_5h_pct = v;
    }
    if let Some(v) = query.min_7d_pct {
        opts.min_7d_pct = v;
    }
    opts.min_weekly_pace_ratio = query.min_weekly_pace_ratio;
    opts.max_stale_seconds = query.max_stale_seconds;

    Json(recommend_providers(&report, &opts)).into_response()
}

#[derive(Debug, Deserialize)]
struct RefreshQuery {
    #[serde(default)]
    force: bool,
    #[serde(rename = "async", default)]
    async_mode: bool,
}

#[derive(Debug, Deserialize, Default)]
struct RefreshBody {
    providers: Option<Vec<ProviderId>>,
}

async fn handle_refresh(
    State(state): State<AppState>,
    Query(query): Query<RefreshQuery>,
    body: Bytes,
) -> Response {
    let parsed_body: RefreshBody = if body.iter().all(|b| b.is_ascii_whitespace()) {
        RefreshBody::default()
    } else {
        match serde_json::from_slice(&body) {
            Ok(b) => b,
            Err(err) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("invalid request body: {err}") })),
                )
                    .into_response();
            }
        }
    };

    let (enabled, weights, pacing_mode) = state.active_report_options();

    if query.async_mode && !query.force {
        let providers = parsed_body.providers;
        tokio::spawn(async move {
            let (cur_enabled, cur_weights, cur_pacing) = state.active_report_options();
            if let Ok((_, updated)) = state
                .refresh
                .refresh_with_pacing(
                    providers,
                    RefreshMode::Auto,
                    &cur_enabled,
                    &cur_weights,
                    cur_pacing,
                )
                .await
                && !updated.is_empty()
            {
                state.broadcast_current();
            }
        });
        return (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "status": "accepted" })),
        )
            .into_response();
    }

    let mode = if query.force {
        RefreshMode::Force
    } else {
        RefreshMode::Auto
    };

    match state
        .refresh
        .refresh_with_pacing(parsed_body.providers, mode, &enabled, &weights, pacing_mode)
        .await
    {
        Ok((report, updated)) => {
            if !updated.is_empty() {
                state.broadcast_current();
            }
            Json(report).into_response()
        }
        Err(CoreError::RateLimited {
            retry_after_seconds,
        }) => {
            let mut resp = (
                StatusCode::TOO_MANY_REQUESTS,
                Json(serde_json::json!({
                    "error": "rate_limited",
                    "retry_after_seconds": retry_after_seconds,
                })),
            )
                .into_response();
            if let Ok(val) = HeaderValue::from_str(&retry_after_seconds.to_string()) {
                resp.headers_mut().insert(RETRY_AFTER, val);
            }
            resp
        }
        Err(err) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(serde_json::json!({ "error": err.to_string() })),
        )
            .into_response(),
    }
}

async fn handle_events(
    State(state): State<AppState>,
) -> Sse<impl tokio_stream::Stream<Item = Result<Event, Infallible>>> {
    let rx = state.events_tx.subscribe();
    let stream = BroadcastStream::new(rx).filter_map(|item| match item {
        Ok(report) => Event::default()
            .event("usage")
            .json_data(&report)
            .ok()
            .map(Ok),
        Err(_) => None,
    });

    Sse::new(stream).keep_alive(KeepAlive::default())
}

fn parse_provider_filter(raw: Option<&str>) -> Result<Option<ProviderId>, Box<Response>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    ProviderId::from_str_id(s).map(Some).ok_or_else(|| {
        Box::new(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("unknown provider '{s}'") })),
            )
                .into_response(),
        )
    })
}

fn parse_pacing_mode(
    raw: Option<&str>,
    default_mode: PacingMode,
) -> Result<PacingMode, Box<Response>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(default_mode);
    };
    PacingMode::from_str_id(s).ok_or_else(|| {
        Box::new(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({ "error": format!("unknown pacing mode '{s}'") })),
            )
                .into_response(),
        )
    })
}

fn parse_provider_list(raw: Option<&str>) -> Result<Option<Vec<ProviderId>>, Box<Response>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for part in s.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let id = ProviderId::from_str_id(part).ok_or_else(|| {
            Box::new(
                (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({ "error": format!("unknown provider '{part}'") })),
                )
                    .into_response(),
            )
        })?;
        if !out.contains(&id) {
            out.push(id);
        }
    }
    Ok(if out.is_empty() { None } else { Some(out) })
}
