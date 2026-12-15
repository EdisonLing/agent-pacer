//! Filesystem watchers for passive `state.json`, Codex rollout logs, and Antigravity
//! conversation activity timestamps.

use std::path::{Path, PathBuf};
use std::time::Duration;

use agentpacer_core::agy_ide::{ACTIVE_AGY_IDE_STRATEGY, AgyIdeTriggerKind};
use agentpacer_core::paths::{agy_conversations_dir, codex_sessions_dir};
use agentpacer_core::providers::codex::read_latest_codex_rollout;
use agentpacer_core::refresh::RefreshMode;
use agentpacer_core::schema::ProviderId;
use agentpacer_core::store::StateStore;
use chrono::Utc;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::AppState;

const AGY_ACTIVITY_DEBOUNCE: Duration = Duration::from_secs(4);
const AGY_ACTIVITY_COOLDOWN: Duration = Duration::from_secs(60);
const AGY_ACTIVITY_MAX_WAIT: Duration = Duration::from_secs(60);

/// Spawn background filesystem watchers for `state.json`, `~/.codex/sessions/`, and (when
/// configured as the active strategy) `~/.gemini/antigravity/conversations/`.
///
/// Returns the watcher handle (must remain alive for watching to continue) and abortable tasks.
pub fn spawn_watchers(store: StateStore, state: AppState) -> Option<WatcherGuard> {
    let codex_dir = codex_sessions_dir().filter(|p| p.exists());
    let agy_dir = if ACTIVE_AGY_IDE_STRATEGY == AgyIdeTriggerKind::ConversationsWatcher {
        agy_conversations_dir().filter(|p| p.exists())
    } else {
        None
    };

    spawn_watchers_with_options(
        store,
        state,
        codex_dir,
        agy_dir,
        AGY_ACTIVITY_DEBOUNCE,
        AGY_ACTIVITY_COOLDOWN,
        AGY_ACTIVITY_MAX_WAIT,
    )
}

