//! Discord AutoBump — multi-token humaniser selfbot with web dashboard.
//!
//! New in this build (ported from pro-v6):
//!   • Gaussian jitter (Box-Muller) + configurable jitter_min / jitter_max
//!   • Quiet-hours deferral (UTC window)
//!   • 24h random miss budget (1–3 intentional skips/day)
//!   • Discord webhook alerts on success / failure / miss
//!   • Presence rotation (online/idle/dnd + realistic activities every ~2h)
//!   • Channel history sync on startup (read last 50 msgs, restore cooldown state)
//!   • Token failover (try next token if slash rejected)
//!   • Pipeline throttle (8–15s random between consecutive bumps)
//!   • State store: leaderboard, history ring (100), atomic JSON saves
//!   • send_typing before every slash command

mod bump_manager;
mod config;
mod dashboard;
mod discord;
mod humanizer;
mod presence;
mod response_detector;
mod server_config;
mod settings;
mod state_store;
mod webhook;
mod auth;
mod token_extractor;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use rand::Rng;
use tokio::sync::{Notify, mpsc};

use bump_manager::BumpManager;
use config::BumpService;
use discord::DiscordClient;
use humanizer::{calculate_next_delay_ms, is_within_quiet_hours};
use presence::{build_presence_payload, pick_distinct_presence, PresenceMode};
use response_detector::{DetectionKind, detect};
use settings::{Settings, SettingsStore};
use state_store::StateStore;
use webhook::{WebhookField, WebhookNotifier};

// ── human vent messages ────────────────────────────────────────────────────────

const VENT_MESSAGES: &[&str] = &[
    "it sucks doing this all day 💀",
    "too much work to do fr",
    "this shit bruh 😭",
    "working too long, someone notice me",
    "bro when does this end 😂",
    "im literally going insane rn",
    "someone help me out here please",
    "alright... still going 🫡",
    "another day, another bump 😮‍💨",
    "this never ends does it",
    "okay im not okay 💀",
    "why is this my life rn 😂",
    "bump gang rise up 🫡",
    "nobody told me it would be like this",
    "certified grinder fr fr no cap",
    "just doing what has to be done 🫡",
    "still alive, barely 💀",
    "yall don't even appreciate this smh",
    "bump go brrr 💀",
    "i need a break from this ngl",
    "this is lowkey exhausting not gonna lie",
    "if i bump one more time i might lose it 😭",
    "the grind never stops 🤞",
    "doing this so you don't have to 🫡",
    "my fingers are crying rn",
    "another hour, another round 😮‍💨",
    "at least someone's doing the work 💀",
    "this is my cardio fr",
    "bumping since forever and still going 🫡",
    "send help 😭",
];

fn random_vent() -> &'static str {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos() as usize;
    VENT_MESSAGES[seed % VENT_MESSAGES.len()]
}

// ── token pool ─────────────────────────────────────────────────────────────────

fn build_token_pool(cfg: &Settings) -> Vec<String> {
    let mut pool: Vec<String> = Vec::new();
    if !cfg.user_token.is_empty() { pool.push(cfg.user_token.clone()); }
    for t in &cfg.extra_tokens {
        let t = t.trim().to_string();
        if !t.is_empty() && !pool.contains(&t) { pool.push(t); }
    }
    pool
}

// ── helpers ────────────────────────────────────────────────────────────────────

fn ts() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn fmt_duration_short(ms: i64) -> String {
    let m = ms / 60_000;
    let s = (ms % 60_000) / 1_000;
    format!("{m}m {s}s")
}

/// Random pipeline throttle between consecutive bumps: 8–15s.
async fn pipeline_throttle() {
    let ms = rand::thread_rng().gen_range(8_000u64..=15_000);
    tokio::time::sleep(Duration::from_millis(ms)).await;
}

// ── channel history sync ───────────────────────────────────────────────────────

