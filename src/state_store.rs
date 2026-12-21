//! Persistent state: metrics, bump history (ring 100), leaderboard, daily miss budget.
//!
//! All writes are atomic: data is serialised to a `.tmp` file, then renamed over the
//! live file so a crash / power-loss never leaves a corrupt JSON file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

// ── data types ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct Metrics {
    pub total_bumps_sent: u64,
    pub total_success_confirmed: u64,
    pub total_failures: u64,
    pub total_missed_human: u64,
    pub started_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    pub timestamp: String,
    pub provider_id: String,
    pub account_tag: String,
    pub success: bool,
    pub next_run_iso: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_msg: Option<String>,
    #[serde(default)]
    pub missed_human: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeaderboardEntry {
    pub user_id: String,
    pub user_tag: String,
    pub count: u64,
    pub last_bump_at: String,
}

/// Per-provider runtime metadata persisted across restarts.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProviderMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_bump_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_scheduled_at: Option<String>,
    pub success_count: u64,
    pub failure_count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_account_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_account_config_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_account_user_id: Option<String>,
    #[serde(default)]
    pub last_status: String,
}

/// 24-hour humanisation miss window for one server target.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DailyMissWindow {
    pub window_start_iso: String,
    pub window_end_iso: String,
    pub target_skips: u32,
    pub skips_executed: u32,
    /// Remaining planned skip timestamps (epoch-ms). Front is consumed first.
    pub planned_skip_timestamps: Vec<u64>,
    pub skipped_provider_ids: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct PersistedState {
    #[serde(default)]
    metrics: Metrics,
    #[serde(default)]
    providers: std::collections::HashMap<String, ProviderMeta>,
    #[serde(default)]
    leaderboard: std::collections::HashMap<String, LeaderboardEntry>,
    #[serde(default)]
    history: Vec<HistoryEntry>,
    #[serde(default)]
    daily_miss_by_server: std::collections::HashMap<String, DailyMissWindow>,
}

// ── store ──────────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct StateStore {
    path: PathBuf,
    tmp_path: PathBuf,
    inner: Arc<RwLock<PersistedState>>,
}

