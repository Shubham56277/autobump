//! Multi-server configuration — shared between CLI and web dashboard.
//! Stored in autobump_config.json next to the binary / in cwd.

use std::path::PathBuf;
use serde::{Deserialize, Serialize};
use crate::config::BumpService;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerProfile {
    pub id: String,
    pub name: String,
    pub token: String,
    #[serde(default)] pub extra_tokens: Vec<String>,
    pub bump_channel_id: String,
    pub guild_id: String,
    #[serde(default = "default_60")] pub human_min_delay_s: u64,
    #[serde(default = "default_90")] pub human_jitter_s: u64,
    #[serde(default = "default_true")] pub human_messages: bool,
    #[serde(default = "default_60")] pub human_msg_interval_min: u64,
    #[serde(default = "default_120")] pub round_cooldown_min: u64,
    #[serde(default)] pub disabled_bots: Vec<String>,
    #[serde(default)] pub extra_services: Vec<BumpService>,
}

fn default_60()  -> u64  { 60 }
fn default_90()  -> u64  { 90 }
fn default_120() -> u64  { 120 }
fn default_true()-> bool { true }

impl Default for ServerProfile {
    fn default() -> Self {
        Self {
            id: new_id(),
            name: String::new(),
            token: String::new(),
            extra_tokens: Vec::new(),
            bump_channel_id: String::new(),
            guild_id: String::new(),
            human_min_delay_s: 60,
            human_jitter_s: 90,
            human_messages: true,
            human_msg_interval_min: 60,
            round_cooldown_min: 120,
            disabled_bots: Vec::new(),
            extra_services: Vec::new(),
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct MultiConfig {
    pub servers: Vec<ServerProfile>,
}

impl MultiConfig {
    pub fn load(path: &PathBuf) -> Self {
        if path.exists() {
            if let Ok(text) = std::fs::read_to_string(path) {
                if let Ok(cfg) = serde_json::from_str::<MultiConfig>(&text) {
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self, path: &PathBuf) {
        if let Some(p) = path.parent() { std::fs::create_dir_all(p).ok(); }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            std::fs::write(path, json).ok();
        }
    }

    pub fn get(&self, id: &str) -> Option<&ServerProfile> {
        self.servers.iter().find(|s| s.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut ServerProfile> {
        self.servers.iter_mut().find(|s| s.id == id)
    }
}

pub fn config_path() -> PathBuf {
    std::env::current_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("autobump_config.json")
}

pub fn new_id() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("srv_{ts}")
}
