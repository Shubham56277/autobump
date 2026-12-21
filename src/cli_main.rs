//! AutoBump CLI — interactive multi-server selfbot manager.
//!
//! Run with:  cargo run --bin ab
//!
//! Config stored in ./autobump_config.json (next to the binary).
//! Tokens are stored in plain text — keep the config file private.

use std::sync::Arc;
use std::time::Duration;

use console::{style, Term};
use dialoguer::{
    theme::ColorfulTheme, Confirm, Input, Password, Select,
};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

// ── re-use library modules ─────────────────────────────────────────────────────
use discord_autobump::bump_manager::BumpManager;
use discord_autobump::config;
use discord_autobump::discord::DiscordClient;
use discord_autobump::response_detector::{DetectionKind, detect};
use discord_autobump::settings::{Settings, SettingsPatch, SettingsStore};

// ── CLI config ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerProfile {
    pub id: String,
    pub name: String,
    pub token: String,
    pub extra_tokens: Vec<String>,
    pub bump_channel_id: String,
    pub guild_id: String,
    pub human_min_delay_s: u64,
    pub human_jitter_s: u64,
    pub human_messages: bool,
    pub human_msg_interval_min: u64,
    pub round_cooldown_min: u64,
}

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
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Default)]
pub struct CliConfig {
    pub servers: Vec<ServerProfile>,
}

impl CliConfig {
    pub fn load() -> Self {
        let path = config_path();
        if path.exists() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(cfg) = serde_json::from_str(&text) {
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn save(&self) {
        let path = config_path();
        if let Some(p) = path.parent() {
            std::fs::create_dir_all(p).ok();
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            if let Err(e) = std::fs::write(&path, json) {
                eprintln!("failed to save config: {e}");
            }
        }
    }
}

fn config_path() -> std::path::PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("autobump_config.json")))
        .unwrap_or_else(|| std::path::PathBuf::from("autobump_config.json"))
}

fn new_id() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("srv_{ts}")
}

// ── entry point ────────────────────────────────────────────────────────────────

fn main() {
    let term = Term::stdout();
    let theme = ColorfulTheme::default();

    loop {
        term.clear_screen().ok();
        print_header();

        let mut cfg = CliConfig::load();

        if cfg.servers.is_empty() {
            println!("  {}", style("No servers configured yet.").dim());
            println!();
        } else {
            println!("  {} server(s) configured:\n", cfg.servers.len());
            for (i, s) in cfg.servers.iter().enumerate() {
                let tokens = 1 + s.extra_tokens.len();
                println!(
                    "  {} {}  {} · {} token(s)",
                    style(format!("[{}]", i + 1)).cyan().bold(),
                    style(&s.name).bold(),
                    style(format!("ch:{}", truncate(&s.bump_channel_id, 10))).dim(),
                    tokens
                );
            }
            println!();
        }

        let mut menu: Vec<String> = cfg
            .servers
            .iter()
            .map(|s| format!("  Manage — {}", s.name))
            .collect();
        menu.push(format!("  {} Add new server", style("+").green().bold()));
        if cfg.servers.len() > 1 {
            menu.push(format!("  {} Start ALL servers", style("▶").green().bold()));
        }
        menu.push(format!("  {} Exit", style("×").dim()));

        let sel = Select::with_theme(&theme)
            .with_prompt("Choose")
            .items(&menu)
            .default(0)
            .interact_on(&term);

        let sel = match sel {
            Ok(s) => s,
            Err(_) => break,
        };

        let n = cfg.servers.len();
        let add_idx = n;
        let start_all_idx = if n > 1 { n + 1 } else { usize::MAX };
        let exit_idx = if n > 1 { n + 2 } else { n + 1 };

        if sel < n {
            // Server selected
            server_menu(&term, &theme, &mut cfg, sel);
        } else if sel == add_idx {
            if let Some(profile) = setup_wizard(&term, &theme) {
                term.clear_screen().ok();
                cfg.servers.push(profile.clone());
                cfg.save();
                println!(
                    "\n  {} Server {} saved permanently.\n",
                    style("✅").green(),
                    style(&profile.name).bold()
                );
                pause(&term);
            }
        } else if sel == start_all_idx {
            start_all_servers(&term, cfg.servers.clone());
        } else if sel == exit_idx {
            term.clear_screen().ok();
            println!("  {}  absolute olliE, see you later.\n", style("👋").bold());
            break;
        }
    }
}

