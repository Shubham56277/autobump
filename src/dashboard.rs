//! Axum web dashboard — monitoring + admin panel.
//!
//! Serves the same dark-themed UI as the Node version with real-time status,
//! bot management, settings admin, and local Discord token extraction.

use std::sync::Arc;

use axum::extract::{Json, Query, State};
use axum::http::StatusCode;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::Router;
use serde::{Deserialize, Serialize};
use serde_json::json;

use tower_http::cors::{CorsLayer, Any};
use axum::http::Method;

use crate::auth;
use crate::bump_manager::BumpManager;
use crate::config;
use crate::settings::{SettingsPatch, SettingsStore};

// ── app state ──────────────────────────────────────────────────────────────────

#[derive(Clone)]
pub struct AppState {
    pub settings: SettingsStore,
    pub bump_mgr: BumpManager,
    pub restart_tx: Arc<tokio::sync::Notify>,
}

// ── router ─────────────────────────────────────────────────────────────────────

pub fn router(state: AppState) -> Router {
    let cors = CorsLayer::new()
        .allow_origin(Any)
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers(Any);

    Router::new()
        .route("/", get(page_dashboard))
        .route("/admin", get(page_admin))
        .route("/api/status", get(api_status))
        .route("/api/settings", get(api_get_settings).post(api_save_settings))
        .route("/api/restart", post(api_restart))
        .route("/api/bots", get(api_get_bots))
        .route("/api/bots/add", post(api_add_bot))
        .route("/api/bots/remove", post(api_remove_bot))
        .route("/api/bots/toggle", post(api_toggle_bot))
        .route("/api/send-message", post(api_send_message))
        .route("/api/scan-bots",    post(api_scan_bots))
        .route("/api/servers",              get(api_list_servers).post(api_create_server))
        .route("/api/servers/{id}",          get(api_get_server).put(api_update_server).delete(api_delete_server))
        .route("/api/logs",          get(api_get_logs))
        .route("/api/bot/stop",      post(api_bot_stop))
        .route("/api/bot/start",     post(api_bot_start))
        .route("/api/tokens",       get(api_get_tokens).post(api_save_tokens))        .route("/api/tokens/remove", post(api_remove_token))
        // Token management
        .route("/auth/discord-login", post(auth_discord_login))
        .route("/auth/discord-mfa",   post(auth_discord_mfa))
        .route("/auth/extract", post(auth_extract))
        .route("/auth/logout", post(auth_logout))
        .route("/auth/status", get(auth_status))
        .route("/auth/me", get(auth_me))
        .with_state(state)
        .layer(cors)
}

// ── auth helper ────────────────────────────────────────────────────────────────

#[derive(Debug, Deserialize)]
struct AuthQuery {
    #[serde(default)]
    password: String,
}

#[derive(Debug, Deserialize)]
struct AuthBody {
    #[serde(default)]
    password: String,
}

async fn check_auth(_state: &AppState, _password: &str) -> bool {
    true // public mode — no password required
}

fn unauthorized() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({ "error": "Unauthorized" })),
    )
        .into_response()
}

// ── format helpers ─────────────────────────────────────────────────────────────

fn fmt_ms(ms: i64) -> String {
    if ms <= 0 {
        return "0s".into();
    }
    let h = ms / 3_600_000;
    let m = (ms % 3_600_000) / 60_000;
    let s = (ms % 60_000) / 1_000;
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!("{h}h"));
    }
    if m > 0 {
        parts.push(format!("{m}m"));
    }
    if s > 0 || parts.is_empty() {
        parts.push(format!("{s}s"));
    }
    parts.join(" ")
}

fn fmt_ago(ts: Option<chrono::DateTime<chrono::Utc>>) -> String {
    let Some(ts) = ts else {
        return "never".into();
    };
    let d = (chrono::Utc::now() - ts).num_milliseconds().max(0);
    let h = d / 3_600_000;
    let m = (d % 3_600_000) / 60_000;
    let s = (d % 60_000) / 1_000;
    if h > 0 {
        format!("{h}h {m}m ago")
    } else if m > 0 {
        format!("{m}m {s}s ago")
    } else {
        format!("{s}s ago")
    }
}

// ── API routes ─────────────────────────────────────────────────────────────────

#[derive(Serialize)]
struct StatusResponse {
    ok: bool,
    #[serde(rename = "updatedAt")]
    updated_at: String,
    services: Vec<ServiceStatus>,
}

#[derive(Serialize)]
struct ServiceStatus {
    id: String,
    name: String,
    #[serde(rename = "botId")]
    bot_id: String,
    ready: bool,
    #[serde(rename = "msRemaining")]
    ms_remaining: i64,
    timer: String,
    #[serde(rename = "totalBumps")]
    total_bumps: u64,
    #[serde(rename = "lastBumpAt")]
    last_bump_at: Option<String>,
    #[serde(rename = "lastAgo")]
    last_ago: String,
    #[serde(rename = "lastResult")]
    last_result: Option<String>,
    #[serde(rename = "isExtra")]
    is_extra: bool,
}

async fn api_status(State(state): State<AppState>) -> Json<StatusResponse> {
    let rows = state.bump_mgr.get_status_all().await;
    let services = rows
        .into_iter()
        .map(|r| ServiceStatus {
            id: r.service.id,
            name: r.service.name,
            bot_id: r.service.bot_id,
            ready: r.ready,
            ms_remaining: r.ms_remaining,
            timer: if r.ready {
                "READY".into()
            } else {
                fmt_ms(r.ms_remaining)
            },
            total_bumps: r.state.total_bumps,
            last_bump_at: r.state.last_bump_at.map(|t| t.to_rfc3339()),
            last_ago: fmt_ago(r.state.last_bump_at),
            last_result: r.state.last_result,
            is_extra: r.service.is_extra,
        })
        .collect();
    Json(StatusResponse {
        ok: true,
        updated_at: chrono::Utc::now().to_rfc3339(),
        services,
    })
}