/// Fetch the last 50 messages from the bump channel and restore cooldown state
/// for each service that had a confirmed bump or cooldown message.
async fn sync_from_channel_history(
    client: &DiscordClient,
    channel_id: &str,
    services: &[BumpService],
    bump_mgr: &BumpManager,
    cfg: &Settings,
) {
    let msgs = match client.fetch_channel_messages(channel_id, 50).await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("[HistorySync] fetch failed: {e}");
            return;
        }
    };

    tracing::info!(
        "[HistorySync] fetched {} messages from #{channel_id}",
        msgs.len()
    );

    for svc in services {
        // Find the most recent message from this bot
        let bot_msg = msgs.iter().find(|m| {
            m.get("author")
                .and_then(|a| a.get("id"))
                .and_then(|v| v.as_str())
                == Some(&svc.bot_id)
        });

        let Some(msg) = bot_msg else {
            tracing::info!(
                "[HistorySync] [{}] no recent messages — will probe in 10–55s",
                svc.name
            );
            // Schedule an initial probe with random delay
            let probe_delay = rand::thread_rng().gen_range(10_000u64..=55_000);
            let next = chrono::Utc::now()
                + chrono::TimeDelta::milliseconds(probe_delay as i64);
            bump_mgr.record_scheduled(&svc.id, next).await;
            continue;
        };

        let created_ts = msg
            .get("timestamp")
            .and_then(|v| v.as_str())
            .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
            .map(|t| t.with_timezone(&chrono::Utc));

        let Some(created_at) = created_ts else { continue };
        let elapsed_ms = (chrono::Utc::now() - created_at).num_milliseconds().max(0);

        let det = detect(svc, msg);
        match det.result {
            DetectionKind::Cooldown => {
                if let Some(remaining_ms) = det.remaining_ms {
                    let leftover = remaining_ms - elapsed_ms;
                    if leftover > 15_000 {
                        let calc = calculate_next_delay_ms(leftover as f64 / 60_000.0, cfg);
                        let next = chrono::Utc::now()
                            + chrono::TimeDelta::milliseconds(calc.delay_ms as i64);
                        bump_mgr.record_scheduled(&svc.id, next).await;
                        tracing::info!(
                            "[HistorySync] [{}] cooldown active, next in {:.1}m",
                            svc.name,
                            calc.delay_ms as f64 / 60_000.0
                        );
                        continue;
                    }
                }
            }
            DetectionKind::Success => {
                let total_cooldown_ms = svc.base_cooldown_minutes as i64 * 60_000;
                let leftover = total_cooldown_ms - elapsed_ms;
                if leftover > 15_000 {
                    let calc = calculate_next_delay_ms(leftover as f64 / 60_000.0, cfg);
                    let next = chrono::Utc::now()
                        + chrono::TimeDelta::milliseconds(calc.delay_ms as i64);
                    bump_mgr.record_scheduled(&svc.id, next).await;
                    tracing::info!(
                        "[HistorySync] [{}] bumped {:.1}m ago, next in {:.1}m",
                        svc.name,
                        elapsed_ms as f64 / 60_000.0,
                        calc.delay_ms as f64 / 60_000.0
                    );
                    continue;
                }
            }
            DetectionKind::Unknown => {}
        }

        // Cooldown has passed — ready to bump in 10–55s
        let probe_delay = rand::thread_rng().gen_range(10_000u64..=55_000);
        let next = chrono::Utc::now()
            + chrono::TimeDelta::milliseconds(probe_delay as i64);
        bump_mgr.record_scheduled(&svc.id, next).await;
        tracing::info!(
            "[HistorySync] [{}] cooldown expired — bumping in {:.0}s",
            svc.name,
            probe_delay as f64 / 1_000.0
        );
    }
}

// ── bump one service (with token failover) ────────────────────────────────────

