//! Refresh coordinator with single-flight deduplication, cooldowns, and hard safety floor.

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, watch};
use tokio::task::JoinSet;

use crate::config::AppConfig;
use crate::error::CoreError;
use crate::pacing::PacingMode;
use crate::paths::claude_probe_dir;
use crate::providers::agy::refresh_agy_cli_json;
use crate::providers::claude::refresh_claude_pty;
use crate::providers::codex::refresh_codex_rpc;
use crate::schema::{ProviderId, ProviderStatus, UsageReport};
use crate::store::{ALL_PROVIDERS, ProviderSnapshot, StateStore};

/// Refresh mode controlling cooldown vs. hard-floor behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshMode {
    /// Serve cached state seamlessly when inside the per-provider cooldown window (`30s`).
    Auto,
    /// Force refresh unless inside the hard safety floor (`10s`, returning [`CoreError::RateLimited`]).
    Force,
}

/// Boxed future returned by [`ProviderRunner`].
pub type RunnerFuture = Pin<Box<dyn Future<Output = Result<ProviderSnapshot, CoreError>> + Send>>;

/// Abstraction over active provider refresh execution (allows deterministic mock tests).
pub trait ProviderRunner: Send + Sync {
    fn refresh(&self, provider: ProviderId) -> RunnerFuture;
}

/// Production runner executing official zero-token CLIs (`claude`, `codex`, `agy`).
#[derive(Debug, Clone)]
pub struct CliProviderRunner {
    probe_dir: PathBuf,
    cli_timeout: Duration,
    pty_timeout: Duration,
}

impl CliProviderRunner {
    pub fn new(probe_dir: PathBuf) -> Self {
        Self {
            probe_dir,
            cli_timeout: Duration::from_secs(8),
            pty_timeout: Duration::from_secs(15),
        }
    }
}

impl ProviderRunner for CliProviderRunner {
    fn refresh(&self, provider: ProviderId) -> RunnerFuture {
        let probe_dir = self.probe_dir.clone();
        let cli_timeout = self.cli_timeout;
        let pty_timeout = self.pty_timeout;
        Box::pin(async move {
            match provider {
                ProviderId::Claude => refresh_claude_pty(&probe_dir, pty_timeout).await,
                ProviderId::Codex => refresh_codex_rpc(cli_timeout).await,
                ProviderId::Agy => refresh_agy_cli_json(cli_timeout).await,
            }
        })
    }
}

#[derive(Default)]
struct ProviderFlightState {
    last_completed: Option<Instant>,
    in_flight: Option<watch::Receiver<Option<Result<(), String>>>>,
}

/// Coordinates active provider refreshes with single-flight coalescing and cooldown guardrails.
#[derive(Clone)]
pub struct RefreshManager {
    store: StateStore,
    runner: Arc<dyn ProviderRunner>,
    cooldown: Duration,
    hard_floor: Duration,
    flights: Arc<Mutex<HashMap<ProviderId, ProviderFlightState>>>,
}

impl RefreshManager {
    /// Construct a [`RefreshManager`] backed by the production CLI runner.
    pub fn from_config(store: StateStore, cfg: &AppConfig) -> Self {
        let probe_dir = claude_probe_dir(store.data_dir());
        Self::with_runner(
            store,
            Arc::new(CliProviderRunner::new(probe_dir)),
            Duration::from_secs(cfg.cooldown_seconds),
            Duration::from_secs(cfg.hard_floor_seconds),
        )
    }

