//! Discord presence rotation — builds op:3 STATUS_UPDATE gateway payloads.
//!
//! Each account gets a distinct status (online/idle/dnd) and activity profile
//! so a pool of tokens never looks like a fleet of identical bots.

use rand::Rng;
use serde_json::json;
use tokio_tungstenite::tungstenite::Message as WsMessage;

// ── status modes ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PresenceMode {
    Online,
    Idle,
    Dnd,
}

impl PresenceMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Idle   => "idle",
            Self::Dnd    => "dnd",
        }
    }

    pub const ALL: [Self; 3] = [Self::Online, Self::Idle, Self::Dnd];
}

// ── activity profiles ─────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
pub struct ActivityProfile {
    pub key:           &'static str,
    /// Gateway activity type: 0=PLAYING 2=LISTENING 3=WATCHING 4=CUSTOM 255=NONE
    pub activity_type: u8,
    pub name:          Option<&'static str>,
    pub display:       &'static str,
    pub allowed_modes: &'static [PresenceMode],
}

use PresenceMode::{Dnd, Idle, Online};

pub static PROFILES: &[ActivityProfile] = &[
    ActivityProfile { key: "none",          activity_type: 255, name: None,                       display: "No Activity",                allowed_modes: &[Online, Idle, Dnd] },
    ActivityProfile { key: "chill",         activity_type: 4,   name: Some("☕ chilling"),          display: "Custom: chilling",           allowed_modes: &[Online, Idle] },
    ActivityProfile { key: "afk",           activity_type: 4,   name: Some("💤 stepped away"),     display: "Custom: stepped away",       allowed_modes: &[Idle] },
    ActivityProfile { key: "studying",      activity_type: 4,   name: Some("📚 studying"),         display: "Custom: studying",           allowed_modes: &[Dnd, Online] },
    ActivityProfile { key: "focusing",      activity_type: 4,   name: Some("Focusing"),            display: "Custom: Focusing",           allowed_modes: &[Dnd] },
    ActivityProfile { key: "vibing",        activity_type: 4,   name: Some("🎧 vibing"),           display: "Custom: vibing",             allowed_modes: &[Online, Idle] },
    ActivityProfile { key: "spotify",       activity_type: 2,   name: Some("Spotify"),             display: "Listening to Spotify",       allowed_modes: &[Online, Idle, Dnd] },
    ActivityProfile { key: "ytm",           activity_type: 2,   name: Some("YouTube Music"),       display: "Listening to YouTube Music", allowed_modes: &[Online, Idle, Dnd] },
    ActivityProfile { key: "soundcloud",    activity_type: 2,   name: Some("SoundCloud"),          display: "Listening to SoundCloud",    allowed_modes: &[Online, Idle] },
    ActivityProfile { key: "youtube",       activity_type: 3,   name: Some("YouTube"),             display: "Watching YouTube",           allowed_modes: &[Online, Idle] },
    ActivityProfile { key: "twitch",        activity_type: 3,   name: Some("Twitch"),              display: "Watching Twitch",            allowed_modes: &[Online, Idle] },
    ActivityProfile { key: "vscode",        activity_type: 0,   name: Some("Visual Studio Code"),  display: "Playing Visual Studio Code", allowed_modes: &[Online, Dnd] },
    ActivityProfile { key: "minecraft",     activity_type: 0,   name: Some("Minecraft"),           display: "Playing Minecraft",          allowed_modes: &[Online, Dnd] },
    ActivityProfile { key: "valorant",      activity_type: 0,   name: Some("VALORANT"),            display: "Playing VALORANT",           allowed_modes: &[Online, Dnd] },
    ActivityProfile { key: "cs2",           activity_type: 0,   name: Some("Counter-Strike 2"),    display: "Playing Counter-Strike 2",   allowed_modes: &[Online, Dnd] },
    ActivityProfile { key: "gta5",          activity_type: 0,   name: Some("Grand Theft Auto V"),  display: "Playing GTA V",              allowed_modes: &[Online, Dnd] },
    ActivityProfile { key: "rocketleague",  activity_type: 0,   name: Some("Rocket League"),       display: "Playing Rocket League",      allowed_modes: &[Online, Dnd] },
];

// ── selection ─────────────────────────────────────────────────────────────────

/// Pick a distinct (mode, profile) pair for one account.
///
/// `used_modes` / `used_keys` describe what other concurrent accounts already have.
/// `prev_mode` / `prev_key` describe what this account had last time.
pub fn pick_distinct_presence(
    used_modes: &[PresenceMode],
    used_keys: &[&str],
    prev_mode: Option<PresenceMode>,
    prev_key: Option<&str>,
) -> (&'static ActivityProfile, PresenceMode) {
    let mut rng = rand::thread_rng();

    // Score each status mode — penalise overuse and same-as-previous
    let mut mode_scores: Vec<(PresenceMode, u32)> = PresenceMode::ALL
        .iter()
        .map(|&m| {
            let used = used_modes.iter().filter(|&&u| u == m).count() as u32;
            let repeat = u32::from(prev_mode == Some(m));
            let score = used * 100 + repeat * 180 + rng.gen_range(0..5);
            (m, score)
        })
        .collect();
    mode_scores.sort_by_key(|(_, s)| *s);
    let chosen_mode = mode_scores[0].0;

    // Score activities compatible with chosen mode
    let compatible: Vec<&ActivityProfile> = PROFILES
        .iter()
        .filter(|p| p.allowed_modes.contains(&chosen_mode))
        .collect();

    let mut act_scores: Vec<(&&ActivityProfile, u32)> = compatible
        .iter()
        .map(|p| {
            let reuse = u32::from(used_keys.contains(&p.key)) * 1_000;
            let repeat = u32::from(prev_key == Some(p.key)) * 200;
            let score = reuse + repeat + rng.gen_range(0..15);
            (p, score)
        })
        .collect();
    act_scores.sort_by_key(|(_, s)| *s);

    let profile = act_scores.first().map_or(&PROFILES[0], |(p, _)| *p);
    (profile, chosen_mode)
}

// ── payload builder ───────────────────────────────────────────────────────────

/// Build a gateway op:3 STATUS_UPDATE WebSocket message.
pub fn build_presence_payload(mode: PresenceMode, profile: &ActivityProfile) -> WsMessage {
    let activities = if profile.activity_type == 255 || profile.name.is_none() {
        json!([])
    } else {
        json!([{
            "name": profile.name.unwrap_or(""),
            "type": profile.activity_type
        }])
    };

    let payload = json!({
        "op": 3,
        "d": {
            "since":      serde_json::Value::Null,
            "activities": activities,
            "status":     mode.as_str(),
            "afk":        mode == PresenceMode::Idle
        }
    });

    WsMessage::Text(payload.to_string().into())
}