async fn api_get_settings(
    State(state): State<AppState>,
    Query(auth): Query<AuthQuery>,
) -> Response {
    if !check_auth(&state, &auth.password).await {
        return unauthorized();
    }
    let cfg = state.settings.load().await;
    let masked_token = if cfg.user_token.is_empty() {
        String::new()
    } else {
        format!("***{}", &cfg.user_token[cfg.user_token.len().saturating_sub(6)..])
    };
    Json(json!({
        "ok": true,
        "settings": {
            "USER_TOKEN": masked_token,
            "BUMP_CHANNEL_ID": cfg.bump_channel_id,
            "BETWEEN_BUMPS_DELAY_S": cfg.between_bumps_delay_s,
            "ROUND_COOLDOWN_MIN": cfg.round_cooldown_min,
            "COOLDOWN_GRACE_S": cfg.cooldown_grace_s,
            "DEBUG": cfg.debug,
        }
    }))
    .into_response()
}

#[derive(Deserialize)]
struct SaveSettingsBody {
    password: String,
    #[serde(rename = "USER_TOKEN")]
    user_token: Option<String>,
    #[serde(rename = "BUMP_CHANNEL_ID")]
    bump_channel_id: Option<String>,
    #[serde(rename = "BETWEEN_BUMPS_DELAY_S")]
    between_bumps_delay_s: Option<u64>,
    #[serde(rename = "ROUND_COOLDOWN_MIN")]
    round_cooldown_min: Option<u64>,
    #[serde(rename = "COOLDOWN_GRACE_S")]
    cooldown_grace_s: Option<u64>,
    #[serde(rename = "DEBUG")]
    debug: Option<bool>,
    #[serde(rename = "NEW_PASSWORD")]
    new_password: Option<String>,
}

async fn api_save_settings(
    State(state): State<AppState>,
    Json(body): Json<SaveSettingsBody>,
) -> Response {
    if !check_auth(&state, &body.password).await {
        return unauthorized();
    }
    state
        .settings
        .save(SettingsPatch {
            user_token: body
                .user_token
                .filter(|t| !t.is_empty()),
            bump_channel_id: body.bump_channel_id,
            between_bumps_delay_s: body.between_bumps_delay_s.map(|v| v.max(3)),
            round_cooldown_min: body.round_cooldown_min.map(|v| v.max(30)),
            cooldown_grace_s: body.cooldown_grace_s,
            debug: body.debug,
            ..Default::default()
        })
        .await;
    if let Some(np) = body.new_password.filter(|p| p.len() >= 4) {
        state
            .settings
            .save(SettingsPatch {
                admin_password: Some(np),
                ..Default::default()
            })
            .await;
    }
    Json(json!({ "ok": true })).into_response()
}

async fn api_restart(State(state): State<AppState>, Json(body): Json<AuthBody>) -> Response {
    if !check_auth(&state, &body.password).await {
        return unauthorized();
    }
    state.restart_tx.notify_one();
    Json(json!({ "ok": true })).into_response()
}

#[derive(Serialize)]
struct BotInfo {
    id: String,
    name: String,
    #[serde(rename = "botId")]
    bot_id: String,
    command: String,
    #[serde(rename = "isExtra")]
    is_extra: bool,
}

async fn api_get_bots(
    State(state): State<AppState>,
    Query(auth): Query<AuthQuery>,
) -> Response {
    if !check_auth(&state, &auth.password).await {
        return unauthorized();
    }
    let cfg = state.settings.load().await;
    let all = config::all_services(&cfg.extra_services);
    let static_ids: std::collections::HashSet<String> = config::static_services()
        .iter()
        .map(|s| s.bot_id.clone())
        .collect();
    let bots: Vec<BotInfo> = all
        .into_iter()
        .map(|s| BotInfo {
            id: s.id,
            name: s.name,
            command: s.command,
            is_extra: !static_ids.contains(&s.bot_id),
            bot_id: s.bot_id.clone(),
        })
        .collect();
    Json(json!({ "ok": true, "bots": bots, "disabled": cfg.disabled_bots })).into_response()
}

#[derive(Deserialize)]
struct AddBotBody {
    password: String,
    #[serde(rename = "botId")]
    bot_id: String,
}

async fn api_add_bot(State(state): State<AppState>, Json(body): Json<AddBotBody>) -> Response {
    if !check_auth(&state, &body.password).await {
        return unauthorized();
    }
    let raw_id = body.bot_id.trim().to_string();
    if raw_id.len() < 17 || raw_id.len() > 19 || !raw_id.chars().all(|c| c.is_ascii_digit()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Invalid bot ID — must be a 17–19 digit Discord snowflake." })),
        )
            .into_response();
    }

    let cfg = state.settings.load().await;
    let all = config::all_services(&cfg.extra_services);
    if all.iter().any(|s| s.bot_id == raw_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "That bot ID is already in the list." })),
        )
            .into_response();
    }

    // Try to resolve bot username
    let bot_name = resolve_bot_name(&cfg.user_token, &raw_id).await;

    let new_svc = config::BumpService {
        id: format!("extra_{raw_id}"),
        name: bot_name.clone(),
        bot_id: raw_id.clone(),
        command: "bump".into(),
        subcommand: None,
        base_cooldown_minutes: 120,
        success_patterns: vec![
            "bumped".into(),
            "successfully bumped".into(),
            "bump done".into(),
            "server has been bumped".into(),
        ],
        cooldown_patterns: vec![
            "please wait".into(),
            "try again in".into(),
            "cooldown".into(),
            "you need to wait".into(),
        ],
        cooldown_regex: None,
        is_extra: true,
    };

    let mut extras = cfg.extra_services.clone();
    extras.push(new_svc);
    state
        .settings
        .save(SettingsPatch {
            extra_services: Some(extras),
            ..Default::default()
        })
        .await;
    tracing::info!("added bot: {bot_name} ({raw_id})");
    Json(json!({ "ok": true, "bot": { "id": format!("extra_{raw_id}"), "name": bot_name, "botId": raw_id } }))
        .into_response()
}

