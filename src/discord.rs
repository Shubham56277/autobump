//! Discord selfbot client — gateway websocket + REST API.
//!
//! Connects as a user account, listens for messages, and sends slash commands
//! via the interactions endpoint. No bot-library dependency.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::sync::{RwLock, mpsc};
use tokio::time::{self, Instant};
use tokio_tungstenite::tungstenite::Message as WsMessage;

// ── constants ──────────────────────────────────────────────────────────────────

const GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json&compress=zlib-stream";
const API_BASE:    &str = "https://discord.com/api/v10";

/// Chrome 131 user-agent string — keep current with Discord's client validator
const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) \
     AppleWebKit/537.36 (KHTML, like Gecko) \
     Chrome/131.0.0.0 Safari/537.36";

// ── zlib-stream decompressor ───────────────────────────────────────────────────

/// Maintains a single zlib decompression stream across all gateway frames.
/// Discord uses one continuous zlib stream per connection — the decompressor
/// state (sliding window dictionary) MUST be preserved between messages.
/// Never reset the Decompress object mid-connection.
struct ZlibStream {
    d: flate2::Decompress,
    /// All compressed bytes received since connection start.
    /// We use d.total_in() as a logical read cursor.
    all_in: Vec<u8>,
    /// Byte offset in all_in where the current (incomplete) message starts.
    msg_start: usize,
}

impl ZlibStream {
    fn new() -> Self {
        Self {
            d: flate2::Decompress::new(true),
            all_in: Vec::with_capacity(65_536),
            msg_start: 0,
        }
    }

    /// Feed bytes from a WebSocket Binary frame.
    /// Returns the decompressed JSON string when a complete message is ready
    /// (i.e., the flush marker 0x00 0x00 0xFF 0xFF appears at the end).
    fn push(&mut self, data: &[u8]) -> Option<String> {
        self.all_in.extend_from_slice(data);
        let len = self.all_in.len();
        if len < 4 { return None; }
        // Discord terminates every zlib-stream message with this flush marker
        if self.all_in[len - 4..] != [0x00, 0x00, 0xff, 0xff] { return None; }

        let compressed = &self.all_in[self.msg_start..];
        if compressed.is_empty() { return None; }

        let mut output = vec![0u8; (compressed.len() * 8).max(4096)];
        let mut src = 0usize; // bytes consumed from compressed
        let mut dst = 0usize; // bytes written to output

        loop {
            if src >= compressed.len() { break; }
            if dst >= output.len() { output.resize(output.len() * 2, 0); }

            let prev_in  = self.d.total_in()  as usize;
            let prev_out = self.d.total_out() as usize;

            let status = self.d.decompress(
                &compressed[src..],
                &mut output[dst..],
                flate2::FlushDecompress::Sync,
            );

            let consumed = self.d.total_in()  as usize - prev_in;
            let produced  = self.d.total_out() as usize - prev_out;
            src += consumed;
            dst += produced;

            match status {
                Ok(flate2::Status::StreamEnd) => break,
                Ok(flate2::Status::BufError)  => { output.resize(output.len() * 2, 0); }
                Ok(flate2::Status::Ok) => {
                    if consumed == 0 && produced == 0 { break; } // no progress guard
                }
                Err(e) => {
                    tracing::error!("zlib-stream decompress: {e}");
                    return None;
                }
            }
        }

        output.truncate(dst);
        self.msg_start = self.all_in.len(); // advance past this message
        String::from_utf8(output).ok()
    }
}

/// Base64-encoded JSON sent as X-Super-Properties — Discord validates this on interactions
fn super_properties() -> String {
    let props = serde_json::json!({
        "os": "Windows",
        "browser": "Chrome",
        "device": "",
        "system_locale": "en-US",
        "browser_user_agent": USER_AGENT,
        "browser_version": "131.0.0.0",
        "os_version": "10",
        "referrer": "",
        "referring_domain": "",
        "referrer_current": "",
        "referring_domain_current": "",
        "release_channel": "stable",
        "client_build_number": 364780,
        "client_event_source": null
    });
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(props.to_string())
}

