use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

use agentpacer_core::config::AppConfig;
use agentpacer_core::paths::{app_config_dir, app_data_dir, config_file_path};
use agentpacer_core::schema::ProviderId;
use agentpacer_core::store::StateStore;
use chrono::{DateTime, Utc};

use crate::IngestProviderArg;

const AGY_NOTIFY_MIN_AGE_SECS: i64 = 25;
const CLAUDE_NOTIFY_MIN_AGE_SECS: i64 = 60;

/// Lightweight IDE/CLI `Stop`-hook entrypoint: nudges the local server asynchronously when due
/// and always prints `{}` on stdout so strict hook parsers (e.g. Antigravity) stay happy.
pub fn run(provider: IngestProviderArg) {
    let mut sink = io::sink();
    let _ = io::copy(&mut io::stdin().lock(), &mut sink);

    let provider_id = match provider {
        IngestProviderArg::Claude => ProviderId::Claude,
        IngestProviderArg::Agy => ProviderId::Agy,
    };

    let store = StateStore::new(app_data_dir());
    if !should_skip_notify(&store, provider_id, Utc::now()) {
        let cfg_path = config_file_path(&app_config_dir());
        let cfg = AppConfig::load_from(&cfg_path).unwrap_or_default();
        let endpoint = format!("{}:{}", cfg.host, cfg.port);
        let _ = send_async_refresh_request(&endpoint, &cfg.host, cfg.port, provider_id);
    }

    println!("{{}}");
}

pub(crate) fn should_skip_notify(
    store: &StateStore,
    provider: ProviderId,
    now: DateTime<Utc>,
) -> bool {
    let min_age_secs = match provider {
        ProviderId::Agy => AGY_NOTIFY_MIN_AGE_SECS,
        ProviderId::Claude => CLAUDE_NOTIFY_MIN_AGE_SECS,
        ProviderId::Codex => return true,
    };

    let Ok(state) = store.load() else {
        return false;
    };
    let Some(entry) = state.providers.get(&provider) else {
        return false;
    };
    let Some(observed_at) = entry.observed_at else {
        return false;
    };

    let age_secs = (now - observed_at).num_seconds();
    age_secs >= 0 && age_secs < min_age_secs
}

pub(crate) fn send_async_refresh_request(
    endpoint: &str,
    host: &str,
    port: u16,
    provider: ProviderId,
) -> io::Result<()> {
    let addr: SocketAddr = endpoint
        .parse()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(150))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(250)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(250)));

    let body = format!(r#"{{"providers":["{provider}"]}}"#);
    let req = format!(
        "POST /v1/refresh?async=true HTTP/1.1\r\nHost: {host}:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );

    stream.write_all(req.as_bytes())?;
    stream.flush()?;

    let mut buf = [0u8; 256];
    let _ = stream.read(&mut buf);
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use agentpacer_core::schema::TelemetrySource;
    use agentpacer_core::store::{MergeMode, ProviderSnapshot, StoredWindow};
    use chrono::Duration as ChronoDuration;
    use tempfile::tempdir;

    use super::*;

    fn seed_snapshot(store: &StateStore, provider: ProviderId, observed_at: DateTime<Utc>) {
        store
            .merge_snapshot(ProviderSnapshot {
                provider,
                source: TelemetrySource::Statusline,
                observed_at,
                merge_mode: MergeMode::ReplaceWindows,
                reset_credits: None,
                windows: vec![StoredWindow {
                    name: "5h".to_string(),
                    model_group: None,
                    window_minutes: Some(300),
                    used_pct: 10.0,
                    resets_at: None,
                }],
            })
            .unwrap();
    }

    #[test]
    fn skips_recent_observations_per_provider_cooldown() {
        let dir = tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf());
        let now = Utc::now();

        assert!(!should_skip_notify(&store, ProviderId::Agy, now));
        assert!(!should_skip_notify(&store, ProviderId::Claude, now));

        seed_snapshot(&store, ProviderId::Agy, now - ChronoDuration::seconds(10));
        seed_snapshot(
            &store,
            ProviderId::Claude,
            now - ChronoDuration::seconds(45),
        );

        assert!(should_skip_notify(&store, ProviderId::Agy, now));
        assert!(should_skip_notify(&store, ProviderId::Claude, now));

        assert!(!should_skip_notify(
            &store,
            ProviderId::Agy,
            now + ChronoDuration::seconds(20)
        ));
        assert!(should_skip_notify(
            &store,
            ProviderId::Claude,
            now + ChronoDuration::seconds(10)
        ));
        assert!(!should_skip_notify(
            &store,
            ProviderId::Claude,
            now + ChronoDuration::seconds(20)
        ));
    }

    #[test]
    fn sends_async_refresh_http_post_to_loopback_listener() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let server = std::thread::spawn(move || {
            let (mut sock, _) = listener.accept().unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 512];
            loop {
                let n = sock.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                req.extend_from_slice(&buf[..n]);
                if req.windows(4).any(|w| w == b"\r\n\r\n") && req.ends_with(b"}") {
                    break;
                }
            }
            let _ = sock.write_all(
                b"HTTP/1.1 202 Accepted\r\nContent-Length: 21\r\nConnection: close\r\n\r\n{\"status\":\"accepted\"}",
            );
            String::from_utf8_lossy(&req).into_owned()
        });

        send_async_refresh_request(&addr.to_string(), "127.0.0.1", addr.port(), ProviderId::Agy)
            .unwrap();

        let captured = server.join().unwrap();
        assert!(captured.starts_with("POST /v1/refresh?async=true HTTP/1.1\r\n"));
        assert!(captured.contains(&format!("Host: 127.0.0.1:{}\r\n", addr.port())));
        assert!(captured.ends_with(r#"{"providers":["agy"]}"#));
    }
}