async fn resolve_bot_name(token: &str, bot_id: &str) -> String {
    let fallback = format!("Bot {bot_id}");
    if token.is_empty() {
        return fallback;
    }
    let url = format!("{}/users/{bot_id}", "https://discord.com/api/v9");
    let client = reqwest::Client::new();
    match client
        .get(&url)
        .header("Authorization", token)
        .header("User-Agent", "Mozilla/5.0")
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
    {
        Ok(resp) => {
            if let Ok(body) = resp.json::<serde_json::Value>().await {
                body.get("username")
                    .or_else(|| body.get("global_name"))
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(&fallback)
                    .to_string()
            } else {
                fallback
            }
        }
        Err(_) => fallback,
    }
}

#[derive(Deserialize)]
struct RemoveBotBody {
    password: String,
    #[serde(rename = "botId")]
    bot_id: String,
}

async fn api_remove_bot(
    State(state): State<AppState>,
    Json(body): Json<RemoveBotBody>,
) -> Response {
    if !check_auth(&state, &body.password).await {
        return unauthorized();
    }
    let static_ids: std::collections::HashSet<String> = config::static_services()
        .iter()
        .map(|s| s.bot_id.clone())
        .collect();
    if static_ids.contains(&body.bot_id) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "Cannot remove a built-in bot." })),
        )
            .into_response();
    }
    let cfg = state.settings.load().await;
    let extras: Vec<_> = cfg
        .extra_services
        .into_iter()
        .filter(|s| s.bot_id != body.bot_id)
        .collect();
    state
        .settings
        .save(SettingsPatch {
            extra_services: Some(extras),
            ..Default::default()
        })
        .await;
    Json(json!({ "ok": true })).into_response()
}

// ── token handlers ─────────────────────────────────────────────────────────────

/// POST /auth/extract — scan Discord's local LevelDB for the active user token.
/// Stores the result in the OS keyring and sets it live without a process restart.
/// Discord must be installed and logged in on this machine.
async fn auth_extract(State(state): State<AppState>, Json(body): Json<AuthBody>) -> Response {
    if !check_auth(&state, &body.password).await {
        return unauthorized();
    }

    // Run synchronous file I/O off the async executor
    let token = tokio::task::spawn_blocking(crate::token_extractor::extract_discord_token)
        .await
        .unwrap_or(None);

    match token {
        Some(tok) => {
            // Persist to OS keyring — non-fatal if keyring unavailable
            if let Err(e) = auth::save_to_keyring(&tok) {
                tracing::warn!("keyring write failed — token is in-memory only: {e}");
            }
            state.settings.set_live_token(tok, "raw".into()).await;
            state.restart_tx.notify_one();
            tracing::info!("token extracted from Discord local storage — bot restarting");
            Json(json!({ "ok": true, "message": "Token extracted. Bot is restarting." }))
                .into_response()
        }
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({
                "error": "No Discord token found. Make sure Discord is installed and you are logged in."
            })),
        )
            .into_response(),
    }
}

// ── bot toggle ─────────────────────────────────────────────────────────────────

#[derive(Deserialize)]
struct ToggleBotBody {
    bot_id: String,
    enabled: bool,
}

async fn api_toggle_bot(State(state): State<AppState>, Json(body): Json<ToggleBotBody>) -> Response {
    let cfg = state.settings.load().await;
    let mut disabled = cfg.disabled_bots.clone();
    if body.enabled {
        disabled.retain(|id| id != &body.bot_id);
    } else if !disabled.contains(&body.bot_id) {
        disabled.push(body.bot_id.clone());
    }
    state.settings.save(crate::settings::SettingsPatch {
        disabled_bots: Some(disabled),
        ..Default::default()
    }).await;
    Json(json!({ "ok": true })).into_response()
}

// ── scan bots ──────────────────────────────────────────────────────────────────

async fn api_scan_bots(State(state): State<AppState>) -> Response {
    let cfg = state.settings.load().await;
    if cfg.user_token.is_empty() {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error":"no token set"}))).into_response();
    }
    if cfg.bump_channel_id.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"BUMP_CHANNEL_ID not set"}))).into_response();
    }

    let client = crate::discord::DiscordClient::new(&cfg.user_token, &cfg.token_kind, &cfg.bump_channel_id, &cfg.guild_id);

    let found = match client.scan_bump_bots(&cfg.bump_channel_id).await {
        Ok(v) => v,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))).into_response(),
    };

    // Static bot IDs already in the built-in list
    let static_ids: std::collections::HashSet<String> = config::static_services()
        .iter()
        .map(|s| s.bot_id.clone())
        .collect();

    // Current extras
    let mut extras = cfg.extra_services.clone();
    let existing_ids: std::collections::HashSet<String> =
        extras.iter().map(|s| s.bot_id.clone()).collect();

    let mut added: Vec<serde_json::Value> = Vec::new();
    let mut skipped: Vec<serde_json::Value> = Vec::new();

    for (bot_id, bot_name, _cmd_id, _cmd_ver) in &found {
        let entry = json!({ "botId": bot_id, "name": bot_name });
        if static_ids.contains(bot_id) || existing_ids.contains(bot_id) {
            skipped.push(entry);
            continue;
        }
        extras.push(config::BumpService {
            id: format!("extra_{bot_id}"),
            name: bot_name.clone(),
            bot_id: bot_id.clone(),
            command: "bump".into(),
            subcommand: None,
            base_cooldown_minutes: 120,
            success_patterns: vec![
                "bumped".into(),
                "successfully bumped".into(),
                "bump done".into(),
                "server has been bumped".into(),
                "bump successful".into(),
            ],
            cooldown_patterns: vec![
                "please wait".into(),
                "try again in".into(),
                "cooldown".into(),
                "you need to wait".into(),
                "hours remaining".into(),
            ],
            cooldown_regex: None,
            is_extra: true,
        });
        added.push(entry);
        tracing::info!("scan-bots: added {bot_name} ({bot_id})");
    }

    if !added.is_empty() {
        state.settings.save(crate::settings::SettingsPatch {
            extra_services: Some(extras),
            ..Default::default()
        }).await;
    }

    Json(json!({
        "ok": true,
        "found": found.len(),
        "added": added,
        "skipped": skipped,
    })).into_response()
}

