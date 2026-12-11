//! Atomic local state store (`state.json`) and read-time freshness projection.

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::rename_with_retry;
use crate::error::CoreError;
use crate::paths::{state_file_path, state_lock_path};
use crate::schema::{
    Freshness, ProviderId, ProviderReport, ProviderStatus, QuotaWindow, SCHEMA_VERSION,
    TelemetrySource, UsageReport,
};
use crate::time::compute_window_timing;

/// Canonical provider display order in normalized `UsageReport` payloads.
pub const ALL_PROVIDERS: [ProviderId; 3] = [ProviderId::Claude, ProviderId::Codex, ProviderId::Agy];

/// Minimal persisted window entry in `state.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredWindow {
    pub name: String,
    pub model_group: Option<String>,
    pub window_minutes: Option<u32>,
    pub used_pct: f64,
    pub resets_at: Option<DateTime<Utc>>,
}

/// Minimal persisted provider entry in `state.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredProvider {
    pub provider: ProviderId,
    pub status: ProviderStatus,
    pub source: Option<TelemetrySource>,
    pub observed_at: Option<DateTime<Utc>>,
    pub windows: Vec<StoredWindow>,
    pub error: Option<String>,
}

/// Persisted root document in `state.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StoredState {
    pub schema_version: u32,
    pub providers: BTreeMap<ProviderId, StoredProvider>,
}

impl Default for StoredState {
    fn default() -> Self {
        Self {
            schema_version: SCHEMA_VERSION,
            providers: BTreeMap::new(),
        }
    }
}

/// Controls how an incoming [`ProviderSnapshot`] merges into existing stored windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MergeMode {
    /// Replace all existing windows for this provider.
    ReplaceWindows,
    /// Update matching `(model_group, name)` windows in place while preserving others.
    MergeBuckets,
}

/// Normalized snapshot produced by a passive or active provider adapter.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderSnapshot {
    pub provider: ProviderId,
    pub source: TelemetrySource,
    pub observed_at: DateTime<Utc>,
    pub windows: Vec<StoredWindow>,
    pub merge_mode: MergeMode,
}

impl StoredState {
    /// Merge an incoming provider snapshot into `state.json`.
    pub fn merge_snapshot(&mut self, incoming: ProviderSnapshot) {
        let existing = self.providers.get(&incoming.provider);
        if let Some(prev) = existing
            && let Some(prev_obs) = prev.observed_at
            && incoming.observed_at < prev_obs
            && !prev.windows.is_empty()
        {
            return;
        }

        let windows = match (incoming.merge_mode, existing) {
            (MergeMode::MergeBuckets, Some(prev)) => {
                let mut merged = prev.windows.clone();
                for w in incoming.windows {
                    if let Some(slot) = merged
                        .iter_mut()
                        .find(|m| m.model_group == w.model_group && m.name == w.name)
                    {
                        *slot = w;
                    } else {
                        merged.push(w);
                    }
                }
                merged
            }
            _ => incoming.windows,
        };

        self.providers.insert(
            incoming.provider,
            StoredProvider {
                provider: incoming.provider,
                status: ProviderStatus::Ok,
                source: Some(incoming.source),
                observed_at: Some(incoming.observed_at),
                windows,
                error: None,
            },
        );
    }

    /// Record an adapter error or unavailable status without discarding existing cached windows.
    pub fn record_error(&mut self, provider: ProviderId, status: ProviderStatus, message: String) {
        let entry = self
            .providers
            .entry(provider)
            .or_insert_with(|| StoredProvider {
                provider,
                status,
                source: None,
                observed_at: None,
                windows: Vec::new(),
                error: None,
            });

        entry.status = if !entry.windows.is_empty() && status == ProviderStatus::Error {
            ProviderStatus::Degraded
        } else {
            status
        };
        entry.error = Some(message);
    }

    /// Project persisted state into a normalized `v1` [`UsageReport`] at `now`.
    pub fn to_usage_report(&self, now: DateTime<Utc>, filter: Option<ProviderId>) -> UsageReport {
        let targets: Vec<ProviderId> = match filter {
            Some(p) => vec![p],
            None => ALL_PROVIDERS.to_vec(),
        };

        let providers = targets
            .into_iter()
            .map(|provider_id| match self.providers.get(&provider_id) {
                Some(stored) => project_provider(stored, now),
                None => ProviderReport {
                    provider: provider_id,
                    status: ProviderStatus::Unavailable,
                    freshness: Freshness::Unavailable,
                    source: None,
                    observed_at: None,
                    stale_seconds: None,
                    windows: Vec::new(),
                    error: None,
                },
            })
            .collect();

        UsageReport {
            schema_version: SCHEMA_VERSION,
            generated_at: now,
            providers,
        }
    }
}

