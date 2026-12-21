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
    WaitingGuildId   { server_name: String },
    WaitingChannelId { server_name: String, guild_id: String },
    WaitingConfirm   { server_name: String, guild_id: String, channel_id: String },
}

impl SetupPhase {
    pub fn is_expired(&self) -> bool {
        self.started.elapsed().as_secs() > 300 // 5 min timeout
    }
}

/// Load persisted setup state from disk.
pub fn load_setup(data_dir: &std::path::PathBuf) -> std::collections::HashMap<String, SetupPhase> {
    // For simplicity we don't persist the full state (Instant not serializable),
    // but we keep an active pending map. On restart, any pending setup is cleared —
    // user just runs the command again. The important state (settings) IS persisted.
    std::collections::HashMap::new()
}

// ── help text ──────────────────────────────────────────────────────────────────

const HELP_ALL: &str = "**AutoBump Commands**\n\
> Owner-only commands — only you and users you grant can run these.\n\
\n\
**Server Setup**\n\
`create server <name>` — guided setup wizard\n\
`set channel <id>` — set bump channel\n\
`set delay <s>` — humanizer min delay\n\
`set cooldown <min>` — round cooldown\n\
\n\
**Bumping**\n\
`start` — start bumping 24/7\n\
`stop` — pause bumping\n\
`status` — show current status\n\
`scan` — rescan bots in channel\n\
\n\
**Bot Management**\n\
`add bot <@mention or id>` — add bump bot\n\
`remove bot <@mention or id>` — remove bot\n\
`bots` — list all bots\n\
\n\
**Other**\n\
`ping` — check if bot is alive\n\
`info` — show server config\n\
`owner @user` — grant owner to user\n\
`servers` — list configured servers\n\
\n\
-# Type **@bot help <command>** for detailed info on any command.";