#[derive(Deserialize)]
struct SendMessageBody {
    channel_id: String,
    content: String,
}

// ── bot control + logs ────────────────────────────────────────────────────────

async fn api_get_logs() -> Json<serde_json::Value> {
    let log_path = std::env::current_dir()
        .unwrap_or_default()
        .join("autobump_logs/bot.log");

    let content = std::fs::read_to_string(&log_path).unwrap_or_else(|_| "No logs yet.".into());
    let lines: Vec<&str> = content.lines().rev().take(150).collect();
    let recent: Vec<&str> = lines.into_iter().rev().collect();

    Json(serde_json::json!({
        "ok": true,
        "lines": recent,
        "log_path": log_path.to_string_lossy()
    }))
}

async fn api_bot_stop() -> Response {
    // Send SIGTERM to the CLI bot process — systemd will NOT auto-restart on clean exit
    // We set KillMode to allow graceful stop
    let _ = std::process::Command::new("pkill")
        .args(["-TERM", "-f", "ab --run"])
        .status();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    Json(serde_json::json!({ "ok": true, "message": "Bot stopped" })).into_response()
}

async fn api_bot_start() -> Response {
    let _ = std::process::Command::new("systemctl")
        .args(["start", "autobump-cli"])
        .status();
    // If systemctl not available, try starting directly
    Json(serde_json::json!({ "ok": true, "message": "Start signal sent" })).into_response()
}

// ── multi-server management ───────────────────────────────────────────────────

use crate::server_config::{MultiConfig, ServerProfile as SrvProfile, config_path, new_id};
use axum::extract::Path as AxumPath;

fn load_mc() -> MultiConfig { MultiConfig::load(&config_path()) }
fn save_mc(mc: &MultiConfig) { mc.save(&config_path()); }

/// Mask token for display: show first 10 and last 6 chars
fn mask_token(t: &str) -> String {
    if t.len() > 16 { format!("{}…{}", &t[..10], &t[t.len()-6..]) } else { "***".into() }
}

async fn api_list_servers() -> Json<serde_json::Value> {
    let mc = load_mc();
    let list: Vec<serde_json::Value> = mc.servers.iter().map(|s| json!({
        "id": s.id,
        "name": s.name,
        "guild_id": s.guild_id,
        "bump_channel_id": s.bump_channel_id,
        "token_masked": mask_token(&s.token),
        "has_token": !s.token.is_empty(),
        "extra_tokens": s.extra_tokens.len(),
        "human_min_delay_s": s.human_min_delay_s,
        "human_jitter_s": s.human_jitter_s,
        "human_messages": s.human_messages,
        "human_msg_interval_min": s.human_msg_interval_min,
        "round_cooldown_min": s.round_cooldown_min,
        "disabled_bots": s.disabled_bots,
        "extra_services_count": s.extra_services.len(),
    })).collect();
    Json(json!({ "ok": true, "servers": list }))
}

#[derive(Deserialize)]
struct CreateServerBody {
    name: String,
    guild_id: String,
    bump_channel_id: String,
    token: String,
}

async fn api_create_server(Json(body): Json<CreateServerBody>) -> Response {
    if body.name.is_empty() || body.token.is_empty() || body.bump_channel_id.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"name, token and bump_channel_id required"}))).into_response();
    }
    let mut mc = load_mc();
    let id = new_id();
    mc.servers.push(SrvProfile {
        id: id.clone(),
        name: body.name,
        token: body.token,
        guild_id: body.guild_id,
        bump_channel_id: body.bump_channel_id,
        ..Default::default()
    });
    save_mc(&mc);
    Json(json!({ "ok": true, "id": id })).into_response()
}

async fn api_get_server(AxumPath(id): AxumPath<String>) -> Response {
    let mc = load_mc();
    match mc.get(&id) {
        Some(s) => Json(json!({
            "ok": true,
            "id": s.id, "name": s.name,
            "guild_id": s.guild_id, "bump_channel_id": s.bump_channel_id,
            "token_masked": mask_token(&s.token), "has_token": !s.token.is_empty(),
            "extra_tokens": s.extra_tokens.len(),
            "human_min_delay_s": s.human_min_delay_s,
            "human_jitter_s": s.human_jitter_s,
            "human_messages": s.human_messages,
            "human_msg_interval_min": s.human_msg_interval_min,
            "round_cooldown_min": s.round_cooldown_min,
            "disabled_bots": s.disabled_bots,
            "extra_services": s.extra_services.iter().map(|b| json!({"id":b.id,"name":b.name,"bot_id":b.bot_id,"is_extra":b.is_extra})).collect::<Vec<_>>(),
        })).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"error":"server not found"}))).into_response(),
    }
}

#[derive(Deserialize)]
struct UpdateServerBody {
    name: Option<String>,
    guild_id: Option<String>,
    bump_channel_id: Option<String>,
    token: Option<String>,
    human_min_delay_s: Option<u64>,
    human_jitter_s: Option<u64>,
    human_messages: Option<bool>,
    human_msg_interval_min: Option<u64>,
    round_cooldown_min: Option<u64>,
}