// ── header ─────────────────────────────────────────────────────────────────────

fn print_header() {
    println!();
    println!(
        "  {}",
        style("AutoBump  ·  Multi-server Discord Selfbot Bumper").bold().cyan()
    );
    println!("  {}", style("─".repeat(48)).dim());
    println!();
}

// ── server menu ────────────────────────────────────────────────────────────────

fn server_menu(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    loop {
        term.clear_screen().ok();
        print_header();

        let s = &cfg.servers[idx];
        println!(
            "  {} {}\n",
            style("Server:").dim(),
            style(&s.name).bold().cyan()
        );
        println!(
            "  Token:    {}…{}",
            &s.token[..s.token.len().min(10)],
            &s.token[s.token.len().saturating_sub(6)..]
        );
        println!("  Channel:  {}", s.bump_channel_id);
        println!("  Guild:    {}", if s.guild_id.is_empty() { "not set".into() } else { s.guild_id.clone() });
        println!(
            "  Pool:     {} token(s)   ({} extra)",
            1 + s.extra_tokens.len(),
            s.extra_tokens.len()
        );
        println!(
            "  Humanizer: {}s min + {}s jitter",
            s.human_min_delay_s, s.human_jitter_s
        );
        println!();

        let items = vec![
            format!("  {} Start bumping", style("▶").green().bold()),
            format!("  {} Add extra token", style("+").cyan()),
            format!("  {} View / remove tokens", style("≡").cyan()),
            format!("  {} Edit humanizer settings", style("⚙").cyan()),
            format!("  {} Edit channel / guild ID", style("✎").cyan()),
            format!("  {} Rename server", style("✎").dim()),
            format!("  {} Delete this server", style("✕").red()),
            format!("  {} Back to main menu", style("←").dim()),
        ];

        let sel = match Select::with_theme(theme)
            .with_prompt("Choose")
            .items(&items)
            .default(0)
            .interact_on(term)
        {
            Ok(s) => s,
            Err(_) => return,
        };

        match sel {
            0 => {
                // Start bumping this server
                let profile = cfg.servers[idx].clone();
                run_server_interactive(term, profile);
            }
            1 => {
                // Add token
                term.clear_screen().ok();
                println!("\n  {} Add extra token for rotation\n", style("+ Token").cyan().bold());
                println!("  {} Tokens rotate round-robin per bump.\n", style("ℹ").dim());
                let token: String = match Password::with_theme(theme)
                    .with_prompt("  Paste token (hidden)")
                    .interact_on(term)
                {
                    Ok(t) => t.trim().to_string(),
                    Err(_) => continue,
                };
                if !token.is_empty() {
                    cfg.servers[idx].extra_tokens.push(token);
                    cfg.save();
                    println!("\n  {} Token added. Pool is now {} token(s).",
                        style("✅").green(),
                        1 + cfg.servers[idx].extra_tokens.len()
                    );
                    pause(term);
                }
            }
            2 => {
                // View / remove tokens
                token_manager(term, theme, cfg, idx);
            }
            3 => {
                // Edit humanizer
                humanizer_editor(term, theme, cfg, idx);
            }
            4 => {
                // Edit channel / guild
                channel_editor(term, theme, cfg, idx);
            }
            5 => {
                // Rename
                let new_name: String = match Input::with_theme(theme)
                    .with_prompt("  New server name")
                    .default(cfg.servers[idx].name.clone())
                    .interact_on(term)
                {
                    Ok(n) => n,
                    Err(_) => continue,
                };
                cfg.servers[idx].name = new_name;
                cfg.save();
            }
            6 => {
                // Delete
                let confirm = Confirm::with_theme(theme)
                    .with_prompt(format!("  Delete {}? This cannot be undone.", cfg.servers[idx].name))
                    .default(false)
                    .interact_on(term)
                    .unwrap_or(false);
                if confirm {
                    cfg.servers.remove(idx);
                    cfg.save();
                    return;
                }
            }
            _ => return,
        }
    }
}