fn cmd_help(cmd: &str) -> &'static str {
    match cmd {
        "start" => "**Command: start**\nStart the bump loop — sends `/bump` to all configured bots every cooldown cycle.\n\n**Parameters:** none\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot start\nExample: @Queen`Diyaaa start\n```",
        "stop" => "**Command: stop**\nPause bumping. The bot stays online but won't send any bump commands.\n\n**Parameters:** none\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot stop\nExample: @Queen`Diyaaa stop\n```",
        "status" => "**Command: status**\nShow current bot status — running/stopped, active token count.\n\n**Parameters:** none\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot status\nExample: @Queen`Diyaaa status\n```",
        "scan" => "**Command: scan**\nClears the bot cache and rescans the guild for all bots that have a `/bump` command.\n\n**Parameters:** none\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot scan\nExample: @Queen`Diyaaa scan\n```",
        "add bot" | "add" => "**Command: add bot**\nAdd a bump bot to the rotation. Accepts a bot mention or raw bot ID.\n\n**Parameters:** `<@bot mention>` or `<bot id>`\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot add bot <@mention or id>\nExample: @Queen`Diyaaa add bot @DISBOARD\nExample: @Queen`Diyaaa add bot 302050872383242240\n```",
        "remove bot" | "remove" => "**Command: remove bot**\nRemove a bump bot from the rotation. Only works on custom-added bots (built-ins cannot be removed).\n\n**Parameters:** `<@bot mention>` or `<bot id>`\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot remove bot <@mention or id>\nExample: @Queen`Diyaaa remove bot @DISBOARD\n```",
        "set channel" | "channel" => "**Command: set channel**\nSet the bump channel where slash commands are sent. The channel must have all bump bots present.\n\n**Parameters:** `<channel id>`\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot set channel <id>\nExample: @Queen`Diyaaa set channel 1234567890\n```",
        "set delay" | "delay" => "**Command: set delay**\nSet the minimum delay between individual bot bumps. Combined with random jitter for human-like behavior.\n\n**Parameters:** `<seconds>`\n**Owner only:** yes\n**Recommended:** 60–120 seconds\n**Usage**\n```\nSyntax:  @bot set delay <seconds>\nExample: @Queen`Diyaaa set delay 90\n```",
        "set cooldown" | "cooldown" => "**Command: set cooldown**\nSet how long to wait after completing a full bump round before starting the next one.\n\n**Parameters:** `<minutes>`\n**Owner only:** yes\n**Default:** 120 minutes\n**Usage**\n```\nSyntax:  @bot set cooldown <minutes>\nExample: @Queen`Diyaaa set cooldown 120\n```",
        "owner" => "**Command: owner**\nGrant another user permission to run bot commands. The hardcoded owner always retains control.\n\n**Parameters:** `<@user mention>`\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot owner <@user>\nExample: @Queen`Diyaaa owner @YourFriend\n```",
        "create server" | "create" => "**Command: create server**\nStart the guided server setup wizard. The bot will ask for guild ID, channel ID, and token step by step.\n\n**Parameters:** `<server name>`\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot create server <name>\nExample: @Queen`Diyaaa create server Indian Hub\n```",
        "info" => "**Command: info**\nShow the current server configuration — channel, delay, cooldown, and token count.\n\n**Parameters:** none\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot info\nExample: @Queen`Diyaaa info\n```",
        "bots" => "**Command: bots**\nList all bump bots currently configured — name, ID, and whether built-in or custom.\n\n**Parameters:** none\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot bots\nExample: @Queen`Diyaaa bots\n```",
        "servers" => "**Command: servers**\nList all server profiles configured in this bot instance.\n\n**Parameters:** none\n**Owner only:** yes\n**Usage**\n```\nSyntax:  @bot servers\nExample: @Queen`Diyaaa servers\n```",
        "ping" => "**Command: ping**\nCheck if the bot is alive and responding.\n\n**Parameters:** none\n**Owner only:** no\n**Usage**\n```\nSyntax:  @bot ping\nExample: @Queen`Diyaaa ping\n```",
        _ => HELP_ALL,
    }
}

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
    HelpCmd(String),
    Ping,
    CreateServer(String), // replaces Setup
    Info,
    Start,
    Stop,
    Status,
    AddBot(String),
    RemoveBot(String),
    AddOwner(String),
    ListBots,
    ListServers,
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
        s if s.starts_with("help ") => Cmd::HelpCmd(rest["help ".len()..].trim().to_string()),
        "info"   => Cmd::Info,
        "start"  => Cmd::Start,
        "stop" | "pause" => Cmd::Stop,
        "status" => Cmd::Status,
        "bots" | "list bots" => Cmd::ListBots,
        "servers" | "list servers" => Cmd::ListServers,
        s if s.starts_with("add bot ") => {
            Cmd::AddBot(extract_id(rest["add bot ".len()..].trim()))
        }
        s if s.starts_with("add ") => Cmd::AddBot(extract_id(&rest[4..])),
        s if s.starts_with("remove bot ") => {
            Cmd::RemoveBot(extract_id(rest["remove bot ".len()..].trim()))
        }
        s if s.starts_with("remove ") => Cmd::RemoveBot(extract_id(&rest[7..])),
        s if s.starts_with("owner ") => Cmd::AddOwner(extract_id(&rest[6..])),
        s if s.starts_with("create server") => {
            let name = rest["create server".len()..].trim().to_string();
            Cmd::CreateServer(if name.is_empty() { "My Server".into() } else { name })
        }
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
        Cmd::Hello => reply(ctx, "**AutoBump** is online.\n-# Type `help` to see all commands, or `help <command>` for details on a specific one.").await,

        Cmd::Ping => reply(ctx, "-# pong").await,

        Cmd::Help => reply(ctx, HELP_ALL).await,

        Cmd::HelpCmd(cmd) => reply(ctx, cmd_help(&cmd.to_lowercase())).await,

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

        Cmd::CreateServer(name) => {
            ctx.setup.write().await.insert(from_user.to_string(), SetupPhase {
                step: SetupStep::WaitingGuildId { server_name: name.clone() },
                started: std::time::Instant::now(),
            });
            reply(ctx, &format!("-# creating '{name}'. send guild id")).await;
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

        Cmd::AddBot(raw) => {
            // Accept: plain snowflake ID, <@ID> mention, or bot name (lookup in discovered)
            let bot_id = if raw.len() >= 17 && raw.chars().all(|c| c.is_ascii_digit()) {
                raw.clone()
            } else {
                // Try to find by name in discovered bots cache
                let cache = ctx.data_dir.join("discovered_bots.json");
                let found = std::fs::read_to_string(&cache).ok()
                    .and_then(|t| serde_json::from_str::<Vec<serde_json::Value>>(&t).ok())
                    .and_then(|bots| {
                        bots.iter().find(|b| {
                            let name = b.get("name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
                            let id   = b.get("bot_id").and_then(|v| v.as_str()).unwrap_or("");
                            name.contains(&raw.to_lowercase()) || id == raw
                        }).and_then(|b| b.get("bot_id").and_then(|v| v.as_str()).map(str::to_string))
                    });
                match found {
                    Some(id) => id,
                    None => { reply(ctx, "-# bot not found. use the bot id (numbers only)").await; return; }
                }
            };

            if bot_id.len() < 17 { reply(ctx, "-# invalid bot id").await; return; }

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
                subcommand: None,
                base_cooldown_minutes: 120,
                success_patterns: vec!["bumped".into(), "successfully bumped".into(), "bump done".into()],
                cooldown_patterns: vec!["please wait".into(), "cooldown".into(), "try again".into()],
                cooldown_regex: None,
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

        Cmd::ListBots => {
            let cfg = ctx.store.load().await;
            let all = crate::config::all_services(&cfg.extra_services);
            let lines: Vec<String> = all.iter().map(|s| {
                let tag = if s.is_extra { "extra" } else { "built-in" };
                format!("-# {} | {} | {}", s.name, s.bot_id, tag)
            }).collect();
            if lines.is_empty() {
                reply(ctx, "-# no bots configured").await;
            } else {
                reply(ctx, &lines.join("\n")).await;
            }
        }

        Cmd::ListServers => {
            // Load CLI config to show all server profiles
            let config_path = ctx.data_dir.parent()
                .unwrap_or(ctx.data_dir)
                .join("autobump_config.json");
            let servers: Vec<String> = std::fs::read_to_string(&config_path).ok()
                .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
                .and_then(|v| v.get("servers").and_then(|s| s.as_array()).cloned())
                .unwrap_or_default()
                .iter()
                .map(|s| {
                    let name = s.get("name").and_then(|v| v.as_str()).unwrap_or("?");
                    let ch   = s.get("bump_channel_id").and_then(|v| v.as_str()).unwrap_or("?");
                    format!("-# {} | channel: {}", name, ch)
                })
                .collect();
            if servers.is_empty() {
                reply(ctx, "-# no servers configured yet").await;
            } else {
                reply(ctx, &servers.join("\n")).await;
            }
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
        reply(ctx, "-# setup timed out. say create server <name> to start again").await;
        return true;
    }

    let raw = content.trim();

    match phase.step.clone() {
        SetupStep::WaitingGuildId { server_name } => {
            let gid = extract_id(raw);
            if gid.len() < 17 || !gid.chars().all(|c| c.is_ascii_digit()) {
                // Auto-use the guild from the message if it looks wrong
                let resolved = if !guild_id.is_empty() { guild_id.to_string() } else {
                    reply(ctx, "-# that doesnt look right. send the guild id (numbers only)").await;
                    return true;
                };
                ctx.setup.write().await.insert(from_user.to_string(), SetupPhase {
                    step: SetupStep::WaitingChannelId { server_name, guild_id: resolved },
                    started: std::time::Instant::now(),
                });
                reply(ctx, "-# using this server guild id. now send bump channel id").await;
                return true;
            }
            ctx.setup.write().await.insert(from_user.to_string(), SetupPhase {
                step: SetupStep::WaitingChannelId { server_name, guild_id: gid },
                started: std::time::Instant::now(),
            });
            reply(ctx, "-# got it. now send bump channel id").await;
        }

        SetupStep::WaitingChannelId { server_name, guild_id: gid } => {
            // Accept channel mention <#ID> or raw ID
            let ch_id = if raw.starts_with("<#") && raw.ends_with('>') {
                raw[2..raw.len()-1].to_string()
            } else {
                raw.split_whitespace().next().unwrap_or("").to_string()
            };
            if ch_id.len() < 17 || !ch_id.chars().all(|c| c.is_ascii_digit()) {
                reply(ctx, "-# that doesnt look like a channel id. try again or mention #channel").await;
                return true;
            }
            ctx.setup.write().await.insert(from_user.to_string(), SetupPhase {
                step: SetupStep::WaitingConfirm {
                    server_name: server_name.clone(),
                    guild_id: gid.clone(),
                    channel_id: ch_id.clone(),
                },
                started: std::time::Instant::now(),
            });
            reply(ctx, &format!(
                "-# channel set to {ch_id}\n-# use default config? (60s delay, 120min cooldown) reply yes or no"
            )).await;
        }

        SetupStep::WaitingConfirm { server_name, guild_id: gid, channel_id } => {
            let ans = raw.to_lowercase();
            if ans.starts_with('y') || ans == "ok" || ans == "sure" {
                ctx.store.save(SettingsPatch {
                    bump_channel_id:    Some(channel_id.clone()),
                    guild_id:           Some(gid.clone()),
                    human_min_delay_s:  Some(60),
                    human_jitter_s:     Some(90),
                    round_cooldown_min: Some(120),
                    cooldown_grace_s:   Some(15),
                    human_messages:     Some(true),
                    ..Default::default()
                }).await;
                ctx.setup.write().await.remove(from_user);
                reply(ctx, &format!(
                    "-# done. '{}' configured\n-# channel: {channel_id} | delay: 60s | cooldown: 120min",
                    server_name
                )).await;
            } else {
                ctx.setup.write().await.remove(from_user);
                reply(ctx, "-# setup cancelled. settings unchanged").await;
            }
        }
    }

    true
}

/// Reply to a message. Rich messages (containing ** or ```) are sent as-is.
/// Short single-line replies keep the -# subtext prefix.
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
    ctx.client.send_message_payload(&url, payload).await.ok();
}