async fn api_update_server(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    Json(body): Json<UpdateServerBody>,
) -> Response {
    let mut mc = load_mc();
    match mc.get_mut(&id) {
        Some(s) => {
            if let Some(v) = body.name               { s.name = v; }
            if let Some(v) = body.guild_id           { s.guild_id = v.trim().to_string(); }
            if let Some(v) = body.bump_channel_id    { s.bump_channel_id = v.trim().to_string(); }
            if let Some(v) = body.token              { if !v.trim().is_empty() { s.token = v.trim().to_string(); } }
            if let Some(v) = body.human_min_delay_s  { s.human_min_delay_s = v; }
            if let Some(v) = body.human_jitter_s     { s.human_jitter_s = v; }
            if let Some(v) = body.human_messages     { s.human_messages = v; }
            if let Some(v) = body.human_msg_interval_min { s.human_msg_interval_min = v; }
            if let Some(v) = body.round_cooldown_min { s.round_cooldown_min = v; }
            save_mc(&mc);

            // Always sync to live settings so the running bot picks up changes immediately
            let s = mc.get(&id).unwrap();
            if !s.token.is_empty() {
                state.settings.set_live_token(s.token.clone(), "raw".into()).await;
            }
            let patch = crate::settings::SettingsPatch {
                bump_channel_id:        Some(s.bump_channel_id.clone()),
                guild_id:               Some(s.guild_id.clone()),
                extra_tokens:           Some(s.extra_tokens.clone()),
                human_min_delay_s:      Some(s.human_min_delay_s),
                human_jitter_s:         Some(s.human_jitter_s),
                human_messages:         Some(s.human_messages),
                human_msg_interval_min: Some(s.human_msg_interval_min),
                round_cooldown_min:     Some(s.round_cooldown_min),
                disabled_bots:          Some(s.disabled_bots.clone()),
                extra_services:         Some(s.extra_services.clone()),
                user_token:             if !s.token.is_empty() { Some(s.token.clone()) } else { None },
                ..Default::default()
            };
            // Update main settings.json (web server bot)
            state.settings.save(patch.clone()).await;
            // Also update the CLI bot's data directory settings
            let cli_data_dir = std::env::current_dir()
                .unwrap_or_else(|_| std::path::PathBuf::from("."))
                .join(format!("autobump_data_{}", id));
            if cli_data_dir.exists() {
                let cli_store = crate::settings::SettingsStore::open(&cli_data_dir);
                cli_store.save(patch).await;
            }
            state.restart_tx.notify_one();

            Json(json!({ "ok": true, "message": "saved and applied" })).into_response()
        }
        None => (StatusCode::NOT_FOUND, Json(json!({"error":"server not found"}))).into_response(),
    }
}

async fn api_delete_server(AxumPath(id): AxumPath<String>) -> Response {
    let mut mc = load_mc();
    let before = mc.servers.len();
    mc.servers.retain(|s| s.id != id);
    if mc.servers.len() == before {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"server not found"}))).into_response();
    }
    save_mc(&mc);
    Json(json!({ "ok": true })).into_response()
}

/// Activate a server — copy its config into settings.json and restart bot
async fn api_activate_server(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
) -> Response {
    let mc = load_mc();
    let Some(s) = mc.get(&id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"server not found"}))).into_response();
    };
    state.settings.set_live_token(s.token.clone(), "raw".into()).await;
    state.settings.save(crate::settings::SettingsPatch {
        bump_channel_id:        Some(s.bump_channel_id.clone()),
        guild_id:               Some(s.guild_id.clone()),
        extra_tokens:           Some(s.extra_tokens.clone()),
        human_min_delay_s:      Some(s.human_min_delay_s),
        human_jitter_s:         Some(s.human_jitter_s),
        human_messages:         Some(s.human_messages),
        human_msg_interval_min: Some(s.human_msg_interval_min),
        round_cooldown_min:     Some(s.round_cooldown_min),
        disabled_bots:          Some(s.disabled_bots.clone()),
        extra_services:         Some(s.extra_services.clone()),
        user_token:             Some(s.token.clone()),
        ..Default::default()
    }).await;
    state.restart_tx.notify_one();
    Json(json!({ "ok": true, "message": format!("Activated '{}' — bot restarting", s.name) })).into_response()
}

#[derive(Deserialize)]
struct SrvBotBody { bot_id: String }

async fn api_server_add_bot(AxumPath(id): AxumPath<String>, Json(body): Json<SrvBotBody>) -> Response {
    let mut mc = load_mc();
    let Some(srv) = mc.get_mut(&id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"server not found"}))).into_response();
    };
    if body.bot_id.len() < 17 {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"invalid bot id"}))).into_response();
    }
    if srv.extra_services.iter().any(|s| s.bot_id == body.bot_id) {
        return Json(json!({"error":"already in list"})).into_response();
    }
    srv.extra_services.push(crate::config::BumpService {
        id: format!("extra_{}", body.bot_id),
        name: format!("Bot {}", body.bot_id),
        bot_id: body.bot_id.clone(),
        command: "bump".into(),
        subcommand: None,
        base_cooldown_minutes: 120,
        success_patterns: vec!["bumped".into(), "successfully bumped".into()],
        cooldown_patterns: vec!["please wait".into(), "cooldown".into(), "try again".into()],
        cooldown_regex: None,
        is_extra: true,
    });
    save_mc(&mc);
    Json(json!({ "ok": true })).into_response()
}

#[derive(Deserialize)]
struct SrvToggleBody { bot_id: String, enabled: bool }

async fn api_server_toggle_bot(AxumPath(id): AxumPath<String>, Json(body): Json<SrvToggleBody>) -> Response {
    let mut mc = load_mc();
    let Some(srv) = mc.get_mut(&id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"server not found"}))).into_response();
    };
    if body.enabled {
        srv.disabled_bots.retain(|b| b != &body.bot_id);
    } else if !srv.disabled_bots.contains(&body.bot_id) {
        srv.disabled_bots.push(body.bot_id.clone());
    }
    save_mc(&mc);
    Json(json!({ "ok": true })).into_response()
}

