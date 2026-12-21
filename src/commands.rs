//! Discord command handler for the selfbot.
//!
//! Commands are triggered by mentioning the bot's user ID in any channel.
//! Only owners can run commands. The hardcoded owner is always an owner.
//!
//! Reply format: -# <short text>  (Discord subtext — small, clean, no emojis)
//!
//! Supported commands:
//!   @bot                       → hey, what can i help you with
//!   @bot help                  → lists commands
//!   @bot start                 → start bumping
//!   @bot stop                  → stop bumping
//!   @bot status                → running status
//!   @bot add @BotName          → add bump bot by mention
//!   @bot remove @BotName       → remove bump bot
//!   @bot scan                  → rescan guild for bump bots
//!   @bot owner @User           → grant owner to user

use std::path::PathBuf;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::RwLock;

use crate::discord::DiscordClient;
use crate::settings::{SettingsPatch, SettingsStore};
use crate::config::BumpService;

// ── setup wizard state ─────────────────────────────────────────────────────────

pub type SetupState = Arc<tokio::sync::RwLock<std::collections::HashMap<String, SetupPhase>>>;

#[derive(Debug, Clone)]
pub struct SetupPhase {
    pub step: SetupStep,
    pub started: std::time::Instant,
}

#[derive(Debug, Clone, PartialEq)]
pub enum SetupStep {
    WaitingChannelId,
}

impl SetupPhase {
    pub fn is_expired(&self) -> bool {
        self.started.elapsed().as_secs() > 120
    }
}

// ── owner management ───────────────────────────────────────────────────────────

/// The permanent hardcoded owner — always has permission regardless of DB.
pub const HARDCODED_OWNER: &str = "219588722939789315";

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OwnerList {
    pub owners: Vec<String>,
}

impl OwnerList {
    pub fn load(data_dir: &PathBuf) -> Self {
        let path = data_dir.join("owners.json");
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(list) = serde_json::from_str::<OwnerList>(&text) {
                return list;
            }
        }
        Self { owners: vec![HARDCODED_OWNER.to_string()] }
    }

    pub fn save(&self, data_dir: &PathBuf) {
        let path = data_dir.join("owners.json");
        if let Ok(json) = serde_json::to_string_pretty(self) {
            std::fs::write(path, json).ok();
        }
    }

    pub fn is_owner(&self, user_id: &str) -> bool {
        user_id == HARDCODED_OWNER || self.owners.contains(&user_id.to_string())
    }

    pub fn add(&mut self, user_id: &str) {
        if !self.is_owner(user_id) {
            self.owners.push(user_id.to_string());
        }
    }
}

// ── bump run control ───────────────────────────────────────────────────────────

/// Sent on the control channel to start/stop the bump loop.
#[derive(Debug, Clone, PartialEq)]
pub enum BumpControl {
    Start,
    Stop,
}

// ── command parsing ────────────────────────────────────────────────────────────

#[derive(Debug)]
pub enum Cmd {
    Hello,
    Help,
    Ping,
    Setup,
    Info,
    Start,
    Stop,
    Status,
    AddBot(String),
    RemoveBot(String),
    AddOwner(String),
    Scan,
    SetChannel(String),
    SetDelay(u64),
    SetCooldown(u64),
    Unknown(String),
}

/// Parse a message content and return a Cmd if it starts with a mention of bot_id.
pub fn parse(content: &str, bot_id: &str) -> Option<Cmd> {
    // Discord mentions can be <@ID> or <@!ID>
    let m1 = format!("<@{bot_id}>");
    let m2 = format!("<@!{bot_id}>");

    let rest = if let Some(r) = content.strip_prefix(&m1) {
        r.trim()
    } else if let Some(r) = content.strip_prefix(&m2) {
        r.trim()
    } else {
        return None;
    };

    Some(match_cmd(rest))
}

fn match_cmd(rest: &str) -> Cmd {
    let lower = rest.to_lowercase();
    let lower = lower.trim();

    match lower {
        "" | "hello" | "hi" | "hey" => Cmd::Hello,
        "help"   => Cmd::Help,
        "ping"   => Cmd::Ping,
        "setup"  => Cmd::Setup,
        "info"   => Cmd::Info,
        "start"  => Cmd::Start,
        "stop" | "pause" => Cmd::Stop,
        "status" => Cmd::Status,
        "scan"   => Cmd::Scan,
        s if s.starts_with("add ") => Cmd::AddBot(extract_id(&rest[4..])),
        s if s.starts_with("remove ") => Cmd::RemoveBot(extract_id(&rest[7..])),
        s if s.starts_with("owner ") => Cmd::AddOwner(extract_id(&rest[6..])),
        s if s.starts_with("set channel ") => {
            Cmd::SetChannel(extract_id(&rest["set channel ".len()..]))
        }
        s if s.starts_with("set delay ") => {
            let n = rest["set delay ".len()..].trim().parse().unwrap_or(60);
            Cmd::SetDelay(n)
        }
        s if s.starts_with("set cooldown ") => {
            let n = rest["set cooldown ".len()..].trim().parse().unwrap_or(120);
            Cmd::SetCooldown(n)
        }
        _ => Cmd::Unknown(rest.to_string()),
    }
}

