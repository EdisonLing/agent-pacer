//! Filesystem watchers for passive `state.json`, Codex CLI/desktop activity, and Antigravity
//! conversation activity timestamps.

use std::path::{Path, PathBuf};
use std::time::Duration;

use agentpacer_core::agy_ide::{ACTIVE_AGY_IDE_STRATEGY, AgyIdeTriggerKind};
use agentpacer_core::paths::{
    agy_conversations_dir, claude_projects_dir, codex_home_dir, codex_sessions_dir,
};
use agentpacer_core::providers::codex::read_latest_codex_rollout;
use agentpacer_core::refresh::RefreshMode;
use agentpacer_core::schema::ProviderId;
use agentpacer_core::store::StateStore;
use chrono::Utc;
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::AppState;

const ACTIVITY_DEBOUNCE: Duration = Duration::from_secs(4);
const ACTIVITY_COOLDOWN: Duration = Duration::from_secs(60);
const ACTIVITY_MAX_WAIT: Duration = Duration::from_secs(60);
const CODEX_ROLLOUT_DEDUP_SECS: i64 = 20;
const CLAUDE_ACTIVITY_COOLDOWN: Duration = Duration::from_secs(90);
const CLAUDE_ACTIVITY_MAX_WAIT: Duration = Duration::from_secs(90);
const CLAUDE_RECENT_DEDUP_SECS: i64 = 60;