async fn api_server_remove_bot(AxumPath(id): AxumPath<String>, Json(body): Json<SrvBotBody>) -> Response {
    let mut mc = load_mc();
    let Some(srv) = mc.get_mut(&id) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error":"server not found"}))).into_response();
    };
    srv.extra_services.retain(|s| s.bot_id != body.bot_id);
    save_mc(&mc);
    Json(json!({ "ok": true })).into_response()
}

async fn api_remove_token(State(state): State<AppState>, Json(body): Json<serde_json::Value>) -> Response {
    let idx = body.get("index").and_then(|v| v.as_u64()).unwrap_or(999) as usize;
    let cfg = state.settings.load().await;
    let mut tokens = cfg.extra_tokens.clone();
    if idx < tokens.len() {
        tokens.remove(idx);
        state.settings.save(crate::settings::SettingsPatch {
            extra_tokens: Some(tokens),
            ..Default::default()
        }).await;
        state.restart_tx.notify_one();
    }
    Json(json!({ "ok": true })).into_response()
}

async fn api_get_tokens(State(state): State<AppState>) -> Json<serde_json::Value> {
    let cfg = state.settings.load().await;
    let masked: Vec<String> = cfg.extra_tokens.iter().map(|t| {
        if t.len() > 10 { format!("{}…{}", &t[..6], &t[t.len()-4..]) } else { "***".into() }
    }).collect();
    Json(json!({
        "ok": true,
        "extra_count": cfg.extra_tokens.len(),
        "total_pool": 1 + cfg.extra_tokens.len(),
        "tokens_masked": masked,
        "human_min_delay_s": cfg.human_min_delay_s,
        "human_jitter_s": cfg.human_jitter_s,
        "human_messages": cfg.human_messages,
        "human_msg_interval_min": cfg.human_msg_interval_min,
    }))
}

#[derive(Deserialize)]
struct SaveTokensBody {
    extra_tokens: Option<Vec<String>>,
    human_min_delay_s: Option<u64>,
    human_jitter_s: Option<u64>,
    human_messages: Option<bool>,
    human_msg_interval_min: Option<u64>,
}

async fn api_save_tokens(State(state): State<AppState>, Json(body): Json<SaveTokensBody>) -> Response {
    // APPEND new tokens to existing pool — don't replace
    let new_toks: Vec<String> = body.extra_tokens.unwrap_or_default()
        .into_iter().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()).collect();

    let cfg = state.settings.load().await;
    let mut merged = cfg.extra_tokens.clone();
    for t in new_toks {
        if !merged.contains(&t) { merged.push(t); }
    }

    state.settings.save(crate::settings::SettingsPatch {
        extra_tokens: Some(merged.clone()),
        human_min_delay_s: body.human_min_delay_s.map(|v| v.max(10)),
        human_jitter_s: body.human_jitter_s,
        human_messages: body.human_messages,
        human_msg_interval_min: body.human_msg_interval_min.map(|v| v.max(10)),
        ..Default::default()
    }).await;

    // Sync extra tokens to ALL cli bot data dirs (scan by directory pattern)
    if let Ok(cwd) = std::env::current_dir() {
        if let Ok(entries) = std::fs::read_dir(&cwd) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let dir_name = name.to_string_lossy();
                if dir_name.starts_with("autobump_data_") && entry.path().is_dir() {
                    let cli_settings = entry.path().join("settings.json");
                    if cli_settings.exists() {
                        let cli = crate::settings::SettingsStore::open(&entry.path());
                        cli.save(crate::settings::SettingsPatch {
                            extra_tokens: Some(merged.clone()),
                            ..Default::default()
                        }).await;
                        tracing::info!("token sync → {}: {} token(s)", dir_name, merged.len());
                    }
                }
            }
        }
    }
    // ALSO update autobump_config.json server profiles — CLI bot reads from there
    let mc_path = crate::server_config::config_path();
    let mut mc = crate::server_config::MultiConfig::load(&mc_path);
    for srv in mc.servers.iter_mut() {
        srv.extra_tokens = merged.clone();
    }
    mc.save(&mc_path);
    tracing::info!("token sync → autobump_config.json: {} server(s) updated", mc.servers.len());

    state.restart_tx.notify_one();
    Json(json!({ "ok": true, "total_tokens": 1 + merged.len() })).into_response()
}

async fn api_send_message(
    State(state): State<AppState>,
    Json(body): Json<SendMessageBody>,
) -> Response {
    let cfg = state.settings.load().await;
    if cfg.user_token.is_empty() {
        return (StatusCode::UNAUTHORIZED, Json(json!({"error":"no token set"}))).into_response();
    }
    let client = crate::discord::DiscordClient::new(
        &cfg.user_token,
        &cfg.token_kind,
        &body.channel_id,
        &cfg.guild_id,
    );
    match client.send_message(&body.channel_id, &body.content).await {
        Ok(()) => Json(json!({"ok": true})).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(json!({"error": e}))).into_response(),
    }
}

#[derive(Deserialize)]
struct DiscordLoginBody {
    email: String,
    password: String,
}

#[derive(Deserialize)]
struct DiscordMfaBody {
    ticket: String,
    code: String,
}

/// Build the standard headers Discord expects on auth endpoints.
fn discord_auth_headers(client: &reqwest::Client) -> reqwest::RequestBuilder {
    // X-Super-Properties is already in scope via the discord module's super_properties()
    // but we recompute inline here to avoid cross-module coupling
    use base64::Engine;
    let props = serde_json::json!({
        "os":"Windows","browser":"Chrome","device":"",
        "system_locale":"en-US",
        "browser_user_agent":"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        "browser_version":"131.0.0.0","os_version":"10",
        "referrer":"","referring_domain":"",
        "referrer_current":"","referring_domain_current":"",
        "release_channel":"stable","client_build_number":364780,
        "client_event_source":null
    });
    let sp = base64::engine::general_purpose::STANDARD.encode(props.to_string());
    client
        .post("") // placeholder — caller sets the real URL
        .header("Content-Type", "application/json")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .header("X-Super-Properties", sp)
        .header("X-Discord-Locale", "en-US")
        .header("Origin", "https://discord.com")
        .header("Referer", "https://discord.com/login")
}

