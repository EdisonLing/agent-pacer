use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use agentpacer_core::refresh::{ProviderRunner, RunnerFuture};
use agentpacer_core::schema::{ProviderId, TelemetrySource};
use agentpacer_core::store::{MergeMode, ProviderSnapshot, StateStore, StoredWindow};
use agentpacer_server::{ServerConfig, serve};
use chrono::Utc;
use tempfile::tempdir;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;

struct MockRunner {
    calls: Arc<AtomicUsize>,
}

impl ProviderRunner for MockRunner {
    fn refresh(&self, provider: ProviderId) -> RunnerFuture {
        let calls = Arc::clone(&self.calls);
        Box::pin(async move {
            calls.fetch_add(1, Ordering::SeqCst);
            Ok(ProviderSnapshot {
                provider,
                source: TelemetrySource::CliJson,
                observed_at: Utc::now(),
                merge_mode: MergeMode::ReplaceWindows,
                reset_credits: None,
                windows: vec![StoredWindow {
                    name: "5h".to_string(),
                    model_group: None,
                    window_minutes: Some(300),
                    used_pct: 42.0,
                    resets_at: Some(Utc::now() + chrono::Duration::hours(3)),
                }],
            })
        })
    }
}

async fn spawn_test_server(
    allowed_origins: Vec<String>,
) -> (
    u16,
    Arc<AtomicUsize>,
    oneshot::Sender<()>,
    tempfile::TempDir,
) {
    spawn_test_server_with_enabled(allowed_origins, None).await
}

async fn spawn_test_server_with_enabled(
    allowed_origins: Vec<String>,
    enabled_providers: Option<Vec<ProviderId>>,
) -> (
    u16,
    Arc<AtomicUsize>,
    oneshot::Sender<()>,
    tempfile::TempDir,
) {
    let dir = tempdir().unwrap();
    let store = StateStore::new(dir.path().to_path_buf());
    let calls = Arc::new(AtomicUsize::new(0));
    let runner: Arc<dyn ProviderRunner> = Arc::new(MockRunner {
        calls: Arc::clone(&calls),
    });

    // Reserve an ephemeral loopback port, then hand it to serve().
    let probe = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);

    let cfg = ServerConfig {
        host: "127.0.0.1".to_string(),
        port,
        cooldown_seconds: 30,
        hard_floor_seconds: 10,
        allowed_origins,
        enabled_providers: enabled_providers
            .unwrap_or_else(|| vec![ProviderId::Claude, ProviderId::Codex, ProviderId::Agy]),
        ..ServerConfig::default()
    };

    let (tx, rx) = oneshot::channel::<()>();
    tokio::spawn(async move {
        let _ = serve(cfg, store, Some(runner), async {
            let _ = rx.await;
        })
        .await;
    });

    // Wait briefly until server accepts connections.
    for _ in 0..30 {
        if TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    (port, calls, tx, dir)
}

async fn send_raw_http(port: u16, raw_req: &str) -> (u16, String, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    stream.write_all(raw_req.as_bytes()).await.unwrap();
    stream.flush().await.unwrap();

    let mut resp = String::new();
    tokio::time::timeout(Duration::from_secs(3), stream.read_to_string(&mut resp))
        .await
        .expect("timed out reading HTTP response")
        .unwrap();

    let (head, body) = resp.split_once("\r\n\r\n").unwrap_or((&resp, ""));
    let status_line = head.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);

    (status_code, head.to_string(), body.to_string())
}