// ── token manager ──────────────────────────────────────────────────────────────

fn token_manager(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    term.clear_screen().ok();
    print_header();

    let s = &cfg.servers[idx];
    println!("  {} Token pool for {}\n", style("🔑").bold(), style(&s.name).bold());

    // Primary token
    println!(
        "  {} Primary  {}…{}  {}",
        style("[1]").cyan(),
        &s.token[..s.token.len().min(14)],
        &s.token[s.token.len().saturating_sub(6)..],
        style("(cannot remove)").dim()
    );

    // Extra tokens
    for (i, t) in s.extra_tokens.iter().enumerate() {
        println!(
            "  {} Extra{}   {}…{}",
            style(format!("[{}]", i + 2)).cyan(),
            i + 1,
            &t[..t.len().min(14)],
            &t[t.len().saturating_sub(6)..]
        );
    }

    if s.extra_tokens.is_empty() {
        println!("  {}", style("No extra tokens. Add some for rotation.").dim());
    }

    println!();

    if s.extra_tokens.is_empty() {
        pause(term);
        return;
    }

    // Build remove menu
    let mut items: Vec<String> = s
        .extra_tokens
        .iter()
        .enumerate()
        .map(|(i, t)| {
            format!(
                "  Remove extra {} — {}…{}",
                i + 1,
                &t[..t.len().min(14)],
                &t[t.len().saturating_sub(6)..]
            )
        })
        .collect();
    items.push("  Back".into());

    let sel = match Select::with_theme(theme)
        .with_prompt("Remove a token or go back")
        .items(&items)
        .default(items.len() - 1)
        .interact_on(term)
    {
        Ok(s) => s,
        Err(_) => return,
    };

    if sel < cfg.servers[idx].extra_tokens.len() {
        cfg.servers[idx].extra_tokens.remove(sel);
        cfg.save();
        println!("\n  {} Token removed.", style("✅").green());
        pause(term);
    }
}

// ── humanizer editor ───────────────────────────────────────────────────────────

fn humanizer_editor(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    term.clear_screen().ok();
    print_header();
    println!("  {} Humanizer settings — {}\n", style("⚙").cyan(), style(&cfg.servers[idx].name).bold());

    let min: String = Input::with_theme(theme)
        .with_prompt("  Min delay between bumps (seconds)")
        .default(cfg.servers[idx].human_min_delay_s.to_string())
        .interact_on(term)
        .unwrap_or_else(|_| cfg.servers[idx].human_min_delay_s.to_string());

    let jitter: String = Input::with_theme(theme)
        .with_prompt("  Random extra seconds (jitter)")
        .default(cfg.servers[idx].human_jitter_s.to_string())
        .interact_on(term)
        .unwrap_or_else(|_| cfg.servers[idx].human_jitter_s.to_string());

    let msgs = Confirm::with_theme(theme)
        .with_prompt("  Send random vent messages in channel?")
        .default(cfg.servers[idx].human_messages)
        .interact_on(term)
        .unwrap_or(cfg.servers[idx].human_messages);

    let interval: String = Input::with_theme(theme)
        .with_prompt("  Vent message interval (minutes)")
        .default(cfg.servers[idx].human_msg_interval_min.to_string())
        .interact_on(term)
        .unwrap_or_else(|_| cfg.servers[idx].human_msg_interval_min.to_string());

    let cooldown: String = Input::with_theme(theme)
        .with_prompt("  Round cooldown (minutes, e.g. 120)")
        .default(cfg.servers[idx].round_cooldown_min.to_string())
        .interact_on(term)
        .unwrap_or_else(|_| cfg.servers[idx].round_cooldown_min.to_string());

    cfg.servers[idx].human_min_delay_s = min.trim().parse().unwrap_or(60);
    cfg.servers[idx].human_jitter_s = jitter.trim().parse().unwrap_or(90);
    cfg.servers[idx].human_messages = msgs;
    cfg.servers[idx].human_msg_interval_min = interval.trim().parse().unwrap_or(60);
    cfg.servers[idx].round_cooldown_min = cooldown.trim().parse().unwrap_or(120);
    cfg.save();

    println!("\n  {} Humanizer saved.", style("✅").green());
    pause(term);
}

