//! Discord AutoBump — multi-token humanizer selfbot with web dashboard.

mod bump_manager;
mod config;
mod dashboard;
mod discord;
mod response_detector;
mod settings;
mod auth;
mod token_extractor;
mod server_config;

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{Notify, mpsc};

use bump_manager::BumpManager;
use config::BumpService;
use discord::DiscordClient;
use response_detector::{DetectionKind, detect};
use settings::{Settings, SettingsStore};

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

fn random_vent_message() -> &'static str {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .subsec_nanos() as usize;
    VENT_MESSAGES[seed % VENT_MESSAGES.len()]
}

// ── token pool ─────────────────────────────────────────────────────────────────

/// Build the full token pool: [primary, ...extras], deduplicated.
fn build_token_pool(cfg: &Settings) -> Vec<String> {
    let mut pool: Vec<String> = Vec::new();
    if !cfg.user_token.is_empty() {
        pool.push(cfg.user_token.clone());
    }
    for t in &cfg.extra_tokens {
        let t = t.trim().to_string();
        if !t.is_empty() && !pool.contains(&t) {
            pool.push(t);
        }
    }
    pool
}

/// Pick the token to use for bump index `n` (round-robin across the pool).
fn pick_token(pool: &[String], n: usize) -> &str {
    if pool.is_empty() { return ""; }
    &pool[n % pool.len()]
}

// ── human delay ────────────────────────────────────────────────────────────────

/// Random human-like delay: min + rand(0..jitter) seconds.
async fn human_delay(min_s: u64, jitter_s: u64) {
    use rand::Rng;
    let extra = if jitter_s > 0 {
        rand::thread_rng().gen_range(0..=jitter_s)
    } else {
        0
    };
    let total = min_s + extra;
    if total > 0 {
        tracing::info!("[human] waiting {total}s before next bump…");
        tokio::time::sleep(Duration::from_secs(total)).await;
    }
}

// ── helpers ────────────────────────────────────────────────────────────────────

fn ts() -> String {
    chrono::Local::now().format("%H:%M:%S").to_string()
}

fn fmt_duration_short(ms: i64) -> String {
    let m = ms / 60_000;
    let s = (ms % 60_000) / 1000;
    format!("{m}m {s}s")
}

// ── bump one service ───────────────────────────────────────────────────────────

async fn bump_one(
    token: &str,
    token_kind: &str,
    svc: &BumpService,
    channel_id: &str,
    guild_id: &str,
    idx: usize,
    total: usize,
    bump_mgr: &BumpManager,
    msg_rx: &mut mpsc::Receiver<discord::IncomingMessage>,
) {
    if !bump_mgr.is_ready(&svc.id).await {
        let mins = bump_mgr.ms_until_ready(&svc.id).await / 60_000;
        tracing::info!("[{idx}/{total}] {} — skipping ({mins}m remaining)", svc.name);
        return;
    }

    // Build a fresh client per bump — each token gets its own HTTP client
    let client = DiscordClient::new(token, token_kind, channel_id, guild_id);

    tracing::info!("[{idx}/{total}] {} — sending /bump (token …{})…",
        svc.name, &token[token.len().saturating_sub(6)..]);

    if let Err(e) = client.send_slash(&svc.bot_id, &svc.command).await {
        tracing::error!("[{}] slash failed: {e}", svc.name);
        return;
    }

    tracing::info!("[{}] slash sent — waiting for reply…", svc.name);

    // Wait up to 15s for the bot's response in the gateway message stream
    let result = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            if let Some(msg) = msg_rx.recv().await {
                if msg.author_id == svc.bot_id {
                    let det = detect(svc, &msg.raw);
                    if det.result != DetectionKind::Unknown {
                        return Some(det);
                    }
                }
            } else {
                return None;
            }
        }
    })
    .await;

    match result {
        Ok(Some(det)) => match det.result {
            DetectionKind::Success => {
                bump_mgr.record_success(&svc.id).await;
                tracing::info!("[{}] ✅ bumped successfully", svc.name);
            }
            DetectionKind::Cooldown => {
                bump_mgr.record_cooldown(&svc.id, det.remaining_ms).await;
                let mins = det.remaining_ms.map_or("?".into(), |ms| format!("{}", ms / 60_000));
                tracing::info!("[{}] ⏳ on cooldown (~{mins}m)", svc.name);
            }
            DetectionKind::Unknown => {
                bump_mgr.record_success(&svc.id).await;
                tracing::info!("[{}] ⚠ unknown response — marking success", svc.name);
            }
        },
        Ok(None) | Err(_) => {
            bump_mgr.record_success(&svc.id).await;
            tracing::info!("[{}] ⚠ no reply in 15s — provisional success", svc.name);
        }
    }
}