/// POST /auth/discord-login — step 1: email + password → token or 2FA ticket.
async fn auth_discord_login(
    State(state): State<AppState>,
    Json(body): Json<DiscordLoginBody>,
) -> Response {
    if body.email.is_empty() || body.password.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"email and password required"}))).into_response();
    }

    use base64::Engine;
    let props = serde_json::json!({
        "os":"Windows","browser":"Chrome","device":"",
        "system_locale":"en-US",
        "browser_user_agent":"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        "browser_version":"131.0.0.0","os_version":"10",
        "referrer":"","referring_domain":"",
        "referrer_current":"","referring_domain_current":"",
        "release_channel":"stable","client_build_number":364780,
        "client_event_source":null
    });
    let sp = base64::engine::general_purpose::STANDARD.encode(props.to_string());

    let client = reqwest::Client::new();
    let payload = json!({
        "login": body.email.trim(),
        "password": body.password,
        "undelete": false,
        "captcha_key": null,
        "login_source": null,
        "gift_code_sku_id": null
    });

    let resp = match client
        .post("https://discord.com/api/v10/auth/login")
        .header("Content-Type", "application/json")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .header("X-Super-Properties", sp)
        .header("X-Discord-Locale", "en-US")
        .header("Origin", "https://discord.com")
        .header("Referer", "https://discord.com/login")
        .json(&payload)
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r)  => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("request failed: {e}")}))).into_response(),
    };

    let status = resp.status();
    let data: serde_json::Value = match resp.json().await {
        Ok(d)  => d,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("parse: {e}")}))).into_response(),
    };

    // 2FA required
    if data.get("mfa").and_then(|v| v.as_bool()).unwrap_or(false) {
        let ticket = data.get("ticket").and_then(|v| v.as_str()).unwrap_or("").to_string();
        return Json(json!({ "mfa": true, "ticket": ticket })).into_response();
    }

    // Captcha required — can't handle programmatically
    if let Some(ck) = data.get("captcha_key") {
        tracing::warn!("Discord login blocked by captcha: {ck}");
        return (StatusCode::FORBIDDEN, Json(json!({
            "error": "Discord is requiring a captcha. Try logging in normally in Discord first, then use Auto-detect."
        }))).into_response();
    }

    // Error from Discord
    if !status.is_success() {
        let msg = data.get("message").and_then(|v| v.as_str()).unwrap_or("login failed");
        let errors = data.get("errors");
        let detail = errors
            .and_then(|e| e.get("login").or_else(|| e.get("password")))
            .and_then(|f| f.get("_errors"))
            .and_then(|a| a.as_array())
            .and_then(|a| a.first())
            .and_then(|e| e.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or(msg);
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": detail }))).into_response();
    }

    // Success — got token
    if let Some(token) = data.get("token").and_then(|v| v.as_str()) {
        let tok = token.to_string();
        if let Err(e) = auth::save_to_keyring(&tok) {
            tracing::warn!("keyring write: {e}");
        }
        state.settings.set_live_token(tok, "raw".into()).await;
        state.restart_tx.notify_one();
        tracing::info!("Discord login via email/password — bot restarting");
        return Json(json!({ "ok": true })).into_response();
    }

    (StatusCode::BAD_GATEWAY, Json(json!({ "error": "unexpected response from Discord" }))).into_response()
}

/// POST /auth/discord-mfa — step 2: submit TOTP code with the ticket from step 1.
async fn auth_discord_mfa(
    State(state): State<AppState>,
    Json(body): Json<DiscordMfaBody>,
) -> Response {
    if body.ticket.is_empty() || body.code.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error":"ticket and code required"}))).into_response();
    }

    use base64::Engine;
    let props = serde_json::json!({
        "os":"Windows","browser":"Chrome","device":"",
        "system_locale":"en-US",
        "browser_user_agent":"Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
        "browser_version":"131.0.0.0","os_version":"10",
        "referrer":"","referring_domain":"",
        "referrer_current":"","referring_domain_current":"",
        "release_channel":"stable","client_build_number":364780,
        "client_event_source":null
    });
    let sp = base64::engine::general_purpose::STANDARD.encode(props.to_string());

    let client = reqwest::Client::new();
    let code = body.code.trim().replace(' ', "");

    let resp = match client
        .post("https://discord.com/api/v10/auth/mfa/totp")
        .header("Content-Type", "application/json")
        .header("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36")
        .header("X-Super-Properties", sp)
        .header("X-Discord-Locale", "en-US")
        .header("Origin", "https://discord.com")
        .header("Referer", "https://discord.com/login")
        .json(&json!({
            "code": code,
            "ticket": body.ticket,
            "login_source": null,
            "gift_code_sku_id": null
        }))
        .timeout(std::time::Duration::from_secs(15))
        .send()
        .await
    {
        Ok(r)  => r,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("request: {e}")}))).into_response(),
    };

    let status = resp.status();
    let data: serde_json::Value = match resp.json().await {
        Ok(d)  => d,
        Err(e) => return (StatusCode::BAD_GATEWAY, Json(json!({"error": format!("parse: {e}")}))).into_response(),
    };

    if !status.is_success() {
        let msg = data.get("message").and_then(|v| v.as_str()).unwrap_or("invalid 2FA code");
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": msg }))).into_response();
    }

    if let Some(token) = data.get("token").and_then(|v| v.as_str()) {
        let tok = token.to_string();
        if let Err(e) = auth::save_to_keyring(&tok) {
            tracing::warn!("keyring write: {e}");
        }
        state.settings.set_live_token(tok, "raw".into()).await;
        state.restart_tx.notify_one();
        tracing::info!("Discord MFA login complete — bot restarting");
        return Json(json!({ "ok": true })).into_response();
    }

    (StatusCode::BAD_GATEWAY, Json(json!({ "error": "no token in MFA response" }))).into_response()
}

