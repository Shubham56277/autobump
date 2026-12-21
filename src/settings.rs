//! Runtime-writable settings store.
//!
//! Values persist in `data/settings.json` so the admin dashboard can update
//! them without a process restart. The bot reads settings on each round start.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::BumpService;

/// Persisted settings shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(rename = "USER_TOKEN")]
    pub user_token: String,
    #[serde(rename = "BUMP_CHANNEL_ID")]
    pub bump_channel_id: String,
    #[serde(rename = "GUILD_ID")]
    pub guild_id: String,
    #[serde(rename = "BETWEEN_BUMPS_DELAY_S")]
    pub between_bumps_delay_s: u64,
    #[serde(rename = "ROUND_COOLDOWN_MIN")]
    pub round_cooldown_min: u64,
    #[serde(rename = "COOLDOWN_GRACE_S")]
    pub cooldown_grace_s: u64,
    #[serde(rename = "ADMIN_PASSWORD")]
    pub admin_password: String,
    #[serde(rename = "DEBUG")]
    pub debug: bool,
    #[serde(rename = "EXTRA_SERVICES")]
    pub extra_services: Vec<BumpService>,
    #[serde(rename = "BUMP_STATE")]
    pub bump_state: serde_json::Map<String, serde_json::Value>,
    /// Bot IDs that are toggled OFF by the user
    #[serde(rename = "DISABLED_BOTS", default)]
    pub disabled_bots: Vec<String>,
    /// Additional selfbot tokens for round-robin humanizer rotation.
    #[serde(rename = "EXTRA_TOKENS", default)]
    pub extra_tokens: Vec<String>,
    /// Minimum seconds to wait between bumps (humanizer — default 60)
    #[serde(rename = "HUMAN_MIN_DELAY_S", default)]
    pub human_min_delay_s: u64,
    /// Extra random seconds added on top of min delay (humanizer jitter — default 90)
    #[serde(rename = "HUMAN_JITTER_S", default)]
    pub human_jitter_s: u64,
    /// Send random human-like vent messages in the channel
    #[serde(rename = "HUMAN_MESSAGES", default)]
    pub human_messages: bool,
    /// Minutes between random vent messages (default 60)
    #[serde(rename = "HUMAN_MSG_INTERVAL_MIN", default)]
    pub human_msg_interval_min: u64,

    // ── Gaussian jitter ────────────────────────────────────────────────────
    /// Minimum extra minutes added after base cooldown (default 5).
    #[serde(rename = "JITTER_MIN_MINUTES", default = "default_jitter_min")]
    pub jitter_min_minutes: f64,
    /// Maximum extra minutes added after base cooldown (default 20).
    #[serde(rename = "JITTER_MAX_MINUTES", default = "default_jitter_max")]
    pub jitter_max_minutes: f64,

    // ── quiet hours ────────────────────────────────────────────────────────
    /// Suppress bumps during configured UTC hour window (default false).
    #[serde(rename = "QUIET_HOURS_ENABLED", default)]
    pub quiet_hours_enabled: bool,
    /// UTC hour to start the quiet window (0–23, default 2).
    #[serde(rename = "QUIET_HOURS_START_UTC", default = "default_quiet_start")]
    pub quiet_hours_start_utc: u8,
    /// UTC hour to end the quiet window (0–23, default 8).
    #[serde(rename = "QUIET_HOURS_END_UTC", default = "default_quiet_end")]
    pub quiet_hours_end_utc: u8,

    // ── 24h random miss budget ─────────────────────────────────────────────
    /// Intentionally skip 1–3 scheduled bumps per 24h to avoid 100% robotic uptime.
    #[serde(rename = "RANDOM_MISS_ENABLED", default = "default_true")]
    pub random_miss_enabled: bool,
    #[serde(rename = "RANDOM_MISS_MIN_PER_DAY", default = "default_miss_min")]
    pub random_miss_min_per_day: u32,
    #[serde(rename = "RANDOM_MISS_MAX_PER_DAY", default = "default_miss_max")]
    pub random_miss_max_per_day: u32,

    // ── webhook alerts ─────────────────────────────────────────────────────
    /// Discord webhook URL for bump success / failure / miss notifications.
    #[serde(rename = "ALERT_WEBHOOK_URL", default)]
    pub alert_webhook_url: Option<String>,

    // ── presence rotation ──────────────────────────────────────────────────
    /// Rotate each account's Discord status + activity every ~2h (default true).
    #[serde(rename = "PRESENCE_ROTATION_ENABLED", default = "default_true")]
    pub presence_rotation_enabled: bool,
    /// Base rotation interval in minutes (default 120).
    #[serde(rename = "PRESENCE_ROTATION_MINUTES", default = "default_presence_minutes")]
    pub presence_rotation_minutes: u32,

    /// "raw" = manually-pasted user token (Authorization: <token>)
    /// "bearer" = OAuth2 access token (Authorization: Bearer <token>)
    #[serde(skip)]
    pub token_kind: String,
}