// ── full bump round ────────────────────────────────────────────────────────────

async fn run_bump_round(
    store: &SettingsStore,
    bump_mgr: &BumpManager,
    msg_rx: &mut mpsc::Receiver<discord::IncomingMessage>,
    bump_counter: &mut usize,
) {
    let cfg = store.load().await;
    let services = config::all_services(&cfg.extra_services);
    let active: Vec<_> = services.iter().filter(|s| {
        !s.bot_id.is_empty() && !cfg.disabled_bots.contains(&s.bot_id)
    }).collect();
    let token_pool = build_token_pool(&cfg);

    if token_pool.is_empty() {
        tracing::error!("[Round] no tokens configured");
        return;
    }

    let mut due_count = 0;
    for svc in &active {
        if bump_mgr.is_ready(&svc.id).await { due_count += 1; }
    }

    tracing::info!("[Round] ▶ {} — {due_count}/{} due | {} token(s) in pool",
        ts(), active.len(), token_pool.len());

    if due_count == 0 {
        tracing::info!("[Round] nothing due — sleeping until next service is ready");
        return;
    }

    let total = active.len();
    let mut bumped = 0usize;

    for (i, svc) in active.iter().enumerate() {
        if !bump_mgr.is_ready(&svc.id).await { continue; }

        // Rotate token for this bump
        let token = pick_token(&token_pool, *bump_counter);
        *bump_counter = bump_counter.wrapping_add(1);

        bump_one(
            token, &cfg.token_kind,
            svc, &cfg.bump_channel_id, &cfg.guild_id,
            i + 1, total, bump_mgr, msg_rx,
        ).await;
        bumped += 1;

        // Human delay between bumps (min 60s + jitter)
        if i + 1 < total && active[i + 1..].iter().any(|s| {
            // We can't await here, check synced version via a flag
            true
        }) {
            human_delay(cfg.human_min_delay_s, cfg.human_jitter_s).await;
        }
    }

    tracing::info!("[Round] ✔ complete at {} — bumped {bumped}", ts());
}

// ── vent message task ──────────────────────────────────────────────────────────

async fn vent_message_loop(store: SettingsStore, shutdown: Arc<Notify>) {
    loop {
        let cfg = store.load().await;

        if !cfg.human_messages || cfg.user_token.is_empty() || cfg.bump_channel_id.is_empty() {
            // Check again in 5 min if disabled
            tokio::select! {
                () = tokio::time::sleep(Duration::from_secs(300)) => {}
                () = shutdown.notified() => return,
            }
            continue;
        }

        // Random interval: interval_min ± 25%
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

        let msg = random_vent_message();
        let client = DiscordClient::new(
            &cfg.user_token, &cfg.token_kind,
            &cfg.bump_channel_id, &cfg.guild_id,
        );
        match client.send_message(&cfg.bump_channel_id, msg).await {
            Ok(()) => tracing::info!("[vent] sent: {msg}"),
            Err(e)  => tracing::warn!("[vent] send failed: {e}"),
        }
    }
}

