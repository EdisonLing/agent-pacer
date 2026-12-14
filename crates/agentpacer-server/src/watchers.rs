//! Filesystem watchers for passive `state.json` and Codex rollout updates.

use std::path::PathBuf;
use std::time::Duration;

use agentpacer_core::paths::codex_sessions_dir;
use agentpacer_core::providers::codex::read_latest_codex_rollout;
use agentpacer_core::schema::ProviderId;
use agentpacer_core::store::StateStore;
use chrono::Utc;
use notify::{Event, RecommendedWatcher, RecursiveMode, Watcher};
use tokio::sync::mpsc;

use crate::AppState;

/// Spawn background filesystem watchers for `state.json` and `~/.codex/sessions/`.
///
/// Returns the watcher handle (must remain alive for watching to continue) and abortable task.
pub fn spawn_watchers(store: StateStore, state: AppState) -> Option<WatcherGuard> {
    let (tx, mut rx) = mpsc::channel::<WatchKind>(32);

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

            if touches_state {
                let _ = state_tx.try_send(WatchKind::StateFile);
            }
            if touches_codex {
                let _ = state_tx.try_send(WatchKind::CodexRollout);
            }
        }
    })
    .ok()?;

    let data_dir = store.data_dir().to_path_buf();
    let _ = std::fs::create_dir_all(&data_dir);
    let _ = watcher.watch(&data_dir, RecursiveMode::NonRecursive);

    let codex_dir: Option<PathBuf> = codex_sessions_dir().filter(|p| p.exists());
    if let Some(ref dir) = codex_dir {
        let _ = watcher.watch(dir, RecursiveMode::Recursive);
    }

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

            let (enabled, weights) = state.active_enabled_and_weights();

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
                let report =
                    stored.to_usage_report_with_options(Utc::now(), None, &enabled, &weights);
                let _ = state.events_tx.send(report);
            }
        }
    });

    Some(WatcherGuard {
        _watcher: watcher,
        task,
    })
}

enum WatchKind {
    StateFile,
    CodexRollout,
}

/// Keeps the filesystem watcher and its debounce task alive until dropped.
pub struct WatcherGuard {
    _watcher: RecommendedWatcher,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for WatcherGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}