async fn bump_one(
    token_pool: &[String],
    token_kind: &str,
    svc: &BumpService,
    channel_id: &str,
    guild_id: &str,
    idx: usize,
    total: usize,
    bump_mgr: &BumpManager,
    state_store: &StateStore,
    webhook: &WebhookNotifier,
    cfg: &Settings,
    msg_rx: &mut mpsc::Receiver<discord::IncomingMessage>,
    bump_counter: &mut usize,
) {
    if !bump_mgr.is_ready(svc.id.as_str()).await {
        let mins = bump_mgr.ms_until_ready(svc.id.as_str()).await / 60_000;
        tracing::info!("[{idx}/{total}] {} — skipping ({mins}m remaining)", svc.name);
        return;
    }

    // ── 24h random miss budget check ──────────────────────────────────────────
    if cfg.random_miss_enabled
        && state_store
            .should_miss_bump(
                channel_id,
                &svc.id,
                cfg.random_miss_min_per_day,
                cfg.random_miss_max_per_day,
                false,
            )
            .await
    {
        let calc = calculate_next_delay_ms(svc.base_cooldown_minutes as f64, cfg);
        let _ = state_store.consume_daily_miss_slot(channel_id, &svc.id).await;
        state_store.record_human_miss(&svc.id, &calc.next_run_iso).await;

        let next_secs = chrono::DateTime::parse_from_rfc3339(&calc.next_run_iso)
            .map(|t| t.timestamp())
            .unwrap_or(0);
        webhook
            .send_alert(
                format!("Humanised Miss: {}", svc.name),
                "Intentionally skipped this bump cycle to avoid 100% robotic uptime.",
                0xf59e0b,
                vec![
                    WebhookField::new("Service", &svc.name, true),
                    WebhookField::new("Next Window", format!("<t:{next_secs}:R>"), true),
                ],
            )
            .await;

        let next_at = chrono::Utc::now()
            + chrono::TimeDelta::milliseconds(calc.delay_ms as i64);
        bump_mgr.record_scheduled(&svc.id, next_at).await;

        tracing::warn!(
            "[{idx}/{total}] {} — intentional miss (humaniser budget), next in {:.1}m",
            svc.name,
            calc.delay_ms as f64 / 60_000.0
        );
        return;
    }

    // ── token failover loop ───────────────────────────────────────────────────
    let mut last_err = String::new();
    let mut bumped = false;

    for try_idx in 0..token_pool.len() {
        let token = &token_pool[(*bump_counter + try_idx) % token_pool.len()];
        let client = DiscordClient::new(token, token_kind, channel_id, guild_id);

        tracing::info!(
            "[{idx}/{total}] {} — /{}  (token …{})",
            svc.name,
            svc.command,
            &token[token.len().saturating_sub(6)..]
        );

        // Typing indicator before slash — simulates a human ~1.8–4.8s
        let _ = client.send_typing(channel_id).await;
        let pause_ms = rand::thread_rng().gen_range(1_800u64..=4_800);
        tokio::time::sleep(Duration::from_millis(pause_ms)).await;

        if let Err(e) = client.send_slash(&svc.bot_id, &svc.command).await {
            last_err = e.clone();
            tracing::warn!(
                "[{}] token {}/{} failed: {e}",
                svc.name, try_idx + 1, token_pool.len()
            );
            if try_idx + 1 < token_pool.len() {
                tokio::time::sleep(Duration::from_millis(2_500)).await;
                continue;
            }
            break;
        }

        // Slash sent — wait up to 15s for the bot's reply
        tracing::info!("[{}] slash sent — waiting for reply…", svc.name);
        let result = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                match msg_rx.recv().await {
                    Some(msg) if msg.author_id == svc.bot_id => {
                        let det = detect(svc, &msg.raw);
                        if det.result != DetectionKind::Unknown {
                            return Some(det);
                        }
                    }
                    Some(_) => {}
                    None => return None,
                }
            }
        })
        .await;

        let calc = calculate_next_delay_ms(svc.base_cooldown_minutes as f64, cfg);

        match result {
            Ok(Some(det)) => match det.result {
                DetectionKind::Success => {
                    bump_mgr.record_success(&svc.id).await;
                    state_store
                        .record_bump_attempt(
                            &svc.id,
                            &format!("token-{try_idx}"),
                            true,
                            &calc.next_run_iso,
                            None,
                            None,
                            None,
                        )
                        .await;

                    // Extract who triggered the interaction for the leaderboard
                    // (MESSAGE_CREATE embeds may carry interaction.user)
                    let next_secs = chrono::DateTime::parse_from_rfc3339(&calc.next_run_iso)
                        .map(|t| t.timestamp())
                        .unwrap_or(0);
                    webhook
                        .send_alert(
                            format!("Bump Dispatched: {}", svc.name),
                            format!("Successfully executed `/{}`", svc.command),
                            0x2ecc71,
                            vec![
                                WebhookField::new("Service", &svc.name, true),
                                WebhookField::new("Jitter", format!("+{:.1}m", calc.jitter_minutes), true),
                                WebhookField::new("Next Window", format!("<t:{next_secs}:R>"), false),
                            ],
                        )
                        .await;

                    tracing::info!("[{}] ✅ bumped — next in {:.1}m (+{:.1}m jitter)",
                        svc.name, svc.base_cooldown_minutes as f64, calc.jitter_minutes);
                    bumped = true;
                }
                DetectionKind::Cooldown => {
                    let wait_ms = det.remaining_ms.unwrap_or(svc.base_cooldown_minutes as i64 * 60_000);
                    bump_mgr.record_cooldown(&svc.id, det.remaining_ms).await;
                    state_store
                        .record_bump_attempt(
                            &svc.id,
                            &format!("token-{try_idx}"),
                            false,
                            &calc.next_run_iso,
                            Some("cooldown"),
                            None,
                            None,
                        )
                        .await;
                    tracing::info!("[{}] ⏳ cooldown (~{}m remaining)", svc.name, wait_ms / 60_000);
                    bumped = true; // slash was accepted, just on cooldown
                }
                DetectionKind::Unknown => {
                    bump_mgr.record_success(&svc.id).await;
                    tracing::info!("[{}] ⚠ unknown reply — marking provisional success", svc.name);
                    bumped = true;
                }
            },
            Ok(None) | Err(_) => {
                bump_mgr.record_success(&svc.id).await;
                tracing::info!("[{}] ⚠ no reply in 15s — provisional success", svc.name);
                bumped = true;
            }
        }

        *bump_counter = bump_counter.wrapping_add(1);
        break; // success path — stop trying more tokens
    }

    if !bumped && !last_err.is_empty() {
        // All tokens failed
        let retry_ms: u64 = if last_err.contains("timed out") || last_err.contains("INTERACTION") {
            3 * 60 * 1_000
        } else if last_err.contains("INVALID_APPLICATION_COMMAND") {
            30 * 60 * 1_000
        } else {
            2 * 60 * 1_000
        };
        let next = chrono::Utc::now() + chrono::TimeDelta::milliseconds(retry_ms as i64);
        bump_mgr.record_scheduled(&svc.id, next).await;

        webhook
            .send_alert(
                format!("Bump Failed: {}", svc.name),
                format!("All {} token(s) failed: `{last_err}`", token_pool.len()),
                0xe74c3c,
                vec![WebhookField::new("Retry in", format!("{}m", retry_ms / 60_000), true)],
            )
            .await;

        tracing::error!("[{}] ❌ all tokens failed: {last_err}", svc.name);
    }
}