// ── channel / guild editor ─────────────────────────────────────────────────────

fn channel_editor(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    term.clear_screen().ok();
    print_header();
    println!("  {} Edit connection — {}\n", style("✎").cyan(), style(&cfg.servers[idx].name).bold());

    let ch: String = Input::with_theme(theme)
        .with_prompt("  Bump channel ID")
        .default(cfg.servers[idx].bump_channel_id.clone())
        .interact_on(term)
        .unwrap_or_else(|_| cfg.servers[idx].bump_channel_id.clone());

    let gid: String = Input::with_theme(theme)
        .with_prompt("  Guild ID")
        .default(cfg.servers[idx].guild_id.clone())
        .interact_on(term)
        .unwrap_or_else(|_| cfg.servers[idx].guild_id.clone());

    cfg.servers[idx].bump_channel_id = ch.trim().to_string();
    cfg.servers[idx].guild_id = gid.trim().to_string();
    cfg.save();

    println!("\n  {} Saved.", style("✅").green());
    pause(term);
}

// ── setup wizard ───────────────────────────────────────────────────────────────

fn setup_wizard(term: &Term, theme: &ColorfulTheme) -> Option<ServerProfile> {
    term.clear_screen().ok();
    print_header();
    println!("  {} Setup new server\n", style("+ New Server").green().bold());

    let name: String = match Input::with_theme(theme)
        .with_prompt("  Server name (e.g. My Discord)")
        .interact_on(term)
    {
        Ok(n) => n,
        Err(_) => return None,
    };

    println!();
    println!("  {} Your Discord user token (not a bot token).", style("ℹ").cyan().dim());
    println!("  {} Get it from browser DevTools → Application → localStorage → token\n", style("  ").dim());

    let token: String = match Password::with_theme(theme)
        .with_prompt("  Discord token (hidden)")
        .interact_on(term)
    {
        Ok(t) => t.trim().to_string(),
        Err(_) => return None,
    };

    if token.is_empty() {
        println!("\n  {} Token cannot be empty.", style("✕").red());
        pause(term);
        return None;
    }

    println!();
    let bump_channel_id: String = match Input::<String>::with_theme(theme)
        .with_prompt("  Bump channel ID")
        .interact_on(term)
    {
        Ok(c) => c.trim().to_string(),
        Err(_) => return None,
    };

    let guild_id: String = match Input::<String>::with_theme(theme)
        .with_prompt("  Guild ID (your server's ID)")
        .interact_on(term)
    {
        Ok(g) => g.trim().to_string(),
        Err(_) => return None,
    };

    // Extra tokens
    println!();
    println!("  {} Add extra tokens for humanizer rotation.", style("ℹ").cyan().dim());
    println!("  {} Press Enter with blank input to skip.\n", style("  ").dim());

    let mut extra_tokens: Vec<String> = Vec::new();
    loop {
        let t: String = match Password::with_theme(theme)
            .with_prompt(format!("  Extra token {} (blank to finish)", extra_tokens.len() + 1))
            .allow_empty_password(true)
            .interact_on(term)
        {
            Ok(t) => t.trim().to_string(),
            Err(_) => break,
        };
        if t.is_empty() {
            break;
        }
        extra_tokens.push(t);
        println!("  {} Added. Total pool: {} token(s).", style("✓").green(), extra_tokens.len() + 1);
    }

    // Humanizer defaults
    println!();
    println!("  {} Humanizer settings (press Enter for defaults):\n", style("⚙").cyan().dim());

    let min: String = Input::with_theme(theme)
        .with_prompt("  Min delay between bumps (seconds)")
        .default("60".into())
        .interact_on(term)
        .unwrap_or_else(|_| "60".into());

    let jitter: String = Input::with_theme(theme)
        .with_prompt("  Random extra jitter (seconds)")
        .default("90".into())
        .interact_on(term)
        .unwrap_or_else(|_| "90".into());

    let vent = Confirm::with_theme(theme)
        .with_prompt("  Send random vent messages in channel?")
        .default(true)
        .interact_on(term)
        .unwrap_or(true);

    println!();

    let profile = ServerProfile {
        id: new_id(),
        name,
        token,
        extra_tokens,
        bump_channel_id,
        guild_id,
        human_min_delay_s: min.trim().parse().unwrap_or(60),
        human_jitter_s: jitter.trim().parse().unwrap_or(90),
        human_messages: vent,
        human_msg_interval_min: 60,
        round_cooldown_min: 120,
    };

    // Confirm
    println!("  {} Server summary:\n", style("→").cyan());
    println!("    Name:    {}", style(&profile.name).bold());
    println!("    Token:   {}…{}", &profile.token[..profile.token.len().min(14)], &profile.token[profile.token.len().saturating_sub(6)..]);
    println!("    Channel: {}", profile.bump_channel_id);
    println!("    Guild:   {}", profile.guild_id);
    println!("    Pool:    {} token(s)", 1 + profile.extra_tokens.len());
    println!("    Delay:   {}s + 0–{}s random", profile.human_min_delay_s, profile.human_jitter_s);
    println!();

    let ok = Confirm::with_theme(theme)
        .with_prompt("  Save this server?")
        .default(true)
        .interact_on(term)
        .unwrap_or(false);

    if ok { Some(profile) } else { None }
}

