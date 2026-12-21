//! Tracks per-service bump cooldowns and records results.
//!
//! All timing is controlled by the main loop — this module only records what
//! happened and answers status queries.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::{self, BumpService};
use crate::settings::SettingsStore;

/// Per-service persisted state.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ServiceState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_bump_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_bump_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub total_bumps: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_result: Option<String>,
}

/// Status row returned to the dashboard.
#[derive(Debug, Clone, Serialize)]
pub struct StatusRow {
    pub service: BumpService,
    pub state: ServiceState,
    pub ready: bool,
    pub ms_remaining: i64,
}

/// Bump manager — thin wrapper around settings store.
#[derive(Clone)]
pub struct BumpManager {
    store: SettingsStore,
}

impl BumpManager {
    pub fn new(store: SettingsStore) -> Self {
        Self { store }
    }

    async fn load_state(&self, service_id: &str) -> ServiceState {
        self.store
            .get_bump_state(service_id)
            .await
            .and_then(|v| serde_json::from_value(v).ok())
            .unwrap_or_default()
    }

    async fn save_state(&self, service_id: &str, state: &ServiceState) {
        if let Ok(val) = serde_json::to_value(state) {
            self.store.patch_bump_state(service_id, val).await;
        }
    }

    async fn cooldown_ms(&self) -> i64 {
        let s = self.store.load().await;
        i64::from(u32::try_from(s.round_cooldown_min).unwrap_or(120)) * 60 * 1000
    }

    async fn grace_ms(&self) -> i64 {
        let s = self.store.load().await;
        i64::from(u32::try_from(s.cooldown_grace_s).unwrap_or(15)) * 1000
    }

    pub async fn record_success(&self, service_id: &str) {
        let mut state = self.load_state(service_id).await;
        let now = Utc::now();
        let next = now
            + chrono::TimeDelta::milliseconds(self.cooldown_ms().await + self.grace_ms().await);
        state.last_bump_at = Some(now);
        state.next_bump_at = Some(next);
        state.total_bumps += 1;
        state.last_result = Some("success".into());
        self.save_state(service_id, &state).await;
        tracing::info!("[{service_id}] success — next at {next}");
    }

    pub async fn record_cooldown(&self, service_id: &str, remaining_ms: Option<i64>) {
        let mut state = self.load_state(service_id).await;
        let wait = remaining_ms.unwrap_or(self.cooldown_ms().await);
        let next = Utc::now() + chrono::TimeDelta::milliseconds(wait + self.grace_ms().await);
        state.next_bump_at = Some(next);
        state.last_result = Some("cooldown".into());
        self.save_state(service_id, &state).await;
        tracing::info!("[{service_id}] cooldown — next at {next}");
    }

    /// Set `next_bump_at` to a specific timestamp (used by channel history sync and miss budget).
    pub async fn record_scheduled(&self, service_id: &str, next: DateTime<Utc>) {
        let mut state = self.load_state(service_id).await;
        state.next_bump_at = Some(next);
        self.save_state(service_id, &state).await;
    }

    pub async fn is_ready(&self, service_id: &str) -> bool {
        let state = self.load_state(service_id).await;
        match state.next_bump_at {
            None => true,
            Some(next) => Utc::now() >= next,
        }
    }

    pub async fn ms_until_ready(&self, service_id: &str) -> i64 {
        let state = self.load_state(service_id).await;
        match state.next_bump_at {
            None => 0,
            Some(next) => {
                let diff = (next - Utc::now()).num_milliseconds();
                diff.max(0)
            }
        }
    }

    pub async fn get_status_all(&self) -> Vec<StatusRow> {
        let settings = self.store.load().await;
        let services = config::all_services(&settings.extra_services);
        let now = Utc::now();
        let mut rows = Vec::with_capacity(services.len());
        for svc in services {
            let state = self.load_state(&svc.id).await;
            let ms_left = state
                .next_bump_at
                .map_or(0, |next| (next - now).num_milliseconds().max(0));
            rows.push(StatusRow {
                ready: ms_left == 0,
                ms_remaining: ms_left,
                service: svc,
                state,
            });
        }
        rows
    }
}