// ── defaults ───────────────────────────────────────────────────────────────────

fn default_jitter_min()       -> f64 { 5.0  }
fn default_jitter_max()       -> f64 { 20.0 }
fn default_quiet_start()      -> u8  { 2    }
fn default_quiet_end()        -> u8  { 8    }
fn default_true()             -> bool { true }
fn default_miss_min()         -> u32 { 1    }
fn default_miss_max()         -> u32 { 3    }
fn default_presence_minutes() -> u32 { 120  }

impl Default for Settings {
    fn default() -> Self {
        Self {
            user_token: std::env::var("USER_TOKEN").unwrap_or_default(),
            bump_channel_id: std::env::var("BUMP_CHANNEL_ID").unwrap_or_default(),
            guild_id: std::env::var("GUILD_ID").unwrap_or_default(),
            between_bumps_delay_s: std::env::var("BETWEEN_BUMPS_DELAY_S")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(8),
            round_cooldown_min: std::env::var("ROUND_COOLDOWN_MIN")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(120),
            cooldown_grace_s: std::env::var("COOLDOWN_GRACE_S")
                .ok().and_then(|v| v.parse().ok()).unwrap_or(15),
            admin_password: std::env::var("ADMIN_PASSWORD")
                .unwrap_or_else(|_| "Shubham@233".into()),
            debug: std::env::var("DEBUG").map(|v| v == "true").unwrap_or(false),
            extra_services: Vec::new(),
            bump_state: serde_json::Map::new(),
            disabled_bots: Vec::new(),
            token_kind: "raw".into(),
            extra_tokens: Vec::new(),
            human_min_delay_s: 60,
            human_jitter_s: 90,
            human_messages: true,
            human_msg_interval_min: 60,
            jitter_min_minutes: 5.0,
            jitter_max_minutes: 20.0,
            quiet_hours_enabled: false,
            quiet_hours_start_utc: 2,
            quiet_hours_end_utc: 8,
            random_miss_enabled: true,
            random_miss_min_per_day: 1,
            random_miss_max_per_day: 3,
            alert_webhook_url: std::env::var("ALERT_WEBHOOK_URL").ok(),
            presence_rotation_enabled: true,
            presence_rotation_minutes: 120,
        }
    }
}

// ── store ──────────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct SettingsStore {
    path: PathBuf,
    inner: Arc<RwLock<Settings>>,
}

impl SettingsStore {
    pub fn open(data_dir: &Path) -> Self {
        std::fs::create_dir_all(data_dir).ok();
        let path = data_dir.join("settings.json");
        let settings = if path.exists() {
            match std::fs::read_to_string(&path) {
                Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
                Err(_) => {
                    tracing::warn!("corrupt settings.json — resetting to env defaults");
                    Settings::default()
                }
            }
        } else {
            let defaults = Settings::default();
            Self::write_to_disk(&path, &defaults);
            defaults
        };
        Self {
            path,
            inner: Arc::new(RwLock::new(settings)),
        }
    }

    pub async fn load(&self) -> Settings {
        self.inner.read().await.clone()
    }

    pub async fn set_live_token(&self, token: String, kind: String) {
        let mut s = self.inner.write().await;
        s.user_token = token;
        s.token_kind = kind;
    }