// ── bump runner ────────────────────────────────────────────────────────────────

const VENT_MSGS: &[&str] = &[
    "it sucks doing this all day 💀", "too much work fr", "this shit bruh 😭",
    "working too long, notice me", "another day, another bump 😮‍💨",
    "this never ends does it", "im literally going insane rn",
    "certified grinder fr fr no cap 🫡", "bump go brrr 💀",
    "still alive, barely 💀", "send help 😭",
    "if i bump one more time i might lose it 😭",
    "the grind never stops 🤞", "yall don't even appreciate this smh",
    "okay im not okay 💀",
];

fn random_vent() -> &'static str {
    use std::time::{SystemTime, UNIX_EPOCH};
    let seed = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().subsec_nanos() as usize;
    VENT_MSGS[seed % VENT_MSGS.len()]
}

fn run_server_interactive(term: &Term, profile: ServerProfile) {
    term.clear_screen().ok();
    print_header();

    println!("  {} Starting bumper for {}\n", style("▶").green().bold(), style(&profile.name).bold().cyan());
    println!("  {} Press {} to stop.\n", style("ℹ").dim(), style("Ctrl+C").bold());

    // Convert profile to Settings for the existing bump infrastructure
    let mut settings = Settings::default();
    settings.user_token = profile.token.clone();
    settings.bump_channel_id = profile.bump_channel_id.clone();
    settings.guild_id = profile.guild_id.clone();
    settings.extra_tokens = profile.extra_tokens.clone();
    settings.human_min_delay_s = profile.human_min_delay_s;
    settings.human_jitter_s = profile.human_jitter_s;
    settings.human_messages = profile.human_messages;
    settings.human_msg_interval_min = profile.human_msg_interval_min;
    settings.round_cooldown_min = profile.round_cooldown_min;
    settings.token_kind = "raw".into();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(bump_loop_cli(profile));
}