// ── public types ───────────────────────────────────────────────────────────────

/// A message received from the gateway relevant to bump detection.
#[derive(Debug, Clone)]
pub struct IncomingMessage {
    pub channel_id: String,
    pub author_id: String,
    pub raw: Value,
}

/// Cached slash-command metadata for a (bot_id, command_name) pair.
#[derive(Debug, Clone)]
struct CachedCommand {
    id: String,
    version: String,
    application_id: String,
    name: String,
}

/// Shared connection state.
struct GatewayState {
    session_id: Option<String>,
    sequence: Option<u64>,
    guild_id: Option<String>,
    /// The bot's own user ID — set when READY fires.
    pub own_id: Option<String>,
}

// ── discord client ─────────────────────────────────────────────────────────────

/// Full-featured selfbot client.
#[derive(Clone)]
pub struct DiscordClient {
    token: String,
    /// "raw" → Authorization: <token>  |  "bearer" → Authorization: Bearer <token>
    token_kind: String,
    channel_id: String,
    http: reqwest::Client,
    command_cache: Arc<RwLock<HashMap<String, CachedCommand>>>,
    gateway_state: Arc<RwLock<GatewayState>>,
    /// Outbound gateway message channel — set once HELLO is received.
    /// Used to send op:3 presence updates from outside the gateway loop.
    pub gw_write_tx: Arc<tokio::sync::Mutex<Option<tokio::sync::mpsc::UnboundedSender<WsMessage>>>>,
}

impl DiscordClient {
    pub fn new(token: &str, token_kind: &str, channel_id: &str, guild_id: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("failed to build HTTP client");
        Self {
            token: token.to_string(),
            token_kind: token_kind.to_string(),
            channel_id: channel_id.to_string(),
            http,
            command_cache: Arc::new(RwLock::new(HashMap::new())),
            gateway_state: Arc::new(RwLock::new(GatewayState {
                session_id: None,
                sequence: None,
                guild_id: if guild_id.is_empty() { None } else { Some(guild_id.to_string()) },
                own_id: None,
            })),
            gw_write_tx: Arc::new(tokio::sync::Mutex::new(None)),
        }
    }

    /// Create a lightweight client for sending interactions only (no gateway).
    /// Uses a pre-provided session_id from an active gateway session.
    pub fn new_for_interaction(token: &str, channel_id: &str, guild_id: &str, session_id: &str) -> Self {
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("http client");
        Self {
            token: token.to_string(),
            token_kind: "raw".to_string(),
            channel_id: channel_id.to_string(),
            http,
            command_cache: Arc::new(RwLock::new(HashMap::new())),
            gw_write_tx: Arc::new(tokio::sync::Mutex::new(None)),
            gateway_state: Arc::new(RwLock::new(GatewayState {
                session_id: Some(session_id.to_string()),
                sequence: None,
                guild_id: if guild_id.is_empty() { None } else { Some(guild_id.to_string()) },
                own_id: None,
            })),
        }
    }

    /// Get the current gateway session_id (after READY).
    pub async fn get_session_id(&self) -> Option<String> {
        self.gateway_state.read().await.session_id.clone()
    }
    fn auth_value(&self) -> String {
        if self.token_kind == "bearer" {
            format!("Bearer {}", self.token)
        } else {
            self.token.clone()
        }
    }

    /// Gateway IDENTIFY token field — same value as auth header.
    fn gateway_token(&self) -> String {
        self.auth_value()
    }

    // ── gateway ────────────────────────────────────────────────────────────────