pub(crate) fn spawn_watchers_with_options(
    store: StateStore,
    state: AppState,
    codex_dir: Option<PathBuf>,
    agy_dir: Option<PathBuf>,
    agy_debounce: Duration,
    agy_cooldown: Duration,
    agy_max_wait: Duration,
) -> Option<WatcherGuard> {
    let (tx, mut rx) = mpsc::channel::<WatchKind>(32);
    let (agy_tx, mut agy_rx) = mpsc::channel::<()>(16);

    let agy_watch_dir = agy_dir.clone();
    let agy_canonical_dir = agy_dir
        .as_deref()
        .and_then(|p| std::fs::canonicalize(p).ok());

    let state_tx = tx.clone();
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        if let Ok(event) = res {
            let touches_state = event
                .paths
                .iter()
                .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("state.json"));
            let touches_codex = event.paths.iter().any(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
            });
            let touches_agy = agy_watch_dir.as_deref().is_some_and(|dir| {
                is_agy_conversation_activity(&event, dir, agy_canonical_dir.as_deref())
            });

            if touches_state {
                let _ = state_tx.try_send(WatchKind::StateFile);
            }
            if touches_codex {
                let _ = state_tx.try_send(WatchKind::CodexRollout);
            }
            if touches_agy {
                let _ = agy_tx.try_send(());
            }
        }
    })
    .ok()?;

    let data_dir = store.data_dir().to_path_buf();
    let _ = std::fs::create_dir_all(&data_dir);
    let _ = watcher.watch(&data_dir, RecursiveMode::NonRecursive);

    if let Some(ref dir) = codex_dir {
        let _ = watcher.watch(dir, RecursiveMode::Recursive);
    }

    if let Some(ref dir) = agy_dir {
        let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
    }

    let passive_state = state.clone();
    let task = tokio::spawn(async move {
        let mut last_codex_obs = None;
        while let Some(first) = rx.recv().await {
            let mut saw_state = matches!(first, WatchKind::StateFile);
            let mut saw_codex = matches!(first, WatchKind::CodexRollout);

            // Debounce bursty writes cleanly.
            tokio::time::sleep(Duration::from_millis(250)).await;
            while let Ok(next) = rx.try_recv() {
                match next {
                    WatchKind::StateFile => saw_state = true,
                    WatchKind::CodexRollout => saw_codex = true,
                }
            }

            let (enabled, weights, pacing_mode) = passive_state.active_report_options();

            if saw_codex
                && enabled.contains(&ProviderId::Codex)
                && let Some(ref dir) = codex_dir
            {
                let dir_clone = dir.clone();
                if let Ok(Ok(Some(snap))) =
                    tokio::task::spawn_blocking(move || read_latest_codex_rollout(&dir_clone)).await
                    && last_codex_obs != Some(snap.observed_at)
                {
                    last_codex_obs = Some(snap.observed_at);
                    let _ = store.merge_snapshot(snap);
                    saw_state = true;
                }
            }

            if saw_state && let Ok(stored) = store.load() {
                let report = stored.to_usage_report_with_pacing(
                    Utc::now(),
                    None,
                    &enabled,
                    &weights,
                    pacing_mode,
                );
                let _ = passive_state.events_tx.send(report);
            }
        }
    });

    let agy_task = tokio::spawn(async move {
        let mut pending_since: Option<tokio::time::Instant> = None;
        let mut debounce_deadline: Option<tokio::time::Instant> = None;
        let mut last_triggered: Option<tokio::time::Instant> = None;

        loop {
            let received_event = match debounce_deadline {
                Some(deadline) => tokio::select! {
                    ev = agy_rx.recv() => match ev {
                        Some(()) => true,
                        None => return,
                    },
                    () = tokio::time::sleep_until(deadline) => false,
                },
                None => match agy_rx.recv().await {
                    Some(()) => true,
                    None => return,
                },
            };

            if received_event {
                let now = tokio::time::Instant::now();
                let start = *pending_since.get_or_insert(now);
                let max_deadline = start + agy_max_wait;
                debounce_deadline = Some((now + agy_debounce).min(max_deadline));
                continue;
            }

            pending_since = None;
            debounce_deadline = None;

            if !state.is_agy_ide_watcher_enabled() {
                continue;
            }
            let (enabled, _) = state.active_enabled_and_weights();
            if !enabled.contains(&ProviderId::Agy) {
                continue;
            }
            if last_triggered.is_some_and(|t| t.elapsed() < agy_cooldown) {
                continue;
            }

            last_triggered = Some(tokio::time::Instant::now());
            let refresh_state = state.clone();
            tokio::spawn(async move {
                let (cur_enabled, cur_weights, cur_pacing) = refresh_state.active_report_options();
                if !cur_enabled.contains(&ProviderId::Agy) {
                    return;
                }
                if let Ok((_, updated)) = refresh_state
                    .refresh
                    .refresh_with_pacing(
                        Some(vec![ProviderId::Agy]),
                        RefreshMode::Auto,
                        &cur_enabled,
                        &cur_weights,
                        cur_pacing,
                    )
                    .await
                    && !updated.is_empty()
                {
                    refresh_state.broadcast_current();
                }
            });
        }
    });

    Some(WatcherGuard {
        _watcher: watcher,
        task,
        agy_task,
    })
}

fn is_agy_conversation_activity(
    event: &Event,
    agy_dir: &Path,
    canonical_dir: Option<&Path>,
) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }

    event.paths.iter().any(|p| {
        let in_dir = p.starts_with(agy_dir)
            || canonical_dir.is_some_and(|c| p.starts_with(c))
            || p.parent()
                .is_some_and(|parent| parent == agy_dir || canonical_dir == Some(parent));
        if !in_dir {
            return false;
        }
        p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
            name.ends_with(".pbtxt")
                || name.ends_with(".db-wal")
                || name.ends_with(".db")
                || name.ends_with(".pb")
        })
    })
}

enum WatchKind {
    StateFile,
    CodexRollout,
}

/// Keeps the filesystem watcher and its background tasks alive until dropped.
pub struct WatcherGuard {
    _watcher: RecommendedWatcher,
    task: tokio::task::JoinHandle<()>,
    agy_task: tokio::task::JoinHandle<()>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        self.task.abort();
        self.agy_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agentpacer_core::config::AppConfig;
    use agentpacer_core::error::CoreError;
    use agentpacer_core::refresh::{ProviderRunner, RunnerFuture};
    use agentpacer_core::schema::TelemetrySource;
    use agentpacer_core::store::{MergeMode, ProviderSnapshot, StoredWindow};
    use tempfile::tempdir;

    use super::*;
    use crate::ServerConfig;

    struct CountingAgyRunner {
        agy_calls: Arc<AtomicUsize>,
    }