/// POST /auth/logout — clear keyring token and stop the bot session.
async fn auth_logout(State(state): State<AppState>, Json(body): Json<AuthBody>) -> Response {
    if !check_auth(&state, &body.password).await {
        return unauthorized();
    }
    if let Err(e) = auth::clear_keyring() {
        tracing::warn!("keyring clear failed: {e}");
    }
    state.settings.set_live_token(String::new(), "raw".into()).await;
    state.restart_tx.notify_one();
    tracing::info!("token cleared from keyring — bot restarting");
    Json(json!({ "ok": true })).into_response()
}

/// GET /auth/status — returns whether a token is active and where it came from.
async fn auth_status(State(state): State<AppState>) -> Json<serde_json::Value> {
    let cfg = state.settings.load().await;
    let has_keyring = auth::load_from_keyring().is_some();
    Json(json!({
        "loggedIn": !cfg.user_token.is_empty(),
        "tokenKind": cfg.token_kind,
        "hasKeyringToken": has_keyring,
    }))
}

/// GET /auth/me — fetch the logged-in Discord user's profile via /users/@me.
/// Returns id, username, global_name, discriminator, avatar URL, banner URL, accent_color.
async fn auth_me(State(state): State<AppState>) -> Response {
    let cfg = state.settings.load().await;
    if cfg.user_token.is_empty() {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "no token set" })),
        )
            .into_response();
    }

    let auth_header = if cfg.token_kind == "bearer" {
        format!("Bearer {}", cfg.user_token)
    } else {
        cfg.user_token.clone()
    };

    let client = reqwest::Client::new();
    let resp = match client
        .get("https://discord.com/api/v9/users/@me")
        .header("Authorization", &auth_header)
        .header("User-Agent", "Mozilla/5.0")
        .timeout(std::time::Duration::from_secs(8))
        .send()
        .await
    {
        Ok(r) => r,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("request failed: {e}") })),
            )
                .into_response()
        }
    };

    let resp_status = resp.status();
    let body: serde_json::Value = match resp.json().await {
        Ok(b) => b,
        Err(e) => {
            return (
                StatusCode::BAD_GATEWAY,
                Json(json!({ "error": format!("parse failed: {e}") })),
            )
                .into_response()
        }
    };

    // Unauthorized — token expired or revoked
    if !resp_status.is_success() {
        let msg = body.get("message").and_then(|v| v.as_str()).unwrap_or("unauthorized");
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": format!("Discord: {msg}") })),
        )
            .into_response();
    }

    // Build CDN URLs from the raw hash fields
    let id = body.get("id").and_then(|v| v.as_str()).unwrap_or("");
    if id.is_empty() {
        // Token is invalid or expired — Discord returned a user object with no ID
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "error": "Token is invalid or expired. Please log in again." })),
        )
            .into_response();
    }
    let avatar_hash = body.get("avatar").and_then(|v| v.as_str()).unwrap_or("");
    let banner_hash = body.get("banner").and_then(|v| v.as_str()).unwrap_or("");
    let accent_color = body.get("accent_color").cloned().unwrap_or(serde_json::Value::Null);

    let avatar_url = if !avatar_hash.is_empty() {
        // Animated avatars use .gif
        let ext = if avatar_hash.starts_with("a_") { "gif" } else { "png" };
        format!("https://cdn.discordapp.com/avatars/{id}/{avatar_hash}.{ext}?size=256")
    } else {
        // Default avatar — index is (user_id >> 22) % 6 for new usernames, discriminator % 5 for old
        let discrim: u64 = body
            .get("discriminator")
            .and_then(|v| v.as_str())
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let idx = if discrim == 0 {
            id.parse::<u64>().unwrap_or(0) >> 22 % 6
        } else {
            discrim % 5
        };
        format!("https://cdn.discordapp.com/embed/avatars/{idx}.png")
    };

    let banner_url = if !banner_hash.is_empty() {
        let ext = if banner_hash.starts_with("a_") { "gif" } else { "png" };
        Some(format!("https://cdn.discordapp.com/banners/{id}/{banner_hash}.{ext}?size=600"))
    } else {
        None
    };

    Json(json!({
        "ok": true,
        "id": id,
        "username": body.get("username").and_then(|v| v.as_str()).unwrap_or(""),
        "global_name": body.get("global_name").and_then(|v| v.as_str()),
        "discriminator": body.get("discriminator").and_then(|v| v.as_str()).unwrap_or("0"),
        "avatar_url": avatar_url,
        "banner_url": banner_url,
        "accent_color": accent_color,
        "email": body.get("email").and_then(|v| v.as_str()),
        "verified": body.get("verified").and_then(|v| v.as_bool()).unwrap_or(false),
        "mfa_enabled": body.get("mfa_enabled").and_then(|v| v.as_bool()).unwrap_or(false),
        "premium_type": body.get("premium_type").and_then(|v| v.as_u64()).unwrap_or(0),
    }))
    .into_response()
}

// ── pages ──────────────────────────────────────────────────────────────────────

async fn page_dashboard() -> Html<&'static str> {
    Html(DASHBOARD_HTML)
}

async fn page_admin() -> Html<&'static str> {
    Html(ADMIN_HTML)
}

// ── embedded HTML ──────────────────────────────────────────────────────────────
// Same dark-themed UI as the Node version — identical CSS/JS.

const DASHBOARD_HTML: &str = include_str!("../templates/index.html");
const ADMIN_HTML: &str     = include_str!("../templates/admin.html");