impl StateStore {
    pub fn open(data_dir: &Path) -> Self {
        std::fs::create_dir_all(data_dir).ok();
        let path = data_dir.join("bumper-state.json");
        let tmp_path = data_dir.join("bumper-state.tmp.json");

        let mut state: PersistedState = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
                Err(_) => {
                    tracing::warn!("corrupt bumper-state.json — reinitialising");
                    PersistedState::default()
                }
            }
        } else {
            PersistedState::default()
        };

        if state.metrics.started_at.is_none() {
            state.metrics.started_at = Some(chrono::Utc::now().to_rfc3339());
        }

        Self {
            path,
            tmp_path,
            inner: Arc::new(RwLock::new(state)),
        }
    }

    // ── internal ───────────────────────────────────────────────────────────────

    /// Atomic write: serialise to `.tmp`, rename over the live file.
    async fn persist(&self) {
        let state = self.inner.read().await;
        let json = match serde_json::to_string_pretty(&*state) {
            Ok(j) => j,
            Err(e) => { tracing::error!("[state] serialise failed: {e}"); return; }
        };
        drop(state);

        if let Err(e) = std::fs::write(&self.tmp_path, &json) {
            tracing::error!("[state] tmp write failed: {e}");
            return;
        }
        if let Err(e) = std::fs::rename(&self.tmp_path, &self.path) {
            tracing::error!("[state] atomic rename failed: {e}");
        }
    }

    // ── provider meta ──────────────────────────────────────────────────────────

    pub async fn get_provider_meta(&self, provider_id: &str) -> ProviderMeta {
        self.inner
            .read()
            .await
            .providers
            .get(provider_id)
            .cloned()
            .unwrap_or_default()
    }

    // ── bump recording ─────────────────────────────────────────────────────────

    pub async fn record_bump_attempt(
        &self,
        provider_id: &str,
        account_tag: &str,
        success: bool,
        next_run_iso: &str,
        error_msg: Option<&str>,
        account_config_id: Option<&str>,
        account_user_id: Option<&str>,
    ) {
        let now = chrono::Utc::now().to_rfc3339();
        let mut state = self.inner.write().await;

        let p = state.providers.entry(provider_id.to_string()).or_default();
        p.last_bump_at = Some(now.clone());
        p.next_scheduled_at = Some(next_run_iso.to_string());
        p.last_account_tag = Some(account_tag.to_string());
        if let Some(id) = account_config_id { p.last_account_config_id = Some(id.to_string()); }
        if let Some(id) = account_user_id   { p.last_account_user_id   = Some(id.to_string()); }

        if success {
            p.success_count += 1;
            p.last_status = "ACTIVE_COOLDOWN".to_string();
            state.metrics.total_bumps_sent += 1;
        } else {
            p.failure_count += 1;
            p.last_status = format!("ERROR: {}", error_msg.unwrap_or("unknown"));
            state.metrics.total_failures += 1;
        }

        state.history.insert(0, HistoryEntry {
            timestamp: now,
            provider_id: provider_id.to_string(),
            account_tag: account_tag.to_string(),
            success,
            next_run_iso: next_run_iso.to_string(),
            error_msg: error_msg.map(str::to_string),
            missed_human: false,
        });
        state.history.truncate(100);
        drop(state);
        self.persist().await;
    }

    pub async fn record_human_miss(&self, provider_id: &str, next_run_iso: &str) {
        let now = chrono::Utc::now().to_rfc3339();
        let mut state = self.inner.write().await;

        let p = state.providers.entry(provider_id.to_string()).or_default();
        p.next_scheduled_at = Some(next_run_iso.to_string());
        p.last_status = "ACTIVE_COOLDOWN".to_string();
        state.metrics.total_missed_human = state.metrics.total_missed_human.saturating_add(1);

        state.history.insert(0, HistoryEntry {
            timestamp: now,
            provider_id: provider_id.to_string(),
            account_tag: "Humanized Skip".to_string(),
            success: false,
            next_run_iso: next_run_iso.to_string(),
            error_msg: Some("Intentionally missed to mimic natural human inconsistency".to_string()),
            missed_human: true,
        });
        state.history.truncate(100);
        drop(state);
        self.persist().await;
    }

    pub async fn record_confirmed_bump(
        &self,
        provider_id: &str,
        user_id: Option<&str>,
        user_tag: Option<&str>,
    ) {
        let mut state = self.inner.write().await;
        state.metrics.total_success_confirmed += 1;

        if let Some(uid) = user_id {
            let entry = state.leaderboard.entry(uid.to_string()).or_insert_with(|| LeaderboardEntry {
                user_id: uid.to_string(),
                user_tag: user_tag.unwrap_or("Unknown").to_string(),
                count: 0,
                last_bump_at: String::new(),
            });
            entry.count += 1;
            if let Some(tag) = user_tag { entry.user_tag = tag.to_string(); }
            entry.last_bump_at = chrono::Utc::now().to_rfc3339();
        }

        drop(state);
        self.persist().await;
    }

    // ── daily miss budget ──────────────────────────────────────────────────────

    /// Returns the active 24h miss window, rolling it over if the previous one expired.
    pub async fn get_or_rollover_daily_miss_window(
        &self,
        server_id: &str,
        min_miss: u32,
        max_miss: u32,
    ) -> DailyMissWindow {
        let now_ms = chrono::Utc::now().timestamp_millis() as u64;

        // Check if current window is still valid
        {
            let state = self.inner.read().await;
            if let Some(w) = state.daily_miss_by_server.get(server_id) {
                let end_ms = chrono::DateTime::parse_from_rfc3339(&w.window_end_iso)
                    .map(|t| t.timestamp_millis() as u64)
                    .unwrap_or(0);
                if now_ms < end_ms {
                    return w.clone();
                }
            }
        }

        // Roll over — create new 24h window
        let (target, timestamps) =
            crate::humanizer::generate_daily_skip_plan(now_ms, min_miss, max_miss);
        let window = DailyMissWindow {
            window_start_iso: chrono::Utc::now().to_rfc3339(),
            window_end_iso: (chrono::Utc::now() + chrono::TimeDelta::days(1)).to_rfc3339(),
            target_skips: target,
            skips_executed: 0,
            planned_skip_timestamps: timestamps,
            skipped_provider_ids: Vec::new(),
        };

        {
            let mut state = self.inner.write().await;
            state.daily_miss_by_server.insert(server_id.to_string(), window.clone());
        }
        self.persist().await;
        window
    }

    pub async fn consume_daily_miss_slot(
        &self,
        server_id: &str,
        provider_id: &str,
    ) -> DailyMissWindow {
        let mut state = self.inner.write().await;
        if let Some(win) = state.daily_miss_by_server.get_mut(server_id) {
            if !win.planned_skip_timestamps.is_empty() {
                win.planned_skip_timestamps.remove(0);
            }
            win.skips_executed += 1;
            win.skipped_provider_ids.push(provider_id.to_string());
            let result = win.clone();
            drop(state);
            self.persist().await;
            return result;
        }
        drop(state);
        DailyMissWindow {
            window_start_iso: String::new(),
            window_end_iso: String::new(),
            target_skips: 0,
            skips_executed: 1,
            planned_skip_timestamps: Vec::new(),
            skipped_provider_ids: vec![provider_id.to_string()],
        }
    }

    /// Returns `true` when this scheduled bump should be intentionally skipped
    /// to satisfy the 24h humanisation budget.  Always returns `false` for manual bumps.
    pub async fn should_miss_bump(
        &self,
        server_id: &str,
        provider_id: &str,
        min_miss: u32,
        max_miss: u32,
        is_manual: bool,
    ) -> bool {
        if is_manual || (min_miss == 0 && max_miss == 0) {
            return false;
        }

        let window = self
            .get_or_rollover_daily_miss_window(server_id, min_miss, max_miss)
            .await;

        if window.skips_executed >= window.target_skips
            || window.planned_skip_timestamps.is_empty()
        {
            return false;
        }

        let now_ms = chrono::Utc::now().timestamp_millis() as u64;
        let next_slot = window.planned_skip_timestamps[0];
        if now_ms < next_slot {
            return false;
        }

        // Avoid skipping the same provider twice in a row when others exist
        let slot_age_ms = now_ms.saturating_sub(next_slot);
        let last_skipped = window.skipped_provider_ids.last().map(String::as_str);
        if last_skipped == Some(provider_id) && slot_age_ms < 3 * 3_600 * 1_000 {
            return false;
        }

        true
    }

    // ── queries ────────────────────────────────────────────────────────────────

    pub async fn get_leaderboard(&self, limit: usize) -> Vec<LeaderboardEntry> {
        let state = self.inner.read().await;
        let mut entries: Vec<_> = state.leaderboard.values().cloned().collect();
        entries.sort_by(|a, b| b.count.cmp(&a.count));
        entries.truncate(limit);
        entries
    }

    pub async fn get_history(&self) -> Vec<HistoryEntry> {
        self.inner.read().await.history.clone()
    }

    pub async fn get_metrics(&self) -> Metrics {
        self.inner.read().await.metrics.clone()
    }
}