#[tokio::test]
async fn rejects_disallowed_host_and_enforces_cors() {
    let (port, _calls, shutdown, _dir) =
        spawn_test_server(vec!["http://localhost:5173".to_string()]).await;

    // 1. Bad Host header -> 403 Forbidden
    let (code, _, _) = send_raw_http(
        port,
        "GET /v1/health HTTP/1.1\r\nHost: evil.example:47821\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(code, 403);

    // 2. Allowed origin (Tauri) -> echoes origin
    let (code, headers, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://tauri.localhost\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 200);
    assert!(headers.contains("access-control-allow-origin: http://tauri.localhost"));

    // 3. Configured allowed_origins -> allowed on OPTIONS preflight
    let (code, headers, _) = send_raw_http(
        port,
        &format!(
            "OPTIONS /v1/usage HTTP/1.1\r\nHost: localhost:{port}\r\nOrigin: http://localhost:5173\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 204);
    assert!(headers.contains("access-control-allow-origin: http://localhost:5173"));

    // 4. Unlisted origin -> no Access-Control-Allow-Origin header
    let (code, headers, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nOrigin: http://untrusted.example\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 200);
    assert!(
        !headers
            .to_ascii_lowercase()
            .contains("access-control-allow-origin")
    );

    let _ = shutdown.send(());
}

#[tokio::test]
async fn cached_usage_skips_runner_and_force_refresh_enforces_hard_floor() {
    let (port, calls, shutdown, _dir) = spawn_test_server(vec![]).await;

    // Cached usage does not invoke runner.
    let (code, _, body) = send_raw_http(
        port,
        &format!(
            "GET /v1/usage?cached=true HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["schema_version"], 1);

    // Live GET /v1/usage?provider=agy invokes runner once.
    let (code, _, body) = send_raw_http(
        port,
        &format!(
            "GET /v1/usage?provider=agy HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 200);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let parsed: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(parsed["providers"][0]["provider"], "agy");
    assert!(parsed["providers"][0]["windows"][0]["resets_in_human"].is_string());

    // Immediate POST /v1/refresh?force=true hits 10s hard floor -> 429.
    let payload = r#"{"providers":["agy"]}"#;
    let (code, headers, body) = send_raw_http(
        port,
        &format!(
            "POST /v1/refresh?force=true HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        ),
    )
    .await;
    assert_eq!(code, 429);
    assert!(headers.to_ascii_lowercase().contains("retry-after:"));
    assert!(body.contains("rate_limited"));

    let _ = shutdown.send(());
}

#[tokio::test]
async fn sse_events_stream_delivers_live_usage_updates() {
    let (port, _calls, shutdown, _dir) = spawn_test_server(vec![]).await;

    let mut sse_stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let sse_req = format!("GET /v1/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    sse_stream.write_all(sse_req.as_bytes()).await.unwrap();

    let mut reader = BufReader::new(sse_stream);
    // Read HTTP response headers
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
    }

    // Trigger a live refresh so an SSE event is emitted.
    let (code, _, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/usage?provider=claude HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 200);

    let mut collected = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(3), async {
        for _ in 0..10 {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            collected.push_str(&line);
            if collected.contains("event: usage") && collected.contains("data:") {
                break;
            }
        }
    })
    .await;
    assert!(read_res.is_ok(), "timed out waiting for SSE usage event");
    assert!(collected.contains("event: usage"));
    assert!(collected.contains("\"schema_version\":1"));

    let _ = shutdown.send(());
}

#[tokio::test]
async fn async_refresh_returns_202_and_triggers_background_update() {
    let (port, calls, shutdown, _dir) = spawn_test_server(vec![]).await;

    let mut sse_stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let sse_req = format!("GET /v1/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n");
    sse_stream.write_all(sse_req.as_bytes()).await.unwrap();

    let mut reader = BufReader::new(sse_stream);
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" || line.is_empty() {
            break;
        }
    }

    let payload = r#"{"providers":["agy"]}"#;
    let (code, _, body) = send_raw_http(
        port,
        &format!(
            "POST /v1/refresh?async=true HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        ),
    )
    .await;
    assert_eq!(code, 202);
    assert!(body.contains("\"accepted\""));

    let mut collected = String::new();
    let read_res = tokio::time::timeout(Duration::from_secs(3), async {
        for _ in 0..10 {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            collected.push_str(&line);
            if collected.contains("event: usage") && collected.contains("\"agy\"") {
                break;
            }
        }
    })
    .await;
    assert!(
        read_res.is_ok(),
        "timed out waiting for async refresh SSE event"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    let _ = shutdown.send(());
}

#[tokio::test]
async fn recommend_endpoint_and_enabled_providers_filter_work() {
    let (port, _calls, shutdown, dir) =
        spawn_test_server_with_enabled(vec![], Some(vec![ProviderId::Claude, ProviderId::Agy]))
            .await;

    let store = StateStore::new(dir.path().to_path_buf());
    let now = Utc::now();
    store
        .merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Claude,
            source: TelemetrySource::Statusline,
            observed_at: now,
            merge_mode: MergeMode::ReplaceWindows,
            reset_credits: None,
            windows: vec![
                StoredWindow {
                    name: "5h".to_string(),
                    model_group: None,
                    window_minutes: Some(300),
                    used_pct: 20.0,
                    resets_at: Some(now + chrono::Duration::hours(3)),
                },
                StoredWindow {
                    name: "7d".to_string(),
                    model_group: None,
                    window_minutes: Some(10_080),
                    used_pct: 30.0,
                    resets_at: Some(now + chrono::Duration::days(2)),
                },
            ],
        })
        .unwrap();
    store
        .merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Agy,
            source: TelemetrySource::CliJson,
            observed_at: now,
            merge_mode: MergeMode::ReplaceWindows,
            reset_credits: None,
            windows: vec![
                StoredWindow {
                    name: "5h".to_string(),
                    model_group: Some("gemini".to_string()),
                    window_minutes: Some(300),
                    used_pct: 85.0,
                    resets_at: Some(now + chrono::Duration::hours(2)),
                },
                StoredWindow {
                    name: "7d".to_string(),
                    model_group: Some("gemini".to_string()),
                    window_minutes: Some(10_080),
                    used_pct: 10.0,
                    resets_at: Some(now + chrono::Duration::days(2)),
                },
            ],
        })
        .unwrap();

    // Health reports only enabled providers.
    let (code, _, body) = send_raw_http(
        port,
        &format!("GET /v1/health HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
    )
    .await;
    assert_eq!(code, 200);
    let health: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(health["providers"], serde_json::json!(["claude", "agy"]));

    // Usage includes global_pacing and omits disabled codex.
    let (code, _, body) = send_raw_http(
        port,
        &format!(
            "GET /v1/usage?cached=true HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 200);
    let usage: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(usage["providers"].as_array().unwrap().len(), 2);
    assert!(usage["global_pacing"]["providers_counted"].as_u64() == Some(2));

    // /v1/recommend?min_5h_pct=20 picks claude cleanly (agy 5h is 15% < 20%).
    let (code, _, body) = send_raw_http(
        port,
        &format!(
            "GET /v1/recommend?cached=true&min_5h_pct=20 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code, 200);
    let rec: serde_json::Value = serde_json::from_str(&body).unwrap();
    assert_eq!(rec["recommended"], "claude");

    let _ = shutdown.send(());
}

#[tokio::test]
async fn pacing_query_param_switches_linear_vs_smart_and_conserves_global_pool() {
    let (port, _calls, shutdown, dir) = spawn_test_server_with_enabled(
        vec![],
        Some(vec![ProviderId::Claude, ProviderId::Codex, ProviderId::Agy]),
    )
    .await;

    let store = StateStore::new(dir.path().to_path_buf());
    let now = Utc::now();
    // Staggered weekly resets: Agy 1d left, Claude 4d left, Codex 6.5d left.
    store
        .merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Agy,
            source: TelemetrySource::CliJson,
            observed_at: now,
            merge_mode: MergeMode::ReplaceWindows,
            reset_credits: None,
            windows: vec![
                StoredWindow {
                    name: "5h".to_string(),
                    model_group: Some("gemini".to_string()),
                    window_minutes: Some(300),
                    used_pct: 20.0,
                    resets_at: Some(now + chrono::Duration::hours(3)),
                },
                StoredWindow {
                    name: "7d".to_string(),
                    model_group: Some("gemini".to_string()),
                    window_minutes: Some(10_080),
                    used_pct: 55.0,
                    resets_at: Some(now + chrono::Duration::days(1)),
                },
            ],
        })
        .unwrap();
    store
        .merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Claude,
            source: TelemetrySource::Statusline,
            observed_at: now,
            merge_mode: MergeMode::ReplaceWindows,
            reset_credits: None,
            windows: vec![
                StoredWindow {
                    name: "5h".to_string(),
                    model_group: None,
                    window_minutes: Some(300),
                    used_pct: 20.0,
                    resets_at: Some(now + chrono::Duration::hours(3)),
                },
                StoredWindow {
                    name: "7d".to_string(),
                    model_group: None,
                    window_minutes: Some(10_080),
                    used_pct: 40.0,
                    resets_at: Some(now + chrono::Duration::days(4)),
                },
            ],
        })
        .unwrap();
    store
        .merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Codex,
            source: TelemetrySource::SessionLog,
            observed_at: now,
            merge_mode: MergeMode::ReplaceWindows,
            reset_credits: None,
            windows: vec![
                StoredWindow {
                    name: "5h".to_string(),
                    model_group: None,
                    window_minutes: Some(300),
                    used_pct: 10.0,
                    resets_at: Some(now + chrono::Duration::hours(4)),
                },
                StoredWindow {
                    name: "7d".to_string(),
                    model_group: None,
                    window_minutes: Some(10_080),
                    used_pct: 10.0,
                    resets_at: Some(now + chrono::Duration::hours(156)),
                },
            ],
        })
        .unwrap();

    let (code_lin, _, body_lin) = send_raw_http(
        port,
        &format!(
            "GET /v1/usage?cached=true&pacing=linear HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code_lin, 200);
    let lin: serde_json::Value = serde_json::from_str(&body_lin).unwrap();
    assert_eq!(lin["pacing_mode"], "linear");

    let (code_smart, _, body_smart) = send_raw_http(
        port,
        &format!(
            "GET /v1/usage?cached=true&pacing=smart HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code_smart, 200);
    let smart: serde_json::Value = serde_json::from_str(&body_smart).unwrap();
    assert_eq!(smart["pacing_mode"], "smart");

    let agy_exp_lin = lin["providers"][2]["windows"][1]["pacing"]["expected_remaining_pct"]
        .as_f64()
        .unwrap();
    let agy_exp_smart = smart["providers"][2]["windows"][1]["pacing"]["expected_remaining_pct"]
        .as_f64()
        .unwrap();
    assert!(agy_exp_smart < agy_exp_lin);

    let gp_lin = lin["global_pacing"]["expected_remaining_pct"]
        .as_f64()
        .unwrap();
    let gp_smart = smart["global_pacing"]["expected_remaining_pct"]
        .as_f64()
        .unwrap();
    assert!((gp_lin - gp_smart).abs() <= 0.05);

    let (code_bad, _, _) = send_raw_http(
        port,
        &format!(
            "GET /v1/usage?cached=true&pacing=invalid HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        ),
    )
    .await;
    assert_eq!(code_bad, 400);

    let _ = shutdown.send(());
}