    /// Connect to the Discord gateway and forward messages from the bump channel.
    /// Returns a receiver for incoming bot messages. Runs until the connection drops.
    pub async fn connect_gateway(
        &self,
        msg_tx: mpsc::Sender<IncomingMessage>,
    ) -> Result<(), String> {
        let url = reqwest::Url::parse(GATEWAY_URL).unwrap();
        let (ws_stream, _) = tokio_tungstenite::connect_async(url.as_str())
            .await
            .map_err(|e| format!("gateway connect failed: {e}"))?;

        let (mut writer, mut reader) = ws_stream.split();

        // Single zlib-stream decompressor — never reset between messages
        let mut zlib = ZlibStream::new();

        // Read HELLO
        let hello = Self::read_zlib_frame(&mut reader, &mut zlib)
            .await
            .ok_or("no HELLO from gateway")?;
        let heartbeat_interval = hello
            .get("d")
            .and_then(|d| d.get("heartbeat_interval"))
            .and_then(Value::as_u64)
            .unwrap_or(41_250);

        tracing::info!("gateway HELLO — heartbeat {heartbeat_interval}ms");

        // Set up outbound write channel (for op:3 presence updates etc.)
        let (write_cmd_tx, mut write_cmd_rx) =
            tokio::sync::mpsc::unbounded_channel::<WsMessage>();
        *self.gw_write_tx.lock().await = Some(write_cmd_tx);

        // Send IDENTIFY
        let identify = json!({
            "op": 2,
            "d": {
                "token": self.gateway_token(),
                "capabilities": 16381,
                "properties": {
                    "os": "Windows",
                    "browser": "Chrome",
                    "device": "",
                    "system_locale": "en-US",
                    "browser_user_agent": USER_AGENT,
                    "browser_version": "131.0.0.0",
                    "os_version": "10",
                    "referrer": "",
                    "referring_domain": "",
                    "referrer_current": "",
                    "referring_domain_current": "",
                    "release_channel": "stable",
                    "client_build_number": 364780,
                    "client_event_source": null
                },
                "compress": false,
                "client_state": {
                    "guild_versions": {},
                    "highest_last_message_id": "0",
                    "read_state_version": 0,
                    "user_guild_settings_version": -1,
                    "user_settings_version": -1,
                    "private_channels_version": "0",
                    "api_code_version": 0
                }
            }
        });
        writer
            .send(WsMessage::Text(identify.to_string().into()))
            .await
            .map_err(|e| format!("identify send failed: {e}"))?;

        // Start heartbeat task
        let token_clone = self.token.clone();
        let state_clone = Arc::clone(&self.gateway_state);
        let (hb_tx, mut hb_rx) = mpsc::channel::<()>(1);
        let _heartbeat_handle = {
            let interval_ms = heartbeat_interval;
            tokio::spawn(async move {
                let mut ticker = time::interval(Duration::from_millis(interval_ms));
                ticker.tick().await; // first tick is immediate, skip
                loop {
                    ticker.tick().await;
                    let seq = state_clone.read().await.sequence;
                    let hb = json!({ "op": 1, "d": seq });
                    if hb_tx.send(()).await.is_err() {
                        break;
                    }
                    // Heartbeat payload sent via the writer below
                    drop(hb);
                    let _ = &token_clone; // keep alive
                }
            })
        };

        // Main receive loop
        let channel_id = self.channel_id.clone();
        let gw_state = Arc::clone(&self.gateway_state);

        // We need to handle both reading messages and sending heartbeats
        // Use a combined loop
        let mut heartbeat_interval_timer =
            time::interval(Duration::from_millis(heartbeat_interval));
        heartbeat_interval_timer.tick().await; // skip immediate tick

        loop {
            tokio::select! {
                frame = Self::read_zlib_frame(&mut reader, &mut zlib) => {                    let Some(payload) = frame else { break };
                    let op = payload.get("op").and_then(Value::as_u64).unwrap_or(0);

                    // Track sequence
                    if let Some(s) = payload.get("s").and_then(Value::as_u64) {
                        gw_state.write().await.sequence = Some(s);
                    }

                    match op {
                        0 => {
                            // DISPATCH
                            let event = payload
                                .get("t")
                                .and_then(Value::as_str)
                                .unwrap_or("");
                            match event {
                                "READY" => {
                                    if let Some(d) = payload.get("d") {
                                        let sid = d.get("session_id")
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_string();
                                        let user = d.get("user")
                                            .and_then(|u| u.get("username"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("unknown");
                                        let own_id = d.get("user")
                                            .and_then(|u| u.get("id"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("")
                                            .to_string();
                                        tracing::info!("logged in as {user}");
                                        let mut gs = gw_state.write().await;
                                        gs.session_id = Some(sid);
                                        if !own_id.is_empty() { gs.own_id = Some(own_id); }
                                    }
                                }
                                "MESSAGE_CREATE" | "MESSAGE_UPDATE" => {
                                    if let Some(d) = payload.get("d") {
                                        let ch = d.get("channel_id")
                                            .and_then(Value::as_str)
                                            .unwrap_or("");
                                        let author = d.get("author")
                                            .and_then(|a| a.get("id"))
                                            .and_then(Value::as_str)
                                            .unwrap_or("");
                                        // Forward messages from the bump channel AND any channel
                                        // where the bot is mentioned (for command handling)
                                        let mentions_str = d.get("content")
                                            .and_then(Value::as_str).unwrap_or("");
                                        let is_bump_channel = ch == channel_id;
                                        let has_mention = mentions_str.contains("<@");

                                        // Also forward from any channel in the same guild
                                        // (needed for setup wizard replies which may not be mentions)
                                        let msg_guild = d.get("guild_id")
                                            .and_then(Value::as_str).unwrap_or("");
                                        let same_guild = !msg_guild.is_empty() && !channel_id.is_empty();

                                        if !author.is_empty() && (is_bump_channel || has_mention || same_guild) {
                                            let _ = msg_tx
                                                .send(IncomingMessage {
                                                    channel_id: ch.to_string(),
                                                    author_id: author.to_string(),
                                                    raw: d.clone(),
                                                })
                                                .await;
                                        }
                                    }
                                }
                                _ => {}
                            }
                        }
                        7 => {
                            // RECONNECT
                            tracing::warn!("gateway requested reconnect");
                            break;
                        }
                        9 => {
                            // INVALID SESSION
                            tracing::warn!("invalid session — will reconnect");
                            break;
                        }
                        11 => {
                            // HEARTBEAT ACK — good
                        }
                        _ => {}
                    }
                }
                _ = heartbeat_interval_timer.tick() => {
                    let seq = gw_state.read().await.sequence;
                    let hb = json!({ "op": 1, "d": seq });
                    if writer.send(WsMessage::Text(hb.to_string().into())).await.is_err() {
                        tracing::error!("heartbeat send failed");
                        break;
                    }
                }
                Some(cmd_msg) = write_cmd_rx.recv() => {
                    // Outbound messages (op:3 presence updates, etc.)
                    if writer.send(cmd_msg).await.is_err() {
                        tracing::warn!("gateway cmd send failed");
                    }
                }
                _ = hb_rx.recv() => {
                    // Heartbeat task signal — handled by the interval above
                }
            }
        }

        // Clear write tx so callers know the connection is gone
        *self.gw_write_tx.lock().await = None;

        tracing::warn!("gateway connection closed");
        Ok(())
    }

    /// Read one JSON frame from the gateway using the shared zlib-stream decompressor.
    async fn read_zlib_frame<S>(
        reader: &mut futures_util::stream::SplitStream<S>,
        zlib: &mut ZlibStream,
    ) -> Option<Value>
    where
        S: futures_util::Stream<Item = Result<WsMessage, tokio_tungstenite::tungstenite::Error>>
            + Unpin,
    {
        loop {
            let msg = reader.next().await?.ok()?;
            match msg {
                WsMessage::Binary(data) => {
                    if let Some(text) = zlib.push(&data) {
                        if let Ok(val) = serde_json::from_str(&text) {
                            return Some(val);
                        }
                    }
                    // No complete message yet — keep reading frames
                }
                WsMessage::Text(text) => {
                    // Discord sometimes sends text frames (e.g. when no compression)
                    if let Ok(val) = serde_json::from_str(&text) {
                        return Some(val);
                    }
                }
                WsMessage::Close(frame) => {
                    tracing::warn!("gateway close: {:?}", frame);
                    return None;
                }
                _ => {}
            }
        }
    }

    // ── REST API ───────────────────────────────────────────────────────────────

    /// Resolve the guild_id for the configured channel.
    pub async fn fetch_guild_id(&self) -> Result<String, String> {
        {
            let state = self.gateway_state.read().await;
            if let Some(ref gid) = state.guild_id {
                return Ok(gid.clone());
            }
        }
        let url = format!("{API_BASE}/channels/{}", self.channel_id);
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT).header("X-Super-Properties", super_properties()).header("X-Discord-Locale", "en-US")
            .send()
            .await
            .map_err(|e| format!("channel fetch failed: {e}"))?;
        let body: Value = resp.json().await.map_err(|e| format!("channel parse: {e}"))?;
        let guild_id = body
            .get("guild_id")
            .and_then(Value::as_str)
            .ok_or("no guild_id in channel response")?
            .to_string();
        self.gateway_state.write().await.guild_id = Some(guild_id.clone());
        Ok(guild_id)
    }

    /// Look up a slash command by bot_id using the guild's application-command-index.
    /// Falls back to a minimal payload if the command is not found in the index.
    async fn search_command(
        &self,
        bot_id: &str,
        command: &str,
    ) -> Result<CachedCommand, String> {
        // Check cache first
        let cache_key = format!("{bot_id}:{command}");
        {
            let cache = self.command_cache.read().await;
            if let Some(cached) = cache.get(&cache_key) {
                return Ok(cached.clone());
            }
        }

        // Use guild application-command-index — the channels/search endpoint returns empty
        let guild_id = self.fetch_guild_id().await?;
        let url = format!("{API_BASE}/guilds/{guild_id}/application-command-index");
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT)
            .header("X-Super-Properties", super_properties())
            .header("X-Discord-Locale", "en-US")
            .send()
            .await
            .map_err(|e| format!("command-index fetch failed: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("command-index {status}: {body}"));
        }

        let body: Value = resp.json().await.map_err(|e| format!("command-index parse: {e}"))?;

        let commands = body
            .get("application_commands")
            .and_then(Value::as_array)
            .ok_or("no application_commands in index")?;

        // Find the command for this bot with matching name
        let cmd = commands
            .iter()
            .find(|c| {
                c.get("application_id").and_then(Value::as_str) == Some(bot_id)
                    && c.get("name").and_then(Value::as_str) == Some(command)
            })
            .ok_or_else(|| format!("command '{command}' not found in index for bot {bot_id}"))?;

        let cached = CachedCommand {
            id: cmd.get("id").and_then(Value::as_str).unwrap_or("").to_string(),
            version: cmd.get("version").and_then(Value::as_str).unwrap_or("1").to_string(),
            application_id: bot_id.to_string(),
            name: command.to_string(),
        };

        self.command_cache.write().await.insert(cache_key, cached.clone());
        Ok(cached)
    }

    /// Generate a Discord-style nonce from the current timestamp.
    fn generate_nonce() -> String {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        // Discord nonce format: (timestamp_ms - discord_epoch) << 22
        let discord_epoch: u128 = 1_420_070_400_000;
        let nonce = (ts.saturating_sub(discord_epoch)) << 22;
        nonce.to_string()
    }

    /// Send a slash command as the user. Returns Ok(()) if the interaction was
    /// accepted by Discord (HTTP 204).
    pub async fn send_slash(
        &self,
        bot_id: &str,
        command: &str,
    ) -> Result<(), String> {
        let guild_id = self.fetch_guild_id().await?;
        let cmd = self.search_command(bot_id, command).await?;

        let session_id = self
            .gateway_state
            .read()
            .await
            .session_id
            .clone()
            .unwrap_or_else(|| "unknown".into());

        let payload = json!({
            "type": 2,
            "application_id": bot_id,
            "guild_id": guild_id,
            "channel_id": self.channel_id,
            "session_id": session_id,
            "data": {
                "version": cmd.version,
                "id": cmd.id,
                "name": cmd.name,
                "type": 1,
                "options": [],
                "application_command": {
                    "id": cmd.id,
                    "application_id": bot_id,
                    "version": cmd.version,
                    "name": cmd.name,
                    "type": 1,
                    "description": "",
                    "dm_permission": true,
                    "integration_types": [0],
                    "nsfw": false,
                    "options": []
                },
                "attachments": []
            },
            "nonce": Self::generate_nonce(),
            "analytics_location": "slash_ui"
        });

        let url = format!("{API_BASE}/interactions");
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT).header("X-Super-Properties", super_properties()).header("X-Discord-Locale", "en-US")
            .header("Content-Type", "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("interaction send failed: {e}"))?;

        let status = resp.status();
        if status.is_success() || status.as_u16() == 204 {
            Ok(())
        } else {
            let body = resp.text().await.unwrap_or_default();
            Err(format!("interaction rejected: {status} — {body}"))
        }
    }

    /// Pre-seed the command cache from discovered bot data.
    /// Call this before bumping to avoid fetching the guild index per interaction.
    pub async fn seed_cache(&self, bot_id: &str, command: &str, cmd_id: &str, version: &str) {
        use std::collections::HashMap;
        let key = format!("{bot_id}:{command}");
        // CachedCommand is private — rebuild the type inline via insert through send_slash path
        // Store via the existing cache structure
        self.command_cache.write().await.insert(key, CachedCommand {
            id: cmd_id.to_string(),
            version: version.to_string(),
            application_id: bot_id.to_string(),
            name: command.to_string(),
        });
    }
    /// Returns (bot_id, bot_name, command_id, command_version) for each discovered bot.
    pub async fn scan_bump_bots(
        &self,
        channel_id: &str,
    ) -> Result<Vec<(String, String, String, String)>, String> {
        // Discord returns up to 25 per page — paginate via cursor until empty
        let mut results: Vec<(String, String, String, String)> = Vec::new();
        let mut cursor: Option<String> = None;

        loop {
            let mut url = format!(
                "{API_BASE}/channels/{channel_id}/application-commands/search\
                 ?type=1&query=bump&limit=25&include_applications=true"
            );
            if let Some(ref c) = cursor {
                url.push_str(&format!("&cursor={c}"));
            }

            let resp = self
                .http
                .get(&url)
                .header("Authorization", self.auth_value())
                .header("User-Agent", USER_AGENT)
                .header("X-Super-Properties", super_properties())
                .header("X-Discord-Locale", "en-US")
                .send()
                .await
                .map_err(|e| format!("scan request: {e}"))?;

            if !resp.status().is_success() {
                let status = resp.status();
                let body = resp.text().await.unwrap_or_default();
                return Err(format!("scan {status}: {body}"));
            }

            let body: serde_json::Value =
                resp.json().await.map_err(|e| format!("scan parse: {e}"))?;

            // Build bot_id → name map from the applications array
            let mut names: std::collections::HashMap<String, String> =
                std::collections::HashMap::new();
            if let Some(apps) = body.get("applications").and_then(|v| v.as_array()) {
                for app in apps {
                    let id = app.get("id").and_then(|v| v.as_str()).unwrap_or("");
                    let name = app
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Unknown Bot");
                    if !id.is_empty() {
                        names.insert(id.to_string(), name.to_string());
                    }
                }
            }

            let commands = body
                .get("application_commands")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();

            if commands.is_empty() {
                break;
            }

            for cmd in &commands {
                let cmd_name = cmd.get("name").and_then(|v| v.as_str()).unwrap_or("");
                if cmd_name != "bump" {
                    continue;
                }
                let bot_id = cmd
                    .get("application_id")
                    .and_then(|v| v.as_str())
                    .unwrap_or("");
                if bot_id.is_empty() {
                    continue;
                }
                let bot_name = names
                    .get(bot_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Bot {bot_id}"));
                let cmd_id = cmd.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let cmd_ver = cmd
                    .get("version")
                    .and_then(|v| v.as_str())
                    .unwrap_or("1")
                    .to_string();
                // Deduplicate by bot_id
                if !results.iter().any(|(id, _, _, _)| id == bot_id) {
                    results.push((bot_id.to_string(), bot_name, cmd_id, cmd_ver));
                }
            }

            // Check for next page cursor
            cursor = body
                .get("next_cursor")
                .and_then(|v| v.as_str())
                .map(str::to_string);
            if cursor.is_none() {
                break;
            }
        }

        Ok(results)
    }

    /// Get the bot's own user ID (available after READY).
    pub async fn get_own_id(&self) -> Option<String> {
        self.gateway_state.read().await.own_id.clone()
    }

    /// Fetch own user ID via REST — reliable even before READY fires.
    pub async fn fetch_own_id(&self) -> Result<String, String> {
        if let Some(id) = self.gateway_state.read().await.own_id.clone() {
            if !id.is_empty() { return Ok(id); }
        }
        let resp = self.http
            .get(&format!("{API_BASE}/users/@me"))
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT)
            .send().await
            .map_err(|e| format!("fetch_own_id: {e}"))?;
        let body: serde_json::Value = resp.json().await
            .map_err(|e| format!("fetch_own_id parse: {e}"))?;
        body.get("id").and_then(|v| v.as_str()).map(|s| s.to_string())
            .ok_or_else(|| "no id in /users/@me response".to_string())
    }

    /// Send a raw JSON payload to the messages endpoint (used for replies with message_reference).
    pub async fn send_message_payload(&self, url: &str, payload: serde_json::Value) -> Result<(), String> {
        let resp = self
            .http
            .post(url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT)
            .header("X-Super-Properties", super_properties())
            .header("X-Discord-Locale", "en-US")
            .header("Content-Type", "application/json")
            .json(&payload)
            .send()
            .await
            .map_err(|e| format!("send_message_payload: {e}"))?;
        if resp.status().is_success() || resp.status().as_u16() == 204 {
            Ok(())
        } else {
            let s = resp.status();
            let b = resp.text().await.unwrap_or_default();
            Err(format!("send_message_payload {s}: {b}"))
        }
    }

    /// Fallback scan: search the channel directly for /bump commands.
    pub async fn scan_bump_bots_channel(
        &self,
        channel_id: &str,
    ) -> Result<Vec<(String, String, String, String)>, String> {
        let url = format!(
            "{API_BASE}/channels/{channel_id}/application-commands/search\
             ?type=1&query=bump&limit=25&include_applications=true"
        );
        let resp = self.http.get(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT)
            .header("X-Super-Properties", super_properties())
            .header("X-Discord-Locale", "en-US")
            .send().await.map_err(|e| format!("channel scan: {e}"))?;

        if !resp.status().is_success() {
            return Err(format!("channel scan HTTP {}", resp.status()));
        }
        let body: serde_json::Value = resp.json().await
            .map_err(|e| format!("channel scan parse: {e}"))?;

        let mut names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
        if let Some(apps) = body.get("applications").and_then(|v| v.as_array()) {
            for app in apps {
                let id = app.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let n  = app.get("name").and_then(|v| v.as_str()).unwrap_or("Unknown");
                if !id.is_empty() { names.insert(id.to_string(), n.to_string()); }
            }
        }
        let mut results: Vec<(String, String, String, String)> = Vec::new();
        if let Some(cmds) = body.get("application_commands").and_then(|v| v.as_array()) {
            for cmd in cmds {
                if cmd.get("name").and_then(|v| v.as_str()) != Some("bump") { continue; }
                let bot_id  = cmd.get("application_id").and_then(|v| v.as_str()).unwrap_or("");
                if bot_id.is_empty() { continue; }
                let name    = names.get(bot_id).cloned().unwrap_or_else(|| format!("Bot {bot_id}"));
                let cmd_id  = cmd.get("id").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let cmd_ver = cmd.get("version").and_then(|v| v.as_str()).unwrap_or("1").to_string();
                if !results.iter().any(|(id,_,_,_)| id == bot_id) {
                    results.push((bot_id.to_string(), name, cmd_id, cmd_ver));
                }
            }
        }
        Ok(results)
    }

    pub async fn send_message(&self, channel_id: &str, content: &str) -> Result<(), String> {
        let url = format!("{API_BASE}/channels/{channel_id}/messages");
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT)
            .header("X-Super-Properties", super_properties())
            .header("X-Discord-Locale", "en-US")
            .header("Content-Type", "application/json")
            .json(&serde_json::json!({ "content": content }))
            .send()
            .await
            .map_err(|e| format!("send_message request: {e}"))?;
        let status = resp.status();
        if status.is_success() {
            Ok(())
        } else {
            let body = resp.text().await.unwrap_or_default();
            Err(format!("send_message {status}: {body}"))
        }
    }
    pub async fn fetch_username(&self, user_id: &str) -> Result<String, String> {
        let url = format!("{API_BASE}/users/{user_id}");
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT).header("X-Super-Properties", super_properties()).header("X-Discord-Locale", "en-US")
            .send()
            .await
            .map_err(|e| format!("user fetch: {e}"))?;
        let body: Value = resp.json().await.map_err(|e| format!("user parse: {e}"))?;
        Ok(body
            .get("username")
            .or_else(|| body.get("global_name"))
            .and_then(Value::as_str)
            .unwrap_or("Unknown")
            .to_string())
    }

    /// Wait for the gateway to have a session_id (READY received).
    pub async fn wait_for_ready(&self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if self.gateway_state.read().await.session_id.is_some() {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(200)).await;
        }
    }

