//! Runtime-writable settings store.
//!
//! Values persist in `data/settings.json` so the admin dashboard can update
//! them without a process restart. The bot reads settings on each round start.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;

use crate::config::BumpService;

/// Persisted settings shape — matches the Node version exactly.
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
    /// Combined with user_token for a full pool: [user_token, extra_tokens...]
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
    /// "raw" = manually-pasted user token (Authorization: <token>)
    /// "bearer" = OAuth2 access token (Authorization: Bearer <token>)
    /// skip_serializing keeps it out of settings.json — only lives in-memory when from keyring.
    #[serde(skip)]
    pub token_kind: String,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            user_token: std::env::var("USER_TOKEN").unwrap_or_default(),
            bump_channel_id: std::env::var("BUMP_CHANNEL_ID").unwrap_or_default(),
            guild_id: std::env::var("GUILD_ID").unwrap_or_default(),
            between_bumps_delay_s: std::env::var("BETWEEN_BUMPS_DELAY_S")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(8),
            round_cooldown_min: std::env::var("ROUND_COOLDOWN_MIN")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(120),
            cooldown_grace_s: std::env::var("COOLDOWN_GRACE_S")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(15),
            admin_password: std::env::var("ADMIN_PASSWORD")
                .unwrap_or_else(|_| "Shubham@233".into()),
            debug: std::env::var("DEBUG")
                .map(|v| v == "true")
                .unwrap_or(false),
            extra_services: Vec::new(),
            bump_state: serde_json::Map::new(),
            disabled_bots: Vec::new(),
            token_kind: "raw".into(),
            extra_tokens: Vec::new(),
            human_min_delay_s: 60,
            human_jitter_s: 90,
            human_messages: true,
            human_msg_interval_min: 60,
        }
    }
}

/// Thread-safe handle to the settings file.
#[derive(Clone)]
pub struct SettingsStore {
    path: PathBuf,
    inner: Arc<RwLock<Settings>>,
}

impl SettingsStore {
    /// Load from disk or create with env defaults.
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

    /// Read current settings (cloned snapshot).
    pub async fn load(&self) -> Settings {
        self.inner.read().await.clone()
    }

    /// Set active Discord token in memory only — never written to disk.
    /// Used when the token originates from the OS keyring (OAuth2 flow).
    pub async fn set_live_token(&self, token: String, kind: String) {
        let mut s = self.inner.write().await;
        s.user_token = token;
        s.token_kind = kind;
        // intentionally no write_to_disk call
    }

    /// Merge partial updates and persist.
    pub async fn save(&self, patch: SettingsPatch) {
        let mut s = self.inner.write().await;
        if let Some(v) = patch.user_token {
            s.user_token = v;
        }
        if let Some(v) = patch.bump_channel_id {
            s.bump_channel_id = v;
        }
        if let Some(v) = patch.guild_id {
            s.guild_id = v;
        }
        if let Some(v) = patch.between_bumps_delay_s {
            s.between_bumps_delay_s = v;
        }
        if let Some(v) = patch.round_cooldown_min {
            s.round_cooldown_min = v;
        }
        if let Some(v) = patch.cooldown_grace_s {
            s.cooldown_grace_s = v;
        }
        if let Some(v) = patch.admin_password {
            s.admin_password = v;
        }
        if let Some(v) = patch.debug {
            s.debug = v;
        }
        if let Some(v) = patch.extra_services {
            s.extra_services = v;
        }
        if let Some(v) = patch.bump_state {
            s.bump_state = v;
        }
        if let Some(v) = patch.token_kind {
            s.token_kind = v;
        }
        if let Some(v) = patch.extra_tokens {
            s.extra_tokens = v;
        }
        if let Some(v) = patch.disabled_bots {
            s.disabled_bots = v;
        }
        if let Some(v) = patch.human_min_delay_s {
            s.human_min_delay_s = v;
        }
        if let Some(v) = patch.human_jitter_s {
            s.human_jitter_s = v;
        }
        if let Some(v) = patch.human_messages {
            s.human_messages = v;
        }
        if let Some(v) = patch.human_msg_interval_min {
            s.human_msg_interval_min = v;
        }
        Self::write_to_disk(&self.path, &s);
    }

    /// Direct write for bump state updates (hot path).
    pub async fn patch_bump_state(&self, service_id: &str, state: serde_json::Value) {
        let mut s = self.inner.write().await;
        s.bump_state
            .insert(service_id.to_string(), state);
        Self::write_to_disk(&self.path, &s);
    }

    /// Read bump state for one service.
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

/// Partial update — `None` fields are left unchanged.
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
    /// When Some("raw"), the saved token is a raw user token and kind is persisted.
    /// Never set to "bearer" via this path — bearer tokens go through set_live_token.
    pub token_kind: Option<String>,
    pub extra_tokens: Option<Vec<String>>,
    pub disabled_bots: Option<Vec<String>>,
    pub human_min_delay_s: Option<u64>,
    pub human_jitter_s: Option<u64>,
    pub human_messages: Option<bool>,
    pub human_msg_interval_min: Option<u64>,
}