async fn bump_loop_cli(profile: ServerProfile) {
    use discord_autobump::settings::SettingsStore;

    // Build settings store from profile
    let data_dir = std::path::PathBuf::from(format!("data_{}", &profile.id[..8_usize.min(profile.id.len())]));
    std::fs::create_dir_all(&data_dir).ok();

    let store = SettingsStore::open(&data_dir);
    store.set_live_token(profile.token.clone(), "raw".into()).await;
    store.save(discord_autobump::settings::SettingsPatch {
        bump_channel_id: Some(profile.bump_channel_id.clone()),
        guild_id: Some(profile.guild_id.clone()),
        extra_tokens: Some(profile.extra_tokens.clone()),
        human_min_delay_s: Some(profile.human_min_delay_s),
        human_jitter_s: Some(profile.human_jitter_s),
        human_messages: Some(profile.human_messages),
        human_msg_interval_min: Some(profile.human_msg_interval_min),
        round_cooldown_min: Some(profile.round_cooldown_min),
        ..Default::default()
    }).await;

    let bump_mgr = BumpManager::new(store.clone());
    let shutdown = Arc::new(Notify::new());

    // Ctrl+C handler
    let sd_clone = Arc::clone(&shutdown);
    tokio::spawn(async move {
        tokio::signal::ctrl_c().await.ok();
        println!("\n\n  {} Stopping...", style("⏹").yellow());
        sd_clone.notify_one();
    });

    let token_pool = build_token_pool(&profile);
    println!("  {} {} token(s) in pool", style("🔑").cyan(), token_pool.len());

    // Connect gateway
    let gw = DiscordClient::new(
        &profile.token, "raw",
        &profile.bump_channel_id, &profile.guild_id,
    );
    let (msg_tx, mut msg_rx) = tokio::sync::mpsc::channel(512);
    let gw_client = gw.clone();
    let gw_tx = msg_tx.clone();
    tokio::spawn(async move {
        loop {
            if let Err(e) = gw_client.connect_gateway(gw_tx.clone()).await {
                eprintln!("  gateway: {e}");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    println!("  {} Connecting to Discord gateway...", style("⟳").dim());
    tokio::time::sleep(Duration::from_secs(8)).await;
    println!("  {} Connected — logged in.\n", style("✅").green());

    let services = config::all_services(&[]);
    println!("  {} {} bots ready to bump\n", style("🤖").cyan(), services.len());

    let mut bump_counter: usize = 0;

    loop {
        // Check shutdown (non-blocking)
        {
            let mut did_shutdown = false;
            tokio::select! {
                biased;
                () = shutdown.notified() => { did_shutdown = true; }
                _ = tokio::time::sleep(Duration::from_millis(0)) => {}
            }
            if did_shutdown { break; }
        }

        let cfg = store.load().await;
        let active: Vec<_> = services.iter().filter(|s| !s.bot_id.is_empty()).collect();
        let due: Vec<_> = {
            let mut d = Vec::new();
            for s in &active {
                if bump_mgr.is_ready(&s.id).await { d.push(*s); }
            }
            d
        };

        if due.is_empty() {
            // Find next ready time
            let mut min_ms: i64 = i64::MAX;
            for s in &services {
                let ms = bump_mgr.ms_until_ready(&s.id).await;
                if ms < min_ms { min_ms = ms; }
            }
            if min_ms == i64::MAX { min_ms = cfg.round_cooldown_min as i64 * 60_000; }
            let min_wait = min_ms.max(30_000);
            println!("  {} All bots on cooldown — next check in {}m {}s",
                style("⏳").yellow(),
                min_wait / 60_000,
                (min_wait % 60_000) / 1000
            );
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(min_wait as u64)) => {}
                () = shutdown.notified() => break,
            }
            continue;
        }

        println!(
            "  {} Round start — {} bots due | {} token(s)",
            style(chrono::Local::now().format("%H:%M:%S")).dim(),
            due.len(),
            token_pool.len()
        );

        let total = due.len();
        for (i, svc) in due.iter().enumerate() {
            let token = &token_pool[bump_counter % token_pool.len()];
            bump_counter += 1;

            let client = DiscordClient::new(token, "raw", &cfg.bump_channel_id, &cfg.guild_id);

            print!("  {:>2}/{} {} — bumping... ", i + 1, total, style(&svc.name).bold());

            match client.send_slash(&svc.bot_id, &svc.command).await {
                Err(e) => {
                    println!("{} {}", style("✕").red(), style(e).dim());
                    bump_mgr.record_success(&svc.id).await;
                }
                Ok(()) => {
                    // Wait for reply
                    let result = tokio::time::timeout(Duration::from_secs(15), async {
                        loop {
                            if let Some(msg) = msg_rx.recv().await {
                                if msg.author_id == svc.bot_id {
                                    let det = detect(svc, &msg.raw);
                                    if det.result != DetectionKind::Unknown {
                                        return Some(det);
                                    }
                                }
                            } else { return None; }
                        }
                    }).await;

                    match result {
                        Ok(Some(det)) => match det.result {
                            DetectionKind::Success => {
                                bump_mgr.record_success(&svc.id).await;
                                println!("{}", style("✅ bumped").green());
                            }
                            DetectionKind::Cooldown => {
                                let mins = det.remaining_ms.map_or(0, |ms| ms / 60_000);
                                bump_mgr.record_cooldown(&svc.id, det.remaining_ms).await;
                                println!("{} {}m left", style("⏳").yellow(), mins);
                            }
                            _ => {
                                bump_mgr.record_success(&svc.id).await;
                                println!("{}", style("⚠ provisional").yellow());
                            }
                        },
                        _ => {
                            bump_mgr.record_success(&svc.id).await;
                            println!("{}", style("⚠ no reply — provisional").dim());
                        }
                    }
                }
            }

            // Human delay between bots
            if i + 1 < total {
                use rand::Rng;
                let jitter = if cfg.human_jitter_s > 0 {
                    rand::thread_rng().gen_range(0..=cfg.human_jitter_s)
                } else { 0 };
                let wait = cfg.human_min_delay_s + jitter;
                print!("  {} Waiting {}s before next bot...", style("⏱").dim(), wait);
                std::io::Write::flush(&mut std::io::stdout()).ok();
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(wait)) => {}
                    () = shutdown.notified() => {
                        println!();
                        return;
                    }
                }
                print!("\r{}\r", " ".repeat(60));
            }
        }

        println!("  {} Round complete.\n", style("✔").green());

        // Vent message?
        if cfg.human_messages {
            use rand::Rng;
            if rand::thread_rng().gen_bool(0.3) {
                let msg = random_vent();
                let client = DiscordClient::new(&profile.token, "raw", &cfg.bump_channel_id, &cfg.guild_id);
                if let Ok(()) = client.send_message(&cfg.bump_channel_id, msg).await {
                    println!("  {} Sent: {}\n", style("💬").dim(), style(msg).italic().dim());
                }
            }
        }

        // Sleep until next round
        let mut min_ms: i64 = i64::MAX;
        for s in &services {
            let ms = bump_mgr.ms_until_ready(&s.id).await;
            if ms < min_ms { min_ms = ms; }
        }
        let wait_ms = min_ms.max(60_000).min(cfg.round_cooldown_min as i64 * 60_000 + 15_000);
        println!("  {} Sleeping {}m {}s until next round...\n",
            style("💤").dim(),
            wait_ms / 60_000,
            (wait_ms % 60_000) / 1000
        );

        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(wait_ms as u64)) => {}
            () = shutdown.notified() => break,
        }
    }

    println!("\n  {} Bumper stopped for {}.\n", style("⏹").yellow(), style(&profile.name).bold());
}