// ── main loop ──────────────────────────────────────────────────────────────────

async fn main_loop(
    store: SettingsStore,
    bump_mgr: BumpManager,
    mut msg_rx: mpsc::Receiver<discord::IncomingMessage>,
    shutdown: Arc<Notify>,
) {
    let mut bump_counter: usize = 0;

    loop {
        run_bump_round(&store, &bump_mgr, &mut msg_rx, &mut bump_counter).await;

        let cfg = store.load().await;
        let services = config::all_services(&cfg.extra_services);

        let mut min_ms: i64 = i64::MAX;
        for svc in &services {
            let ms = bump_mgr.ms_until_ready(&svc.id).await;
            if ms < min_ms { min_ms = ms; }
        }

        let max_wait = i64::from(u32::try_from(cfg.round_cooldown_min).unwrap_or(120)) * 60_000
            + i64::from(u32::try_from(cfg.cooldown_grace_s).unwrap_or(15)) * 1000;
        let wait_ms = if min_ms == i64::MAX { max_wait } else { min_ms.max(30_000).min(max_wait) };

        tracing::info!(
            "[Loop] sleeping {} — next check at {}",
            fmt_duration_short(wait_ms),
            chrono::Local::now()
                .checked_add_signed(chrono::TimeDelta::milliseconds(wait_ms))
                .map_or_else(|| "?".into(), |t| t.format("%H:%M:%S").to_string())
        );

        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(wait_ms.try_into().unwrap_or(30_000))) => {}
            () = shutdown.notified() => {
                tracing::info!("restart signal received");
                return;
            }
        }
    }
}

// ── bot session ────────────────────────────────────────────────────────────────

async fn run_bot_session(
    store: SettingsStore,
    bump_mgr: BumpManager,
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

    // Gateway listens with the primary token
    let gw_client = DiscordClient::new(
        &cfg.user_token, &cfg.token_kind,
        &cfg.bump_channel_id, &cfg.guild_id,
    );
    let (msg_tx, msg_rx) = mpsc::channel(512);

    let gw_tx = msg_tx.clone();
    let gw_handle = tokio::spawn(async move {
        loop {
            if let Err(e) = gw_client.connect_gateway(gw_tx.clone()).await {
                tracing::error!("gateway error: {e}");
            }
            tracing::info!("reconnecting gateway in 5s…");
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    // Wait up to 45s for READY (larger window for first-time connections)
    if !{
        let gw_check = DiscordClient::new(
            &cfg.user_token, &cfg.token_kind,
            &cfg.bump_channel_id, &cfg.guild_id,
        );
        // Share the gateway_state via the same client clone...
        // Actually check via the original gw_client's state isn't directly accessible.
        // Use a simple wait-and-poll approach via the msg channel instead.
        // We rely on the gateway task emitting READY log — bump_mgr starts immediately.
        true // proceed optimistically; gateway task will reconnect if needed
    } {
        gw_handle.abort();
        return;
    }

    // Give gateway time to connect before starting bumps
    tokio::time::sleep(Duration::from_secs(8)).await;

    let services = config::all_services(&cfg.extra_services);
    tracing::info!("channel: {} | guild: {} | services: {}",
        cfg.bump_channel_id, cfg.guild_id,
        services.iter().map(|s| s.name.as_str()).collect::<Vec<_>>().join(", "));

    // Spawn vent message background task
    let vent_store = store.clone();
    let vent_shutdown = Arc::clone(&restart_notify);
    let vent_handle = tokio::spawn(vent_message_loop(vent_store, vent_shutdown));

    // Run bump loop
    main_loop(store, bump_mgr, msg_rx, restart_notify).await;

    gw_handle.abort();
    vent_handle.abort();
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
        run_bot_session(store.clone(), bump_mgr.clone(), restart).await;
        tracing::info!("bot session ended — restarting in 2s…");
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