    /// Fetch the last `limit` messages from a channel (max 100).
    /// Returns raw message Value objects — same shape as MESSAGE_CREATE dispatch payload.
    pub async fn fetch_channel_messages(
        &self,
        channel_id: &str,
        limit: u8,
    ) -> Result<Vec<Value>, String> {
        let url = format!(
            "{API_BASE}/channels/{channel_id}/messages?limit={limit}"
        );
        let resp = self
            .http
            .get(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT)
            .header("X-Super-Properties", super_properties())
            .header("X-Discord-Locale", "en-US")
            .send()
            .await
            .map_err(|e| format!("fetch_messages request: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let body = resp.text().await.unwrap_or_default();
            return Err(format!("fetch_messages {status}: {body}"));
        }

        let msgs: Vec<Value> = resp.json().await
            .map_err(|e| format!("fetch_messages parse: {e}"))?;
        Ok(msgs)
    }

    /// Send a typing indicator — simulates a human thinking before the slash command.
    /// Discord shows the typing bubble for ~10s.  Returns immediately after the POST.
    pub async fn send_typing(&self, channel_id: &str) -> Result<(), String> {
        let url = format!("{API_BASE}/channels/{channel_id}/typing");
        let resp = self
            .http
            .post(&url)
            .header("Authorization", self.auth_value())
            .header("User-Agent", USER_AGENT)
            .header("X-Super-Properties", super_properties())
            .header("X-Discord-Locale", "en-US")
            .header("Content-Length", "0")
            .send()
            .await
            .map_err(|e| format!("send_typing: {e}"))?;
        if resp.status().is_success() || resp.status().as_u16() == 204 {
            Ok(())
        } else {
            Err(format!("send_typing {}", resp.status()))
        }
    }

    /// Send an op:3 STATUS_UPDATE over the active gateway connection.
    /// No-ops silently if no gateway is connected yet.
    pub async fn send_gateway_msg(&self, msg: WsMessage) -> bool {
        let guard = self.gw_write_tx.lock().await;
        if let Some(tx) = guard.as_ref() {
            tx.send(msg).is_ok()
        } else {
            false
        }
    }
}