/// Extract a user/bot ID from a mention like <@123>, <@!123>, or plain 123.
pub fn extract_id(s: &str) -> String {
    let s = s.trim();
    if s.starts_with("<@!") && s.ends_with('>') {
        s[3..s.len()-1].to_string()
    } else if s.starts_with("<@") && s.ends_with('>') {
        s[2..s.len()-1].to_string()
    } else {
        // Strip any trailing text after a space (mention + name fallback)
        s.split_whitespace().next().unwrap_or("").to_string()
    }
}

// ── command executor ───────────────────────────────────────────────────────────

pub struct CommandContext<'a> {
    pub data_dir:    &'a PathBuf,
    pub store:       &'a SettingsStore,
    pub client:      &'a DiscordClient,
    pub channel_id:  &'a str,
    pub msg_id:      &'a str,
    pub guild_id:    &'a str,   // guild where message was sent — no need to ask user
    pub bump_ctrl:   &'a tokio::sync::watch::Sender<BumpControl>,
    pub is_running:  bool,
    pub setup:       SetupState,
}

pub async fn execute(cmd: Cmd, from_user: &str, ctx: &CommandContext<'_>) {
    let owners = OwnerList::load(ctx.data_dir);
    if !owners.is_owner(from_user) {
        reply(ctx, "-# no permission").await;
        return;
    }

    match cmd {
        Cmd::Hello => reply(ctx, "-# hey, what can i help you with").await,

        Cmd::Ping => reply(ctx, "-# pong").await,

        Cmd::Help => reply(ctx,
            "-# setup | ping | info | start | stop | status | scan\
             \n-# add @bot | remove @bot | owner @user\
             \n-# set channel <id> | set delay <s> | set cooldown <min>"
        ).await,

        Cmd::Info => {
            let cfg = ctx.store.load().await;
            let status = if ctx.is_running { "running" } else { "stopped" };
            let tokens = 1 + cfg.extra_tokens.len();
            reply(ctx, &format!(
                "-# status: {status}\n-# channel: {}\n-# delay: {}s + {}s jitter\n-# cooldown: {}min\n-# tokens: {tokens}",
                cfg.bump_channel_id,
                cfg.human_min_delay_s,
                cfg.human_jitter_s,
                cfg.round_cooldown_min,
            )).await;
        }

        Cmd::Setup => {
            // Start wizard — ask for channel ID
            ctx.setup.write().await.insert(from_user.to_string(), SetupPhase {
                step: SetupStep::WaitingChannelId,
                started: std::time::Instant::now(),
            });
            reply(ctx, "-# send bump channel id").await;
        }

        Cmd::Start => {
            ctx.bump_ctrl.send(BumpControl::Start).ok();
            reply(ctx, "-# starting").await;
        }

        Cmd::Stop => {
            ctx.bump_ctrl.send(BumpControl::Stop).ok();
            reply(ctx, "-# stopped").await;
        }

        Cmd::Status => {
            let cfg = ctx.store.load().await;
            let status = if ctx.is_running { "running" } else { "stopped" };
            let tokens = 1 + cfg.extra_tokens.len();
            reply(ctx, &format!("-# {status} | {tokens} token(s)")).await;
        }

        Cmd::SetChannel(ch_id) => {
            if ch_id.len() < 17 {
                reply(ctx, "-# invalid channel id").await;
                return;
            }
            // Auto-use guild from the message
            ctx.store.save(SettingsPatch {
                bump_channel_id: Some(ch_id.clone()),
                guild_id: Some(ctx.guild_id.to_string()),
                ..Default::default()
            }).await;
            reply(ctx, &format!("-# done. channel set to {ch_id}")).await;
        }

        Cmd::SetDelay(secs) => {
            ctx.store.save(SettingsPatch {
                human_min_delay_s: Some(secs.max(10)),
                ..Default::default()
            }).await;
            reply(ctx, &format!("-# delay set to {secs}s")).await;
        }

        Cmd::SetCooldown(mins) => {
            ctx.store.save(SettingsPatch {
                round_cooldown_min: Some(mins.max(30)),
                ..Default::default()
            }).await;
            reply(ctx, &format!("-# cooldown set to {mins}min")).await;
        }

        Cmd::AddBot(bot_id) => {
            if bot_id.is_empty() || bot_id.len() < 17 {
                reply(ctx, "-# invalid bot id").await;
                return;
            }
            let cfg = ctx.store.load().await;
            let all = crate::config::all_services(&cfg.extra_services);
            if all.iter().any(|s| s.bot_id == bot_id) {
                reply(ctx, "-# already in list").await;
                return;
            }
            let name = ctx.client.fetch_username(&bot_id).await
                .unwrap_or_else(|_| format!("Bot {bot_id}"));
            let mut extras = cfg.extra_services.clone();
            extras.push(BumpService {
                id: format!("extra_{bot_id}"),
                name: name.clone(),
                bot_id: bot_id.clone(),
                command: "bump".into(),
                success_patterns: vec!["bumped".into(), "successfully bumped".into()],
                cooldown_patterns: vec!["please wait".into(), "cooldown".into(), "try again".into()],
                is_extra: true,
            });
            ctx.store.save(SettingsPatch { extra_services: Some(extras), ..Default::default() }).await;
            reply(ctx, &format!("-# added {name}")).await;
        }

        Cmd::RemoveBot(bot_id) => {
            if bot_id.is_empty() { reply(ctx, "-# invalid bot id").await; return; }
            let static_ids: std::collections::HashSet<String> =
                crate::config::static_services().iter().map(|s| s.bot_id.clone()).collect();
            if static_ids.contains(&bot_id) {
                reply(ctx, "-# cant remove built-in bot").await;
                return;
            }
            let cfg = ctx.store.load().await;
            let extras: Vec<_> = cfg.extra_services.into_iter()
                .filter(|s| s.bot_id != bot_id).collect();
            ctx.store.save(SettingsPatch { extra_services: Some(extras), ..Default::default() }).await;
            reply(ctx, "-# removed").await;
        }

        Cmd::AddOwner(user_id) => {
            if user_id.is_empty() { reply(ctx, "-# invalid user id").await; return; }
            let mut owners = OwnerList::load(ctx.data_dir);
            owners.add(&user_id);
            owners.save(ctx.data_dir);
            reply(ctx, "-# done").await;
        }

        Cmd::Scan => {
            std::fs::remove_file(ctx.data_dir.join("discovered_bots.json")).ok();
            reply(ctx, "-# cache cleared, rescanning on next round").await;
        }

        Cmd::Unknown(s) => {
            if !s.is_empty() {
                reply(ctx, "-# unknown command. try help").await;
            }
        }
    }
}