// ── start all servers ──────────────────────────────────────────────────────────

fn start_all_servers(term: &Term, profiles: Vec<ServerProfile>) {
    term.clear_screen().ok();
    print_header();
    println!("  {} Starting {} servers simultaneously\n", style("▶").green().bold(), profiles.len());
    println!("  {} Press {} to stop all.\n", style("ℹ").dim(), style("Ctrl+C").bold());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");

    rt.block_on(async {
        let shutdown = Arc::new(Notify::new());
        let sd = Arc::clone(&shutdown);

        tokio::spawn(async move {
            tokio::signal::ctrl_c().await.ok();
            println!("\n  {} Stopping all...", style("⏹").yellow());
            sd.notify_one();
        });

        // Stagger starts by 3s to avoid gateway rate limits
        let mut handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();
        for (i, profile) in profiles.into_iter().enumerate() {
            let _sd = Arc::clone(&shutdown);
            let delay = (i as u64) * 3;
            let handle = tokio::spawn(async move {
                    if delay > 0 {
                        tokio::time::sleep(Duration::from_secs(delay)).await;
                    }
                    println!("  {} Starting {} ...", style("▶").green(), style(&profile.name).bold());
                    bump_loop_cli(profile).await;
                });
            handles.push(handle);
        }

        for h in handles {
            h.await.ok();
        }
    });
}

// ── helpers ────────────────────────────────────────────────────────────────────

fn build_token_pool(profile: &ServerProfile) -> Vec<String> {
    let mut pool = vec![profile.token.clone()];
    for t in &profile.extra_tokens {
        if !t.is_empty() && !pool.contains(t) {
            pool.push(t.clone());
        }
    }
    pool
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max { s.to_string() } else { format!("{}…", &s[..max]) }
}

fn pause(term: &Term) {
    let _ = dialoguer::Input::<String>::new()
        .with_prompt("  Press Enter to continue")
        .allow_empty(true)
        .interact_on(term);
}