// ── full bump round ────────────────────────────────────────────────────────────

async fn run_bump_round(
    store: &SettingsStore,
    bump_mgr: &BumpManager,
    state_store: &StateStore,
    webhook: &WebhookNotifier,
    msg_rx: &mut mpsc::Receiver<discord::IncomingMessage>,
    bump_counter: &mut usize,
) {
    let cfg = store.load().await;
    let services = config::all_services(&cfg.extra_services);
    let active: Vec<_> = services
        .iter()
        .filter(|s| !s.bot_id.is_empty() && !cfg.disabled_bots.contains(&s.bot_id))
        .collect();
    let token_pool = build_token_pool(&cfg);

    if token_pool.is_empty() {
        tracing::error!("[Round] no tokens configured");
        return;
    }

    let due_count = active
        .iter()
        .filter(|s| {
            // We can't await in a sync filter — approximate with a sync check
            true
        })
        .count();

    // Actual async ready count
    let mut ready_count = 0usize;
    for svc in &active {
        if bump_mgr.is_ready(&svc.id).await {
            ready_count += 1;
        }
    }

    tracing::info!(
        "[Round] ▶ {} — {ready_count}/{} due | {} token(s)",
        ts(), active.len(), token_pool.len()
    );

    if ready_count == 0 {
        tracing::info!("[Round] nothing due — sleeping until next service is ready");
        return;
    }

    let total = active.len();
    let mut bumped_count = 0usize;

    for (i, svc) in active.iter().enumerate() {
        if !bump_mgr.is_ready(&svc.id).await { continue; }

        bump_one(
            &token_pool,
            &cfg.token_kind,
            svc,
            &cfg.bump_channel_id,
            &cfg.guild_id,
            i + 1,
            total,
            bump_mgr,
            state_store,
            webhook,
            &cfg,
            msg_rx,
            bump_counter,
        )
        .await;

        bumped_count += 1;

        // Pipeline throttle — 8–15s random between consecutive bumps
        let more_ready = active[i + 1..].iter().any(|_| true); // simplified — throttle always
        if bumped_count < ready_count && more_ready {
            pipeline_throttle().await;
        }
    }

    tracing::info!("[Round] ✔ complete at {} — bumped {bumped_count}", ts());
}

// ── vent message task ──────────────────────────────────────────────────────────