/// Spawn background filesystem watchers for `state.json`, `~/.codex/sessions/`, `~/.codex/`
/// desktop app SQLite WAL updates, `~/.claude/projects/` JSONL activity, and
/// `~/.gemini/antigravity/conversations/`.
///
/// Returns the watcher handle (must remain alive for watching to continue) and abortable tasks.
pub fn spawn_watchers(store: StateStore, state: AppState) -> Option<WatcherGuard> {
    let codex_dir = codex_sessions_dir().filter(|p| p.exists());
    let codex_home = codex_home_dir().filter(|p| p.exists());
    let agy_dir = if ACTIVE_AGY_IDE_STRATEGY == AgyIdeTriggerKind::ConversationsWatcher {
        agy_conversations_dir().filter(|p| p.exists())
    } else {
        None
    };
    let claude_projects = claude_projects_dir().filter(|p| p.exists());

    spawn_watchers_with_options(
        store,
        state,
        codex_dir,
        codex_home,
        agy_dir,
        claude_projects,
        ACTIVITY_DEBOUNCE,
        ACTIVITY_COOLDOWN,
        ACTIVITY_MAX_WAIT,
        CLAUDE_ACTIVITY_COOLDOWN,
        CLAUDE_ACTIVITY_MAX_WAIT,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_watchers_with_options(
    store: StateStore,
    state: AppState,
    codex_dir: Option<PathBuf>,
    codex_home: Option<PathBuf>,
    agy_dir: Option<PathBuf>,
    claude_projects: Option<PathBuf>,
    activity_debounce: Duration,
    activity_cooldown: Duration,
    activity_max_wait: Duration,
    claude_cooldown: Duration,
    claude_max_wait: Duration,
) -> Option<WatcherGuard> {
    let (tx, mut rx) = mpsc::channel::<WatchKind>(32);
    let (agy_tx, agy_rx) = mpsc::channel::<()>(16);
    let (codex_app_tx, codex_app_rx) = mpsc::channel::<()>(16);
    let (claude_tx, claude_rx) = mpsc::channel::<()>(16);

    let agy_watch_dir = agy_dir.clone();
    let agy_canonical_dir = agy_dir
        .as_deref()
        .and_then(|p| std::fs::canonicalize(p).ok());

    let codex_watch_dir = codex_home.clone();
    let codex_canonical_dir = codex_home
        .as_deref()
        .and_then(|p| std::fs::canonicalize(p).ok());

    let claude_watch_dir = claude_projects.clone();
    let claude_canonical_dir = claude_projects
        .as_deref()
        .and_then(|p| std::fs::canonicalize(p).ok());

    let state_tx = tx.clone();
    let mut watcher = notify::recommended_watcher(move |res: Result<Event, notify::Error>| {
        if let Ok(event) = res {
            let touches_state = event
                .paths
                .iter()
                .any(|p| p.file_name().and_then(|n| n.to_str()) == Some("state.json"));
            let touches_codex_rollout = event.paths.iter().any(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
            });
            let touches_codex_app = codex_watch_dir.as_deref().is_some_and(|dir| {
                is_codex_app_activity(&event, dir, codex_canonical_dir.as_deref())
            });
            let touches_agy = agy_watch_dir.as_deref().is_some_and(|dir| {
                is_agy_conversation_activity(&event, dir, agy_canonical_dir.as_deref())
            });
            let touches_claude = claude_watch_dir.as_deref().is_some_and(|dir| {
                is_claude_project_activity(&event, dir, claude_canonical_dir.as_deref())
            });

            if touches_state {
                let _ = state_tx.try_send(WatchKind::StateFile);
            }
            if touches_codex_rollout {
                let _ = state_tx.try_send(WatchKind::CodexRollout);
            }
            if touches_codex_app {
                let _ = codex_app_tx.try_send(());
            }
            if touches_agy {
                let _ = agy_tx.try_send(());
            }
            if touches_claude {
                let _ = claude_tx.try_send(());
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

    if let Some(ref dir) = codex_home {
        let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
    }

    if let Some(ref dir) = agy_dir {
        let _ = watcher.watch(dir, RecursiveMode::NonRecursive);
    }

    if let Some(ref dir) = claude_projects {
        let _ = watcher.watch(dir, RecursiveMode::Recursive);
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

    let agy_task = spawn_debounced_refresh_task(
        agy_rx,
        state.clone(),
        ProviderId::Agy,
        activity_debounce,
        activity_cooldown,
        activity_max_wait,
        None,
    );

    let codex_app_task = spawn_debounced_refresh_task(
        codex_app_rx,
        state.clone(),
        ProviderId::Codex,
        activity_debounce,
        activity_cooldown,
        activity_max_wait,
        Some(CODEX_ROLLOUT_DEDUP_SECS),
    );

    let claude_task = spawn_debounced_refresh_task(
        claude_rx,
        state,
        ProviderId::Claude,
        activity_debounce,
        claude_cooldown,
        claude_max_wait,
        Some(CLAUDE_RECENT_DEDUP_SECS),
    );

    Some(WatcherGuard {
        _watcher: watcher,
        task,
        agy_task,
        codex_app_task,
        claude_task,
    })
}

fn spawn_debounced_refresh_task(
    mut rx: mpsc::Receiver<()>,
    state: AppState,
    provider: ProviderId,
    debounce: Duration,
    cooldown: Duration,
    max_wait: Duration,
    dedup_observed_within_secs: Option<i64>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut pending_since: Option<tokio::time::Instant> = None;
        let mut debounce_deadline: Option<tokio::time::Instant> = None;
        let mut last_triggered: Option<tokio::time::Instant> = None;

        loop {
            let received_event = match debounce_deadline {
                Some(deadline) => tokio::select! {
                    ev = rx.recv() => match ev {
                        Some(()) => true,
                        None => return,
                    },
                    () = tokio::time::sleep_until(deadline) => false,
                },
                None => match rx.recv().await {
                    Some(()) => true,
                    None => return,
                },
            };

            if received_event {
                let now = tokio::time::Instant::now();
                let start = *pending_since.get_or_insert(now);
                let max_deadline = start + max_wait;
                debounce_deadline = Some((now + debounce).min(max_deadline));
                continue;
            }

            pending_since = None;
            debounce_deadline = None;

            if provider == ProviderId::Agy && !state.is_agy_ide_watcher_enabled() {
                continue;
            }
            let (enabled, _) = state.active_enabled_and_weights();
            if !enabled.contains(&provider) {
                continue;
            }
            if last_triggered.is_some_and(|t| t.elapsed() < cooldown) {
                continue;
            }
            if let Some(dedup_secs) = dedup_observed_within_secs
                && let Ok(stored) = state.store.load()
                && let Some(entry) = stored.providers.get(&provider)
                && let Some(obs) = entry.observed_at
            {
                let age = (Utc::now() - obs).num_seconds();
                if age >= 0 && age < dedup_secs {
                    continue;
                }
            }

            last_triggered = Some(tokio::time::Instant::now());
            let refresh_state = state.clone();
            tokio::spawn(async move {
                let (cur_enabled, cur_weights, cur_pacing) = refresh_state.active_report_options();
                if !cur_enabled.contains(&provider) {
                    return;
                }
                if let Ok((_, updated)) = refresh_state
                    .refresh
                    .refresh_with_pacing(
                        Some(vec![provider]),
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
    })
}

fn path_in_dir(p: &Path, dir: &Path, canonical_dir: Option<&Path>) -> bool {
    p.starts_with(dir)
        || canonical_dir.is_some_and(|c| p.starts_with(c))
        || p.parent()
            .is_some_and(|parent| parent == dir || canonical_dir == Some(parent))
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
        if !path_in_dir(p, agy_dir, canonical_dir) {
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

fn is_codex_app_activity(event: &Event, codex_home: &Path, canonical_dir: Option<&Path>) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }

    event.paths.iter().any(|p| {
        if !path_in_dir(p, codex_home, canonical_dir) {
            return false;
        }
        p.file_name().and_then(|n| n.to_str()).is_some_and(|name| {
            let matches_prefix = name.starts_with("thread_history_")
                || name.starts_with("turn_metadata_")
                || name.starts_with("state_");
            let matches_ext = name.ends_with(".sqlite-wal") || name.ends_with(".sqlite");
            matches_prefix && matches_ext
        })
    })
}

fn is_claude_project_activity(
    event: &Event,
    claude_projects_dir: &Path,
    canonical_dir: Option<&Path>,
) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }

    event.paths.iter().any(|p| {
        let inside =
            p.starts_with(claude_projects_dir) || canonical_dir.is_some_and(|c| p.starts_with(c));
        if !inside {
            return false;
        }
        let is_probe = p.components().any(|comp| {
            comp.as_os_str()
                .to_str()
                .is_some_and(|seg| seg.eq_ignore_ascii_case("claude-probe"))
        });
        if is_probe {
            return false;
        }
        p.file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|name| name.ends_with(".jsonl"))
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
    codex_app_task: tokio::task::JoinHandle<()>,
    claude_task: tokio::task::JoinHandle<()>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        self.task.abort();
        self.agy_task.abort();
        self.codex_app_task.abort();
        self.claude_task.abort();
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use agentpacer_core::config::AppConfig;
    use agentpacer_core::refresh::{ProviderRunner, RunnerFuture};
    use agentpacer_core::schema::TelemetrySource;
    use agentpacer_core::store::{MergeMode, ProviderSnapshot, StoredWindow};
    use tempfile::tempdir;

    use super::*;
    use crate::ServerConfig;

    #[derive(Default)]
    struct CountingRunner {
        agy_calls: Arc<AtomicUsize>,
        codex_calls: Arc<AtomicUsize>,
        claude_calls: Arc<AtomicUsize>,
    }

    impl ProviderRunner for CountingRunner {
        fn refresh(&self, provider: ProviderId) -> RunnerFuture {
            let agy_calls = Arc::clone(&self.agy_calls);
            let codex_calls = Arc::clone(&self.codex_calls);
            let claude_calls = Arc::clone(&self.claude_calls);
            Box::pin(async move {
                match provider {
                    ProviderId::Agy => {
                        agy_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(ProviderSnapshot {
                            provider: ProviderId::Agy,
                            source: TelemetrySource::CliJson,
                            observed_at: Utc::now(),
                            merge_mode: MergeMode::ReplaceWindows,
                            reset_credits: None,
                            windows: vec![StoredWindow {
                                name: "5h".to_string(),
                                model_group: Some("gemini".to_string()),
                                window_minutes: Some(300),
                                used_pct: 12.0,
                                resets_at: None,
                            }],
                        })
                    }
                    ProviderId::Codex => {
                        codex_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(ProviderSnapshot {
                            provider: ProviderId::Codex,
                            source: TelemetrySource::Rpc,
                            observed_at: Utc::now(),
                            merge_mode: MergeMode::ReplaceWindows,
                            reset_credits: None,
                            windows: vec![StoredWindow {
                                name: "5h".to_string(),
                                model_group: None,
                                window_minutes: Some(300),
                                used_pct: 18.0,
                                resets_at: None,
                            }],
                        })
                    }
                    ProviderId::Claude => {
                        claude_calls.fetch_add(1, Ordering::SeqCst);
                        Ok(ProviderSnapshot {
                            provider: ProviderId::Claude,
                            source: TelemetrySource::CliPty,
                            observed_at: Utc::now(),
                            merge_mode: MergeMode::ReplaceWindows,
                            reset_credits: None,
                            windows: vec![StoredWindow {
                                name: "5h".to_string(),
                                model_group: None,
                                window_minutes: Some(300),
                                used_pct: 22.0,
                                resets_at: None,
                            }],
                        })
                    }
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

        let agy_calls = Arc::new(AtomicUsize::new(0));
        let runner: Arc<dyn ProviderRunner> = Arc::new(CountingRunner {
            agy_calls: Arc::clone(&agy_calls),
            ..CountingRunner::default()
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
            None,
            Some(agy_dir.clone()),
            None,
            Duration::from_millis(80),
            Duration::from_millis(500),
            Duration::from_millis(300),
            Duration::from_millis(500),
            Duration::from_millis(300),
        )
        .unwrap();

        // Ignored lock write should never trigger a refresh.
        std::fs::write(agy_dir.join("session.lock"), b"lock").unwrap();
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(agy_calls.load(Ordering::SeqCst), 0);

        // Bursty conversation writes should coalesce into one refresh + SSE broadcast.
        std::fs::write(agy_dir.join("session.pbtxt"), b"turn-1").unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::write(agy_dir.join("session.db-wal"), b"turn-1-wal").unwrap();

        let report = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected SSE broadcast from watcher refresh")
            .unwrap();
        assert_eq!(agy_calls.load(Ordering::SeqCst), 1);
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

        let agy_calls = Arc::new(AtomicUsize::new(0));
        let runner: Arc<dyn ProviderRunner> = Arc::new(CountingRunner {
            agy_calls: Arc::clone(&agy_calls),
            ..CountingRunner::default()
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
            None,
            Some(agy_dir.clone()),
            None,
            Duration::from_millis(60),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(200),
        )
        .unwrap();

        std::fs::write(agy_dir.join("conv1.pbtxt"), b"x").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(agy_calls.load(Ordering::SeqCst), 0);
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
            None,
            Some(agy_dir.clone()),
            None,
            Duration::from_millis(60),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(200),
        )
        .unwrap();

        std::fs::write(agy_dir.join("conv2.pbtxt"), b"y").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(agy_calls.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn codex_app_wal_writes_coalesce_and_respect_disabled_vendor_and_noise_filters() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let cfg_path = dir.path().join("config.toml");
        let codex_home = dir.path().join(".codex");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&codex_home).unwrap();

        let app_cfg = AppConfig::default();
        app_cfg.save_to(&cfg_path).unwrap();

        let codex_calls = Arc::new(AtomicUsize::new(0));
        let runner: Arc<dyn ProviderRunner> = Arc::new(CountingRunner {
            codex_calls: Arc::clone(&codex_calls),
            ..CountingRunner::default()
        });

        let store = StateStore::new(data_dir.clone());
        let srv_cfg = ServerConfig {
            cooldown_seconds: 0,
            hard_floor_seconds: 0,
            config_path: Some(cfg_path.clone()),
            ..ServerConfig::default()
        };
        let state = AppState::new(store.clone(), srv_cfg, Some(Arc::clone(&runner)));
        let mut rx = state.events_tx.subscribe();

        let _guard1 = spawn_watchers_with_options(
            store,
            state,
            None,
            Some(codex_home.clone()),
            None,
            None,
            Duration::from_millis(80),
            Duration::from_millis(500),
            Duration::from_millis(300),
            Duration::from_millis(500),
            Duration::from_millis(300),
        )
        .unwrap();

        // Noise files (`logs_*`, `.codex-global-state.sqlite`) must not trigger refreshes.
        std::fs::write(codex_home.join("logs_2.sqlite-wal"), b"noise").unwrap();
        std::fs::write(codex_home.join(".codex-global-state.sqlite"), b"noise").unwrap();
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(codex_calls.load(Ordering::SeqCst), 0);

        // Bursty Codex desktop app turn metadata & thread history WAL writes coalesce to 1 RPC refresh.
        std::fs::write(codex_home.join("turn_metadata_1.sqlite-wal"), b"turn-1").unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::write(codex_home.join("thread_history_1.sqlite-wal"), b"thread-1").unwrap();

        let report = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected SSE broadcast from codex app watcher")
            .unwrap();
        assert_eq!(codex_calls.load(Ordering::SeqCst), 1);
        assert!(
            report
                .providers
                .iter()
                .any(|p| p.provider == ProviderId::Codex)
        );
        drop(_guard1);

        // Disabled Codex vendor triggers zero refreshes.
        let app_cfg2 = AppConfig {
            enabled_providers: vec![ProviderId::Claude, ProviderId::Agy],
            ..AppConfig::default()
        };
        app_cfg2.save_to(&cfg_path).unwrap();

        let store2 = StateStore::new(data_dir);
        let srv_cfg2 = ServerConfig {
            cooldown_seconds: 0,
            hard_floor_seconds: 0,
            enabled_providers: vec![ProviderId::Claude, ProviderId::Agy],
            config_path: Some(cfg_path),
            ..ServerConfig::default()
        };
        let state2 = AppState::new(store2.clone(), srv_cfg2, Some(runner));

        let _guard2 = spawn_watchers_with_options(
            store2,
            state2,
            None,
            Some(codex_home.clone()),
            None,
            None,
            Duration::from_millis(60),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(200),
        )
        .unwrap();

        std::fs::write(codex_home.join("state_5.sqlite-wal"), b"turn-2").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(codex_calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn claude_project_jsonl_writes_coalesce_skip_probe_dir_and_dedup_recent_statusline() {
        let dir = tempdir().unwrap();
        let data_dir = dir.path().join("data");
        let cfg_path = dir.path().join("config.toml");
        let projects_dir = dir.path().join("projects");
        let workspace_dir = projects_dir.join("sample-workspace");
        let probe_dir = projects_dir.join("claude-probe");
        std::fs::create_dir_all(&data_dir).unwrap();
        std::fs::create_dir_all(&workspace_dir).unwrap();
        std::fs::create_dir_all(&probe_dir).unwrap();

        let app_cfg = AppConfig::default();
        app_cfg.save_to(&cfg_path).unwrap();

        let claude_calls = Arc::new(AtomicUsize::new(0));
        let runner: Arc<dyn ProviderRunner> = Arc::new(CountingRunner {
            claude_calls: Arc::clone(&claude_calls),
            ..CountingRunner::default()
        });

        let store = StateStore::new(data_dir.clone());
        let srv_cfg = ServerConfig {
            cooldown_seconds: 0,
            hard_floor_seconds: 0,
            config_path: Some(cfg_path.clone()),
            ..ServerConfig::default()
        };
        let state = AppState::new(store.clone(), srv_cfg, Some(Arc::clone(&runner)));
        let mut rx = state.events_tx.subscribe();

        let _guard1 = spawn_watchers_with_options(
            store.clone(),
            state,
            None,
            None,
            None,
            Some(projects_dir.clone()),
            Duration::from_millis(80),
            Duration::from_millis(500),
            Duration::from_millis(300),
            Duration::from_millis(50),
            Duration::from_millis(300),
        )
        .unwrap();

        // Ignored `claude-probe` and non-`.jsonl` files must not trigger refreshes.
        std::fs::write(probe_dir.join("probe.jsonl"), b"probe").unwrap();
        std::fs::write(workspace_dir.join("sessions-index.json"), b"{}").unwrap();
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(claude_calls.load(Ordering::SeqCst), 0);

        // Bursty `.jsonl` writes in a real project dir coalesce into one refresh + SSE broadcast.
        std::fs::write(workspace_dir.join("session.jsonl"), b"msg-1\n").unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        std::fs::write(workspace_dir.join("session.jsonl"), b"msg-1\nmsg-2\n").unwrap();

        let report = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .expect("expected SSE broadcast from claude project watcher")
            .unwrap();
        assert_eq!(claude_calls.load(Ordering::SeqCst), 1);
        assert!(
            report
                .providers
                .iter()
                .any(|p| p.provider == ProviderId::Claude)
        );

        // Fresh statusLine observation (within 60s dedup window) suppresses ConPTY probe.
        store
            .merge_snapshot(ProviderSnapshot {
                provider: ProviderId::Claude,
                source: TelemetrySource::Statusline,
                observed_at: Utc::now(),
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
        tokio::time::sleep(Duration::from_millis(80)).await;
        std::fs::write(workspace_dir.join("session.jsonl"), b"msg-1\nmsg-2\ncli\n").unwrap();
        tokio::time::sleep(Duration::from_millis(180)).await;
        assert_eq!(claude_calls.load(Ordering::SeqCst), 1);
        drop(_guard1);

        // Disabling Claude vendor suppresses refreshes even on stale state.
        let app_cfg2 = AppConfig {
            enabled_providers: vec![ProviderId::Codex, ProviderId::Agy],
            ..AppConfig::default()
        };
        app_cfg2.save_to(&cfg_path).unwrap();

        let store2 = StateStore::new(data_dir);
        let srv_cfg2 = ServerConfig {
            cooldown_seconds: 0,
            hard_floor_seconds: 0,
            enabled_providers: vec![ProviderId::Codex, ProviderId::Agy],
            config_path: Some(cfg_path),
            ..ServerConfig::default()
        };
        let state2 = AppState::new(store2.clone(), srv_cfg2, Some(runner));

        let _guard2 = spawn_watchers_with_options(
            store2,
            state2,
            None,
            None,
            None,
            Some(projects_dir),
            Duration::from_millis(60),
            Duration::from_millis(200),
            Duration::from_millis(200),
            Duration::from_millis(50),
            Duration::from_millis(200),
        )
        .unwrap();

        std::fs::write(workspace_dir.join("session2.jsonl"), b"msg-3\n").unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(claude_calls.load(Ordering::SeqCst), 1);
    }
}