fn project_provider(stored: &StoredProvider, now: DateTime<Utc>) -> ProviderReport {
    let windows: Vec<QuotaWindow> = stored
        .windows
        .iter()
        .map(|w| {
            let used_pct = round_pct(w.used_pct.clamp(0.0, 100.0));
            let remaining_pct = round_pct((100.0 - used_pct).clamp(0.0, 100.0));
            let (resets_in_seconds, resets_in_human, reset_passed) =
                compute_window_timing(w.resets_at, now);
            QuotaWindow {
                name: w.name.clone(),
                model_group: w.model_group.clone(),
                window_minutes: w.window_minutes,
                used_pct,
                remaining_pct,
                resets_at: w.resets_at,
                resets_in_seconds,
                resets_in_human,
                reset_passed,
            }
        })
        .collect();

    let stale_seconds = stored
        .observed_at
        .map(|obs| (now - obs).num_seconds().max(0));

    let any_reset_passed = windows.iter().any(|w| w.reset_passed);
    let freshness = match (stored.status, stale_seconds) {
        (ProviderStatus::Unavailable, _) | (_, None) => Freshness::Unavailable,
        _ if windows.is_empty() && stored.status != ProviderStatus::Ok => Freshness::Unavailable,
        _ if any_reset_passed => Freshness::ResetPassed,
        (_, Some(s)) if s <= 60 => Freshness::Live,
        (_, Some(s)) if s <= 900 => Freshness::Recent,
        (_, Some(_)) => Freshness::Stale,
    };

    ProviderReport {
        provider: stored.provider,
        status: stored.status,
        freshness,
        source: stored.source,
        observed_at: stored.observed_at,
        stale_seconds,
        windows,
        error: stored.error.clone(),
    }
}