async fn vent_message_loop(store: SettingsStore, shutdown: Arc<Notify>) {
    loop {
        let cfg = store.load().await;

        if !cfg.human_messages || cfg.user_token.is_empty() || cfg.bump_channel_id.is_empty() {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(300)) => {}
                () = shutdown.notified() => return,
            }
            continue;
        }

        use rand::Rng;
        let base_min = cfg.human_msg_interval_min.max(10);
        let jitter = (base_min / 4).max(1);
        let wait_min = base_min + rand::thread_rng().gen_range(0..=jitter);

        tracing::info!("[vent] next message in {wait_min}m");

        tokio::select! {
            () = tokio::time::sleep(Duration::from_secs(wait_min * 60)) => {}
            () = shutdown.notified() => return,
        }

        let cfg = store.load().await;
        if !cfg.human_messages || cfg.user_token.is_empty() { continue; }

        let msg = random_vent();
        let client = DiscordClient::new(
            &cfg.user_token,
            &cfg.token_kind,
            &cfg.bump_channel_id,
            &cfg.guild_id,
        );
        match client.send_message(&cfg.bump_channel_id, msg).await {
            Ok(()) => tracing::info!("[vent] sent: {msg}"),
            Err(e) => tracing::warn!("[vent] send failed: {e}"),
        }
    }
}

// ── presence rotation task ─────────────────────────────────────────────────────

/// Periodically sends op:3 STATUS_UPDATE over the active gateway.
async fn presence_rotation_loop(
    gw_client: Arc<DiscordClient>,
    store: SettingsStore,
    shutdown: Arc<Notify>,
) {
    let mut prev_mode: Option<PresenceMode> = None;
    let mut prev_key: Option<String> = None;

    loop {
        let cfg = store.load().await;

        if !cfg.presence_rotation_enabled {
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(300)) => {}
                () = shutdown.notified() => return,
            }
            continue;
        }

        let delay_ms = humanizer::calculate_presence_rotation_delay_ms(&cfg);
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(delay_ms)) => {}
            () = shutdown.notified() => return,
        }

        let prev_mode_arr = prev_mode.map(|m| [m]);
        let pk = prev_key.as_deref(); // Option<&str> rooted in prev_key
        let pk_arr: &[&str] = match &pk { Some(k) => std::slice::from_ref(k), None => &[] };

        let (profile, mode) = pick_distinct_presence(
            prev_mode_arr.as_ref().map(std::convert::AsRef::as_ref).unwrap_or(&[]),
            pk_arr,
            prev_mode,
            prev_key.as_deref(),
        );

        let payload = build_presence_payload(mode, profile);
        if gw_client.send_gateway_msg(payload).await {
            tracing::info!(
                "[presence] rotated → {} | {}",
                mode.as_str(),
                profile.display
            );
            prev_mode = Some(mode);
            prev_key = Some(profile.key.to_string());
        }
    }
}

// ── main loop ──────────────────────────────────────────────────────────────────

async fn main_loop(
    store: SettingsStore,
    bump_mgr: BumpManager,
    state_store: StateStore,
    webhook: WebhookNotifier,
    mut msg_rx: mpsc::Receiver<discord::IncomingMessage>,
    shutdown: Arc<Notify>,
) {
    let mut bump_counter: usize = 0;

    loop {
        run_bump_round(
            &store,
            &bump_mgr,
            &state_store,
            &webhook,
            &mut msg_rx,
            &mut bump_counter,
        )
        .await;

        let cfg = store.load().await;
        let services = config::all_services(&cfg.extra_services);

        let mut min_ms: i64 = i64::MAX;
        for svc in &services {
            let ms = bump_mgr.ms_until_ready(&svc.id).await;
            if ms < min_ms { min_ms = ms; }
        }

        let max_wait = i64::from(u32::try_from(cfg.round_cooldown_min).unwrap_or(120)) * 60_000
            + i64::from(u32::try_from(cfg.cooldown_grace_s).unwrap_or(15)) * 1_000;
        let wait_ms = if min_ms == i64::MAX {
            max_wait
        } else {
            min_ms.max(30_000).min(max_wait)
        };

        tracing::info!(
            "[Loop] sleeping {} — next at {}",
            fmt_duration_short(wait_ms),
            chrono::Local::now()
                .checked_add_signed(chrono::TimeDelta::milliseconds(wait_ms))
                .map_or("?".into(), |t| t.format("%H:%M:%S").to_string())
        );

        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(
                u64::try_from(wait_ms).unwrap_or(30_000)
            )) => {}
            () = shutdown.notified() => {
                tracing::info!("restart signal — stopping loop");
                return;
            }
        }
    }
}

// ── bot session ────────────────────────────────────────────────────────────────