    /// Construct a [`RefreshManager`] with a custom [`ProviderRunner`] (used in tests).
    pub fn with_runner(
        store: StateStore,
        runner: Arc<dyn ProviderRunner>,
        cooldown: Duration,
        hard_floor: Duration,
    ) -> Self {
        Self {
            store,
            runner,
            cooldown,
            hard_floor,
            flights: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub fn store(&self) -> &StateStore {
        &self.store
    }

    /// Refresh the requested providers concurrently and return `(UsageReport, updated_providers)`.
    ///
    /// When `mode == RefreshMode::Force` and *every* requested provider is inside the hard floor
    /// (and not already in-flight), returns `Err(CoreError::RateLimited { retry_after_seconds })`.
    pub async fn refresh(
        &self,
        providers: Option<Vec<ProviderId>>,
        mode: RefreshMode,
    ) -> Result<(UsageReport, Vec<ProviderId>), CoreError> {
        self.refresh_with_options(providers, mode, &ALL_PROVIDERS, &BTreeMap::new())
            .await
    }

    /// Refresh requested (or active `enabled_providers`) concurrently and build a filtered [`UsageReport`].
    pub async fn refresh_with_options(
        &self,
        providers: Option<Vec<ProviderId>>,
        mode: RefreshMode,
        enabled_providers: &[ProviderId],
        weights: &BTreeMap<ProviderId, f64>,
    ) -> Result<(UsageReport, Vec<ProviderId>), CoreError> {
        self.refresh_with_pacing(
            providers,
            mode,
            enabled_providers,
            weights,
            PacingMode::Linear,
        )
        .await
    }

    /// Refresh requested providers concurrently and build a filtered [`UsageReport`] using `pacing_mode`.
    pub async fn refresh_with_pacing(
        &self,
        providers: Option<Vec<ProviderId>>,
        mode: RefreshMode,
        enabled_providers: &[ProviderId],
        weights: &BTreeMap<ProviderId, f64>,
        pacing_mode: PacingMode,
    ) -> Result<(UsageReport, Vec<ProviderId>), CoreError> {
        let targets = match providers {
            Some(list) if !list.is_empty() => list,
            _ if !enabled_providers.is_empty() => enabled_providers.to_vec(),
            _ => ALL_PROVIDERS.to_vec(),
        };

        let mut join_set: JoinSet<(ProviderId, Result<bool, CoreError>)> = JoinSet::new();
        for provider in &targets {
            let mgr = self.clone();
            let p = *provider;
            join_set.spawn(async move {
                let res = mgr.refresh_one(p, mode).await;
                (p, res)
            });
        }

        let mut updated = Vec::new();
        let mut min_retry_after: Option<u64> = None;

        while let Some(joined) = join_set.join_next().await {
            let Ok((provider, res)) = joined else {
                continue;
            };
            match res {
                Ok(true) => updated.push(provider),
                Ok(false) => {}
                Err(CoreError::RateLimited {
                    retry_after_seconds,
                }) => {
                    min_retry_after = Some(
                        min_retry_after
                            .map_or(retry_after_seconds, |cur| cur.min(retry_after_seconds)),
                    );
                }
                Err(_) => {}
            }
        }

        if mode == RefreshMode::Force
            && updated.is_empty()
            && let Some(retry_after_seconds) = min_retry_after
        {
            return Err(CoreError::RateLimited {
                retry_after_seconds,
            });
        }

        let filter = if targets.len() == 1 {
            Some(targets[0])
        } else {
            None
        };
        let state = self.store.load()?;
        let report = state.to_usage_report_with_pacing(
            chrono::Utc::now(),
            filter,
            enabled_providers,
            weights,
            pacing_mode,
        );
        Ok((report, updated))
    }

    async fn refresh_one(
        &self,
        provider: ProviderId,
        mode: RefreshMode,
    ) -> Result<bool, CoreError> {
        let role = {
            let mut guard = self.flights.lock().await;
            let entry = guard.entry(provider).or_default();

            if let Some(rx) = entry.in_flight.clone() {
                FlightRole::Follower(rx)
            } else {
                let now = Instant::now();
                if let Some(last) = entry.last_completed {
                    let elapsed = now.saturating_duration_since(last);
                    match mode {
                        RefreshMode::Auto if elapsed < self.cooldown => {
                            return Ok(false);
                        }
                        RefreshMode::Force if elapsed < self.hard_floor => {
                            let rem = self.hard_floor.saturating_sub(elapsed);
                            let secs = rem.as_secs().max(1);
                            return Err(CoreError::RateLimited {
                                retry_after_seconds: secs,
                            });
                        }
                        _ => {}
                    }
                }

                let (tx, rx) = watch::channel(None);
                entry.in_flight = Some(rx);
                FlightRole::Leader(tx)
            }
        };

        match role {
            FlightRole::Follower(mut rx) => {
                while rx.changed().await.is_ok() {
                    if rx.borrow().is_some() {
                        return Ok(true);
                    }
                }
                Ok(false)
            }
            FlightRole::Leader(tx) => {
                let outcome = self.runner.refresh(provider).await;
                let changed = match &outcome {
                    Ok(snapshot) => {
                        let _ = self.store.merge_snapshot(snapshot.clone());
                        true
                    }
                    Err(CoreError::ProviderUnavailable(msg)) => {
                        let _ = self.store.record_error(
                            provider,
                            ProviderStatus::Unavailable,
                            msg.clone(),
                        );
                        true
                    }
                    Err(err) => {
                        let _ = self.store.record_error(
                            provider,
                            ProviderStatus::Error,
                            err.to_string(),
                        );
                        true
                    }
                };

                {
                    let mut guard = self.flights.lock().await;
                    if let Some(entry) = guard.get_mut(&provider) {
                        entry.in_flight = None;
                        entry.last_completed = Some(Instant::now());
                    }
                }

                let notify_val = match outcome {
                    Ok(_) => Ok(()),
                    Err(e) => Err(e.to_string()),
                };
                let _ = tx.send(Some(notify_val));

                Ok(changed)
            }
        }
    }
}

enum FlightRole {
    Leader(watch::Sender<Option<Result<(), String>>>),
    Follower(watch::Receiver<Option<Result<(), String>>>),
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use chrono::Utc;
    use tempfile::tempdir;

    use super::*;
    use crate::schema::TelemetrySource;
    use crate::store::{MergeMode, StoredWindow};

    struct MockRunner {
        calls: AtomicUsize,
        delay: Duration,
    }

    impl ProviderRunner for MockRunner {
        fn refresh(&self, provider: ProviderId) -> RunnerFuture {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let delay = self.delay;
            Box::pin(async move {
                if !delay.is_zero() {
                    tokio::time::sleep(delay).await;
                }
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
                        used_pct: 25.0,
                        resets_at: None,
                    }],
                })
            })
        }
    }

    #[tokio::test]
    async fn coalesces_concurrent_refreshes_and_respects_cooldown_and_floor() {
        let dir = tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf());
        let runner = Arc::new(MockRunner {
            calls: AtomicUsize::new(0),
            delay: Duration::from_millis(80),
        });
        let mgr = RefreshManager::with_runner(
            store,
            runner.clone(),
            Duration::from_secs(30),
            Duration::from_secs(10),
        );

        let (r1, r2) = tokio::join!(
            mgr.refresh(Some(vec![ProviderId::Agy]), RefreshMode::Auto),
            mgr.refresh(Some(vec![ProviderId::Agy]), RefreshMode::Auto),
        );
        assert!(r1.is_ok() && r2.is_ok());
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

        // Immediate Auto call hits 30s cooldown without invoking runner again.
        let (_, updated) = mgr
            .refresh(Some(vec![ProviderId::Agy]), RefreshMode::Auto)
            .await
            .unwrap();
        assert!(updated.is_empty());
        assert_eq!(runner.calls.load(Ordering::SeqCst), 1);

        // Immediate Force call hits 10s hard floor -> RateLimited.
        let err = mgr
            .refresh(Some(vec![ProviderId::Agy]), RefreshMode::Force)
            .await
            .unwrap_err();
        assert!(matches!(err, CoreError::RateLimited { .. }));
    }
}