/// Handle a non-mention message — check if user is in a setup wizard step.
pub async fn handle_setup_reply(
    content: &str,
    from_user: &str,
    guild_id: &str,
    ctx: &CommandContext<'_>,
) -> bool {
    let phase = {
        let map = ctx.setup.read().await;
        map.get(from_user).cloned()
    };

    let Some(phase) = phase else { return false; };
    if phase.is_expired() {
        ctx.setup.write().await.remove(from_user);
        reply(ctx, "-# setup timed out. say setup to start again").await;
        return true;
    }

    match phase.step {
        SetupStep::WaitingChannelId => {
            // Extract first token — could be a plain ID or a channel mention <#ID>
            let raw = content.trim();
            let ch_id = if raw.starts_with("<#") && raw.ends_with('>') {
                raw[2..raw.len()-1].to_string()
            } else {
                raw.split_whitespace().next().unwrap_or("").to_string()
            };

            if ch_id.len() < 17 || !ch_id.chars().all(|c| c.is_ascii_digit()) {
                reply(ctx, "-# that doesnt look like a channel id. try again or mention #channel").await;
                return true;
            }

            // Save channel + auto-detect guild from message
            ctx.store.save(SettingsPatch {
                bump_channel_id: Some(ch_id.clone()),
                guild_id: Some(guild_id.to_string()),
                ..Default::default()
            }).await;

            ctx.setup.write().await.remove(from_user);
            reply(ctx, &format!("-# done. bump channel set to {ch_id}")).await;
            true
        }
    }
}

/// Reply to a message with Discord's message reference (threads the reply).
async fn reply(ctx: &CommandContext<'_>, text: &str) {
    let payload = serde_json::json!({
        "content": text,
        "message_reference": {
            "message_id": ctx.msg_id,
            "channel_id": ctx.channel_id,
            "fail_if_not_exists": false
        }
    });
    let url = format!("https://discord.com/api/v10/channels/{}/messages", ctx.channel_id);
    // Use the client's internal http — we re-use send_message for simplicity
    ctx.client.send_message_payload(&url, payload).await.ok();
}