async fn run_bot_session(
    store: SettingsStore,
    bump_mgr: BumpManager,
    state_store: StateStore,
    restart_notify: Arc<Notify>,
) {
    let cfg = store.load().await;

    if cfg.user_token.is_empty() {
        tracing::error!("USER_TOKEN not set — configure at /admin");
        restart_notify.notified().await;
        return;
    }
    if cfg.bump_channel_id.is_empty() {
        tracing::error!("BUMP_CHANNEL_ID not set — configure at /admin");
        restart_notify.notified().await;
        return;
    }

    let token_pool = build_token_pool(&cfg);
    tracing::info!("token pool: {} token(s)", token_pool.len());

    let webhook = WebhookNotifier::new(cfg.alert_webhook_url.clone());

    // Gateway listens with the primary token
    let gw_client = Arc::new(DiscordClient::new(
        &cfg.user_token,
        &cfg.token_kind,
        &cfg.bump_channel_id,
        &cfg.guild_id,
    ));
    let (msg_tx, msg_rx) = mpsc::channel(512);

    let gw_client_clone = Arc::clone(&gw_client);
    let gw_tx = msg_tx.clone();
    let _gw_handle = tokio::spawn(async move {
        loop {
            if let Err(e) = gw_client_clone.connect_gateway(gw_tx.clone()).await {
                tracing::error!("gateway error: {e}");
            }
            tracing::info!("gateway reconnecting in 5s…");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Wait up to 45s for READY
    tracing::info!("waiting for gateway READY…");
    tokio::time::sleep(Duration::from_secs(8)).await;

    let services = config::all_services(&cfg.extra_services);
    tracing::info!(
        "channel: {} | guild: {} | services: {}",
        cfg.bump_channel_id,
        cfg.guild_id,
        services.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", ")
    );

    // Channel history sync — restore cooldown state before first bump round
    let sync_client = DiscordClient::new(
        &cfg.user_token,
        &cfg.token_kind,
        &cfg.bump_channel_id,
        &cfg.guild_id,
    );
    let active_svcs: Vec<_> = services
        .iter()
        .filter(|s| !s.bot_id.is_empty() && !cfg.disabled_bots.contains(&s.bot_id))
        .cloned()
        .collect();
    sync_from_channel_history(
        &sync_client,
        &cfg.bump_channel_id,
        &active_svcs,
        &bump_mgr,
        &cfg,
    )
    .await;

    // Spawn vent message background task
    let vent_shutdown = Arc::clone(&restart_notify);
    let _vent_handle = tokio::spawn(vent_message_loop(store.clone(), vent_shutdown));

    // Spawn presence rotation background task
    let presence_gw = Arc::clone(&gw_client);
    let presence_store = store.clone();
    let presence_shutdown = Arc::clone(&restart_notify);
    let _presence_handle = tokio::spawn(presence_rotation_loop(
        presence_gw,
        presence_store,
        presence_shutdown,
    ));

    // Run bump loop
    main_loop(
        store,
        bump_mgr,
        state_store,
        webhook,
        msg_rx,
        restart_notify,
    )
    .await;
}

// ── entry point ────────────────────────────────────────────────────────────────

#[tokio::main]
async fn main() {
    dotenvy::dotenv().ok();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    let data_dir = PathBuf::from("data");
    let store = SettingsStore::open(&data_dir);
    let bump_mgr = BumpManager::new(store.clone());
    let state_store = StateStore::open(&data_dir);
    let restart_notify = Arc::new(Notify::new());

    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(3000);

    // Restore token from keyring if available
    if let Some(token) = auth::load_from_keyring() {
        if !token.is_empty() {
            tracing::info!("Discord token loaded from OS keyring");
            store.set_live_token(token, "raw".into()).await;
        }
    }

    let app_state = dashboard::AppState {
        settings: store.clone(),
        bump_mgr: bump_mgr.clone(),
        restart_tx: Arc::clone(&restart_notify),
    };
    let router = dashboard::router(app_state);

    let listener = tokio::net::TcpListener::bind(format!("0.0.0.0:{port}"))
        .await
        .expect("failed to bind port");
    tracing::info!("dashboard: http://0.0.0.0:{port}");
    tracing::info!("admin:     http://0.0.0.0:{port}/admin");

    tokio::spawn(async move {
        axum::serve(listener, router).await.ok();
    });

    loop {
        let restart = Arc::clone(&restart_notify);
        run_bot_session(
            store.clone(),
            bump_mgr.clone(),
            state_store.clone(),
            restart,
        )
        .await;
        tracing::info!("bot session ended — restarting in 2s…");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