fn round_pct(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// Lock-protected, atomic file-backed store for `state.json`.
#[derive(Debug, Clone)]
pub struct StateStore {
    data_dir: PathBuf,
}

impl StateStore {
    pub fn new(data_dir: PathBuf) -> Self {
        Self { data_dir }
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn state_path(&self) -> PathBuf {
        state_file_path(&self.data_dir)
    }

    fn lock_path(&self) -> PathBuf {
        state_lock_path(&self.data_dir)
    }

    fn open_lock_file(&self) -> Result<fs::File, CoreError> {
        fs::create_dir_all(&self.data_dir)?;
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(self.lock_path())?;
        Ok(file)
    }

    /// Read `state.json` cleanly under a shared advisory lock.
    pub fn load(&self) -> Result<StoredState, CoreError> {
        let state_path = self.state_path();
        if !state_path.exists() {
            return Ok(StoredState::default());
        }

        let lock_file = self.open_lock_file()?;
        lock_file.lock_shared()?;
        let res = read_state_unlocked(&state_path);
        let _ = lock_file.unlock();
        res
    }

    /// Mutate `state.json` atomically under an exclusive advisory lock.
    pub fn update<F>(&self, mut f: F) -> Result<StoredState, CoreError>
    where
        F: FnMut(&mut StoredState),
    {
        let lock_file = self.open_lock_file()?;
        lock_file.lock()?;

        let res = (|| {
            let state_path = self.state_path();
            let mut state = read_state_unlocked(&state_path)?;
            f(&mut state);
            write_state_atomic_unlocked(&state_path, &state)?;
            Ok(state)
        })();

        let _ = lock_file.unlock();
        res
    }

    /// Merge a [`ProviderSnapshot`] into `state.json` atomically.
    pub fn merge_snapshot(&self, snapshot: ProviderSnapshot) -> Result<StoredState, CoreError> {
        self.update(|state| state.merge_snapshot(snapshot.clone()))
    }

    /// Record a provider error/unavailable state in `state.json` atomically.
    pub fn record_error(
        &self,
        provider: ProviderId,
        status: ProviderStatus,
        message: String,
    ) -> Result<StoredState, CoreError> {
        self.update(|state| state.record_error(provider, status, message.clone()))
    }
}

fn read_state_unlocked(path: &Path) -> Result<StoredState, CoreError> {
    match fs::File::open(path) {
        Ok(mut file) => {
            let mut buf = String::new();
            file.read_to_string(&mut buf)?;
            if buf.trim().is_empty() {
                return Ok(StoredState::default());
            }
            Ok(serde_json::from_str(&buf)?)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(StoredState::default()),
        Err(err) => Err(CoreError::Io(err)),
    }
}

fn write_state_atomic_unlocked(path: &Path, state: &StoredState) -> Result<(), CoreError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }

    let payload = serde_json::to_vec_pretty(state)?;
    let tmp_name = format!(".state.json.tmp.{}", std::process::id());
    let tmp_path = path.with_file_name(tmp_name);

    {
        let mut tmp_file = fs::File::create(&tmp_path)?;
        tmp_file.write_all(&payload)?;
        tmp_file.write_all(b"\n")?;
        tmp_file.sync_all()?;
    }

    rename_with_retry(&tmp_path, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn bucket_merge_preserves_other_model_groups() {
        let dir = tempdir().unwrap();
        let store = StateStore::new(dir.path().to_path_buf());
        let t1 = Utc.with_ymd_and_hms(2026, 12, 10, 22, 0, 0).unwrap();
        let t2 = Utc.with_ymd_and_hms(2026, 12, 10, 22, 5, 0).unwrap();

        store
            .merge_snapshot(ProviderSnapshot {
                provider: ProviderId::Agy,
                source: TelemetrySource::CliJson,
                observed_at: t1,
                merge_mode: MergeMode::ReplaceWindows,
                windows: vec![
                    StoredWindow {
                        name: "5h".to_string(),
                        model_group: Some("gemini".to_string()),
                        window_minutes: Some(300),
                        used_pct: 10.0,
                        resets_at: Some(Utc.with_ymd_and_hms(2026, 12, 11, 1, 0, 0).unwrap()),
                    },
                    StoredWindow {
                        name: "5h".to_string(),
                        model_group: Some("claude_gpt".to_string()),
                        window_minutes: Some(300),
                        used_pct: 0.0,
                        resets_at: None,
                    },
                ],
            })
            .unwrap();

        // Partial statusLine update only refreshes gemini 5h.
        let updated = store
            .merge_snapshot(ProviderSnapshot {
                provider: ProviderId::Agy,
                source: TelemetrySource::Statusline,
                observed_at: t2,
                merge_mode: MergeMode::MergeBuckets,
                windows: vec![StoredWindow {
                    name: "5h".to_string(),
                    model_group: Some("gemini".to_string()),
                    window_minutes: Some(300),
                    used_pct: 22.0,
                    resets_at: Some(Utc.with_ymd_and_hms(2026, 12, 11, 1, 0, 0).unwrap()),
                }],
            })
            .unwrap();

        let agy = &updated.providers[&ProviderId::Agy];
        assert_eq!(agy.windows.len(), 2);
        assert_eq!(agy.windows[0].used_pct, 22.0);
        assert_eq!(agy.windows[1].model_group.as_deref(), Some("claude_gpt"));
    }

    #[test]
    fn freshness_precedence_prefers_reset_passed_over_stale() {
        let mut state = StoredState::default();
        let observed = Utc.with_ymd_and_hms(2026, 12, 10, 12, 0, 0).unwrap();
        let reset = Utc.with_ymd_and_hms(2026, 12, 10, 17, 0, 0).unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 10, 18, 0, 0).unwrap();

        state.merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Claude,
            source: TelemetrySource::Statusline,
            observed_at: observed,
            merge_mode: MergeMode::ReplaceWindows,
            windows: vec![StoredWindow {
                name: "5h".to_string(),
                model_group: None,
                window_minutes: Some(300),
                used_pct: 40.0,
                resets_at: Some(reset),
            }],
        });

        let report = state.to_usage_report(now, Some(ProviderId::Claude));
        assert_eq!(report.providers[0].freshness, Freshness::ResetPassed);
        assert!(report.providers[0].windows[0].reset_passed);
        assert_eq!(
            report.providers[0].windows[0].resets_in_human.as_deref(),
            Some("reset passed")
        );
    }

    #[test]
    fn ignores_older_observation_over_newer_snapshot() {
        let mut state = StoredState::default();
        let t_new = Utc.with_ymd_and_hms(2026, 12, 10, 22, 10, 0).unwrap();
        let t_old = Utc.with_ymd_and_hms(2026, 12, 10, 22, 0, 0).unwrap();

        state.merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Codex,
            source: TelemetrySource::Rpc,
            observed_at: t_new,
            merge_mode: MergeMode::ReplaceWindows,
            windows: vec![StoredWindow {
                name: "5h".to_string(),
                model_group: None,
                window_minutes: Some(300),
                used_pct: 30.0,
                resets_at: None,
            }],
        });

        state.merge_snapshot(ProviderSnapshot {
            provider: ProviderId::Codex,
            source: TelemetrySource::SessionLog,
            observed_at: t_old,
            merge_mode: MergeMode::ReplaceWindows,
            windows: vec![StoredWindow {
                name: "5h".to_string(),
                model_group: None,
                window_minutes: Some(300),
                used_pct: 10.0,
                resets_at: None,
            }],
        });

        assert_eq!(
            state.providers[&ProviderId::Codex].windows[0].used_pct,
            30.0
        );
    }
}