    impl ProviderRunner for CountingAgyRunner {
        fn refresh(&self, provider: ProviderId) -> RunnerFuture {
            let calls = Arc::clone(&self.agy_calls);
            Box::pin(async move {
                match provider {
                    ProviderId::Agy => {
                        calls.fetch_add(1, Ordering::SeqCst);
                        Ok(ProviderSnapshot {
                            provider: ProviderId::Agy,
                            source: TelemetrySource::CliJson,
                            observed_at: Utc::now(),
                            merge_mode: MergeMode::ReplaceWindows,
                            windows: vec![StoredWindow {
                                name: "5h".to_string(),
                                model_group: Some("gemini".to_string()),
                                window_minutes: Some(300),
                                used_pct: 12.0,
                                resets_at: None,
                            }],
                        })
                    }
                    other => Err(CoreError::ProviderUnavailable(format!(
                        "{other:?} not enabled in watcher test"
                    ))),
                }
            })
        }
    }

    #[tokio::test]
    async fn bursty_conversation_writes_coalesce_and_broadcast_while_locks_are_ignored() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let agy_dir = dir.path().join("conversations");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&agy_dir).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let runner: Arc<dyn ProviderRunner> = Arc::new(CountingAgyRunner {
            agy_calls: Arc::clone(&calls),
        });

        let store = StateStore::new(data_dir);
        let cfg = ServerConfig {
            cooldown_seconds: 0,
            hard_floor_seconds: 0,
            agy_ide_watcher_enabled: true,
            ..ServerConfig::default()
        };
        let state = AppState::new(store.clone(), cfg, Some(runner));
        let mut rx = state.events_tx.subscribe();

        let _guard = spawn_watchers_with_options(
            store,
            state,
            None,
            Some(agy_dir.clone()),
            Duration::from_millis(80),
            Duration::from_millis(500),
            Duration::from_millis(300),
        )
        .unwrap();

        // Ignored lock write should never trigger a refresh.
        std::fs::write(agy_dir.join("session.lock"), b"lock").unwrap();
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // Bursty conversation writes should coalesce into one refresh + SSE broadcast.
        std::fs::write(agy_dir.join("session.pbtxt"), b"turn-1").unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::write(agy_dir.join("session.db-wal"), b"turn-1-wal").unwrap();

        let report = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected SSE broadcast from watcher refresh")
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert!(
            report
                .providers
                .iter()
                .any(|p| p.provider == ProviderId::Agy)
        );
    }

    #[tokio::test]
    async fn disables_agy_refresh_when_watcher_flag_or_provider_is_disabled() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let cfg_path = dir.path().join("config.toml");
        let agy_dir = dir.path().join("conversations");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&agy_dir).unwrap();

        let app_cfg = AppConfig {
            agy_ide_watcher_enabled: false,
            ..AppConfig::default()
        };
        app_cfg.save_to(&cfg_path).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let runner: Arc<dyn ProviderRunner> = Arc::new(CountingAgyRunner {
            agy_calls: Arc::clone(&calls),
        });

        let store = StateStore::new(data_dir.clone());
        let srv_cfg = ServerConfig {
            cooldown_seconds: 0,
            hard_floor_seconds: 0,
            agy_ide_watcher_enabled: false,
            config_path: Some(cfg_path.clone()),
            ..ServerConfig::default()
        };
        let state = AppState::new(store.clone(), srv_cfg, Some(Arc::clone(&runner)));

        let _guard1 = spawn_watchers_with_options(
            store,
            state,
            None,
            Some(agy_dir.clone()),
            Duration::from_millis(60),
            Duration::from_millis(200),
            Duration::from_millis(200),
        )
        .unwrap();

        std::fs::write(agy_dir.join("conv1.pbtxt"), b"x").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        drop(_guard1);

        // Now enable watcher flag, but disable Antigravity in enabled_providers.
        let app_cfg2 = AppConfig {
            agy_ide_watcher_enabled: true,
            enabled_providers: vec![ProviderId::Claude, ProviderId::Codex],
            ..AppConfig::default()
        };
        app_cfg2.save_to(&cfg_path).unwrap();

        let store2 = StateStore::new(data_dir);
        let srv_cfg2 = ServerConfig {
            cooldown_seconds: 0,
            hard_floor_seconds: 0,
            agy_ide_watcher_enabled: true,
            enabled_providers: vec![ProviderId::Claude, ProviderId::Codex],
            config_path: Some(cfg_path),
            ..ServerConfig::default()
        };
        let state2 = AppState::new(store2.clone(), srv_cfg2, Some(runner));

        let _guard2 = spawn_watchers_with_options(
            store2,
            state2,
            None,
            Some(agy_dir.clone()),
            Duration::from_millis(60),
            Duration::from_millis(200),
            Duration::from_millis(200),
        )
        .unwrap();

        std::fs::write(agy_dir.join("conv2.pbtxt"), b"y").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}