    pub async fn save(&self, patch: SettingsPatch) {
        let mut s = self.inner.write().await;
        if let Some(v) = patch.user_token          { s.user_token = v; }
        if let Some(v) = patch.bump_channel_id     { s.bump_channel_id = v; }
        if let Some(v) = patch.guild_id            { s.guild_id = v; }
        if let Some(v) = patch.between_bumps_delay_s { s.between_bumps_delay_s = v; }
        if let Some(v) = patch.round_cooldown_min  { s.round_cooldown_min = v; }
        if let Some(v) = patch.cooldown_grace_s    { s.cooldown_grace_s = v; }
        if let Some(v) = patch.admin_password      { s.admin_password = v; }
        if let Some(v) = patch.debug               { s.debug = v; }
        if let Some(v) = patch.extra_services      { s.extra_services = v; }
        if let Some(v) = patch.bump_state          { s.bump_state = v; }
        if let Some(v) = patch.token_kind          { s.token_kind = v; }
        if let Some(v) = patch.extra_tokens        { s.extra_tokens = v; }
        if let Some(v) = patch.disabled_bots       { s.disabled_bots = v; }
        if let Some(v) = patch.human_min_delay_s   { s.human_min_delay_s = v; }
        if let Some(v) = patch.human_jitter_s      { s.human_jitter_s = v; }
        if let Some(v) = patch.human_messages      { s.human_messages = v; }
        if let Some(v) = patch.human_msg_interval_min { s.human_msg_interval_min = v; }
        if let Some(v) = patch.jitter_min_minutes  { s.jitter_min_minutes = v; }
        if let Some(v) = patch.jitter_max_minutes  { s.jitter_max_minutes = v; }
        if let Some(v) = patch.quiet_hours_enabled { s.quiet_hours_enabled = v; }
        if let Some(v) = patch.quiet_hours_start_utc { s.quiet_hours_start_utc = v; }
        if let Some(v) = patch.quiet_hours_end_utc { s.quiet_hours_end_utc = v; }
        if let Some(v) = patch.random_miss_enabled { s.random_miss_enabled = v; }
        if let Some(v) = patch.random_miss_min_per_day { s.random_miss_min_per_day = v; }
        if let Some(v) = patch.random_miss_max_per_day { s.random_miss_max_per_day = v; }
        if let Some(v) = patch.alert_webhook_url   { s.alert_webhook_url = Some(v); }
        if let Some(v) = patch.presence_rotation_enabled { s.presence_rotation_enabled = v; }
        if let Some(v) = patch.presence_rotation_minutes { s.presence_rotation_minutes = v; }
        Self::write_to_disk(&self.path, &s);
    }

    pub async fn patch_bump_state(&self, service_id: &str, state: serde_json::Value) {
        let mut s = self.inner.write().await;
        s.bump_state.insert(service_id.to_string(), state);
        Self::write_to_disk(&self.path, &s);
    }

    pub async fn get_bump_state(&self, service_id: &str) -> Option<serde_json::Value> {
        let s = self.inner.read().await;
        s.bump_state.get(service_id).cloned()
    }

    fn write_to_disk(path: &Path, settings: &Settings) {
        if let Ok(json) = serde_json::to_string_pretty(settings) {
            if let Err(e) = std::fs::write(path, json) {
                tracing::error!("failed to write settings: {e}");
            }
        }
    }
}

// ── patch ──────────────────────────────────────────────────────────────────────

#[derive(Debug, Default, Deserialize, Clone)]
pub struct SettingsPatch {
    pub user_token: Option<String>,
    pub bump_channel_id: Option<String>,
    pub guild_id: Option<String>,
    pub between_bumps_delay_s: Option<u64>,
    pub round_cooldown_min: Option<u64>,
    pub cooldown_grace_s: Option<u64>,
    pub admin_password: Option<String>,
    pub debug: Option<bool>,
    pub extra_services: Option<Vec<BumpService>>,
    pub bump_state: Option<serde_json::Map<String, serde_json::Value>>,
    pub token_kind: Option<String>,
    pub extra_tokens: Option<Vec<String>>,
    pub disabled_bots: Option<Vec<String>>,
    pub human_min_delay_s: Option<u64>,
    pub human_jitter_s: Option<u64>,
    pub human_messages: Option<bool>,
    pub human_msg_interval_min: Option<u64>,
    pub jitter_min_minutes: Option<f64>,
    pub jitter_max_minutes: Option<f64>,
    pub quiet_hours_enabled: Option<bool>,
    pub quiet_hours_start_utc: Option<u8>,
    pub quiet_hours_end_utc: Option<u8>,
    pub random_miss_enabled: Option<bool>,
    pub random_miss_min_per_day: Option<u32>,
    pub random_miss_max_per_day: Option<u32>,
    pub alert_webhook_url: Option<String>,
    pub presence_rotation_enabled: Option<bool>,
    pub presence_rotation_minutes: Option<u32>,
}
