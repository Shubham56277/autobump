//! AutoBump CLI — interactive multi-server selfbot manager.
//!
//!  cargo run --bin ab              →  interactive menus
//!  ab --run <server_id>            →  headless bump loop (called internally)
//!
//! Servers persist in autobump_config.json.
//! Logs go to  autobump_logs/<id>.log
//! PIDs go to  autobump_pids/<id>.pid

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use console::{style, Term};
use dialoguer::{theme::ColorfulTheme, Confirm, Input, Password, Select};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use discord_autobump::bump_manager::BumpManager;
use discord_autobump::commands::{self, BumpControl, CommandContext, OwnerList, SetupState};
use discord_autobump::config;
use discord_autobump::discord::DiscordClient;
use discord_autobump::response_detector::{DetectionKind, detect};
use discord_autobump::settings::{SettingsPatch, SettingsStore};

// ── config ─────────────────────────────────────────────────────────────────────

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
        if let Some(p) = path.parent() { std::fs::create_dir_all(p).ok(); }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            std::fs::write(&path, json).ok();
        }
    }
}

fn config_path() -> PathBuf { base_dir().join("autobump_config.json") }
fn log_path(id: &str)       -> PathBuf { base_dir().join("autobump_logs").join(format!("{id}.log")) }
fn pid_path(id: &str)       -> PathBuf { base_dir().join("autobump_pids").join(format!("{id}.pid")) }

fn base_dir() -> PathBuf {
    // Use current working directory — run `ab` from ~/autobump/ and config lives there
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

fn new_id() -> String {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("srv_{ts}")
}

// ── process management ─────────────────────────────────────────────────────────

fn is_running(server: &ServerProfile) -> bool {
    let pid_file = pid_path(&server.id);
    if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
        if let Ok(pid) = pid_str.trim().parse::<u32>() {
            // kill -0 checks if process exists without sending a real signal
            return std::process::Command::new("kill")
                .args(["-0", &pid.to_string()])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
        }
    }
    false
}

fn start_background(server: &ServerProfile) -> Result<u32, String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let log = log_path(&server.id);
    let pid_file = pid_path(&server.id);

    std::fs::create_dir_all(log.parent().unwrap()).ok();
    std::fs::create_dir_all(pid_file.parent().unwrap()).ok();

    let log_file = std::fs::OpenOptions::new()
        .create(true).append(true)
        .open(&log)
        .map_err(|e| e.to_string())?;

    // nohup survives SSH disconnect by ignoring SIGHUP
    // process_group(0) puts it in its own group so Ctrl+C on the CLI doesn't kill it
    #[allow(unused_mut)]
    let mut cmd = std::process::Command::new("nohup");
    cmd.arg(&exe)
        .arg("--run")
        .arg(&server.id)
        .stdout(log_file.try_clone().map_err(|e| e.to_string())?)
        .stderr(log_file)
        .stdin(std::process::Stdio::null());

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0); // new process group — immune to Ctrl+C on parent
    }

    let child = cmd.spawn().map_err(|e| format!("spawn failed: {e}"))?;

    let pid = child.id();
    std::fs::write(&pid_file, pid.to_string()).ok();
    Ok(pid)
}

fn stop_server(server: &ServerProfile) {
    let pid_file = pid_path(&server.id);
    if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
        if let Ok(pid) = pid_str.trim().parse::<u32>() {
            std::process::Command::new("kill")
                .arg(pid.to_string())
                .status()
                .ok();
        }
    }
    std::fs::remove_file(&pid_file).ok();
}

fn view_logs_live(term: &Term, server: &ServerProfile) {
    let log = log_path(&server.id);
    term.clear_screen().ok();

    println!(
        "  {} Live logs for {}  {}  Ctrl+C to go back\n",
        style("📋").bold(),
        style(&server.name).bold().cyan(),
        style("·").dim(),
    );

    if !log.exists() {
        println!("  {} No logs yet. Start the server first.", style("ℹ").dim());
        pause(term);
        return;
    }

    use std::io::{BufRead, BufReader, Seek, SeekFrom};

    let file = match std::fs::File::open(&log) {
        Ok(f) => f,
        Err(e) => { println!("  Cannot open log: {e}"); pause(term); return; }
    };

    let mut reader = BufReader::new(file);

    // Seek to last ~50 lines by going to end-16KB
    let end = reader.seek(SeekFrom::End(0)).unwrap_or(0);
    let start = end.saturating_sub(16 * 1024);
    reader.seek(SeekFrom::Start(start)).ok();
    // Skip partial first line if not at start
    if start > 0 { let mut _skip = String::new(); reader.read_line(&mut _skip).ok(); }

    loop {
        let mut line = String::new();
        match reader.read_line(&mut line) {
            Ok(0) => {
                std::thread::sleep(std::time::Duration::from_millis(300));
            }
            Ok(_) => print!("{line}"),
            Err(_) => break,
        }
    }
}

// ── entry point ────────────────────────────────────────────────────────────────

fn main() {
    let args: Vec<String> = std::env::args().collect();

    // Headless mode: ab --run <server_id>
    if args.len() >= 3 && args[1] == "--run" {
        let id = &args[2];
        let cfg = CliConfig::load();
        if let Some(profile) = cfg.servers.iter().find(|s| s.id == *id).cloned() {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .expect("tokio runtime");
            rt.block_on(bump_loop_headless(profile));
        } else {
            eprintln!("Server not found: {id}");
            std::process::exit(1);
        }
        return;
    }

    interactive_main();
}

// ── interactive menus ──────────────────────────────────────────────────────────

fn interactive_main() {
    let term = Term::stdout();
    let theme = ColorfulTheme::default();

    loop {
        term.clear_screen().ok();
        print_header();

        let cfg = CliConfig::load();

        if cfg.servers.is_empty() {
            println!("  {}\n", style("No servers configured yet.").dim());
        } else {
            println!("  {} server(s):\n", cfg.servers.len());
            for (i, s) in cfg.servers.iter().enumerate() {
                let status = if is_running(s) {
                    style("● RUNNING").green().bold().to_string()
                } else {
                    style("○ stopped").dim().to_string()
                };
                println!(
                    "  {} {}  {}  {} token(s)",
                    style(format!("[{}]", i + 1)).cyan().bold(),
                    style(&s.name).bold(),
                    status,
                    1 + s.extra_tokens.len()
                );
            }
            println!();
        }

        let mut menu: Vec<String> = cfg.servers.iter()
            .map(|s| {
                let run = if is_running(s) { " ● " } else { "   " };
                format!("{}{}", run, s.name)
            })
            .collect();
        menu.push(format!("  {} Add new server", style("+").green().bold()));
        if cfg.servers.len() > 1 {
            menu.push(format!("  {} Start ALL servers", style("▶▶").green()));
            menu.push(format!("  {} Stop ALL servers",  style("■■").red()));
        }
        menu.push(format!("  {} Exit", style("×").dim()));

        let sel = match Select::with_theme(&theme)
            .with_prompt("Choose")
            .items(&menu)
            .default(0)
            .interact_on(&term) {
            Ok(s) => s,
            Err(_) => break,
        };

        let n = cfg.servers.len();
        let add_idx    = n;
        let start_all  = if n > 1 { n + 1 } else { usize::MAX };
        let stop_all   = if n > 1 { n + 2 } else { usize::MAX };
        let exit_idx   = if n > 1 { n + 3 } else { n + 1 };

        if sel < n {
            let mut cfg2 = CliConfig::load();
            server_menu(&term, &theme, &mut cfg2, sel);
        } else if sel == add_idx {
            let mut cfg2 = CliConfig::load();
            if let Some(p) = setup_wizard(&term, &theme) {
                cfg2.servers.push(p.clone());
                cfg2.save();
                term.clear_screen().ok();
                println!("\n  {} Server {} saved.\n", style("✅").green(), style(&p.name).bold());
                pause(&term);
            }
        } else if sel == start_all {
            let cfg2 = CliConfig::load();
            for s in &cfg2.servers {
                if !is_running(s) {
                    match start_background(s) {
                        Ok(pid) => println!("  {} {} started (pid {})", style("▶").green(), s.name, pid),
                        Err(e)  => println!("  {} {} failed: {}", style("✕").red(), s.name, e),
                    }
                } else {
                    println!("  {} {} already running", style("·").dim(), s.name);
                }
            }
            pause(&term);
        } else if sel == stop_all {
            let cfg2 = CliConfig::load();
            for s in &cfg2.servers {
                stop_server(s);
                println!("  {} {} stopped", style("■").yellow(), s.name);
            }
            pause(&term);
        } else if sel == exit_idx {
            term.clear_screen().ok();
            println!("  {} bye o7\n", style("👋").bold());
            break;
        }
    }
}

fn print_header() {
    println!();
    println!("  {}", style("AutoBump  ·  Multi-server Discord Selfbot").bold().cyan());
    println!("  {}", style("─".repeat(44)).dim());
    println!();
}

// ── server menu ────────────────────────────────────────────────────────────────

fn server_menu(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    loop {
        term.clear_screen().ok();
        print_header();

        let s = &cfg.servers[idx];
        let running = is_running(s);
        let status = if running {
            style("● RUNNING").green().bold().to_string()
        } else {
            style("○ stopped").dim().to_string()
        };

        println!("  {} {}  {}\n", style("Server:").dim(), style(&s.name).bold().cyan(), status);
        println!("  Channel: {}   Guild: {}", s.bump_channel_id, if s.guild_id.is_empty() { "not set" } else { &s.guild_id });
        println!("  Pool:    {} token(s)  ({} extra)", 1 + s.extra_tokens.len(), s.extra_tokens.len());
        println!("  Delay:   {}s + 0–{}s random", s.human_min_delay_s, s.human_jitter_s);
        println!();

        let items: Vec<String> = if running {
            vec![
                format!("  {} View live logs", style("📋").bold()),
                format!("  {} Stop server",    style("■").red().bold()),
                format!("  {} Restart",        style("↺").cyan()),
                format!("  {} Add token (applies on restart)", style("+").cyan()),
                format!("  {} Edit humanizer", style("⚙").dim()),
                format!("  {} Edit channel/guild", style("✎").dim()),
                format!("  {} Back",           style("←").dim()),
            ]
        } else {
            vec![
                format!("  {} Start (background, 24/7)", style("▶").green().bold()),
                format!("  {} View logs",      style("📋").bold()),
                format!("  {} Add token",      style("+").cyan()),
                format!("  {} Remove token",   style("–").cyan()),
                format!("  {} Edit humanizer", style("⚙").dim()),
                format!("  {} Edit channel/guild", style("✎").dim()),
                format!("  {} Rename",         style("✎").dim()),
                format!("  {} Delete server",  style("✕").red()),
                format!("  {} Rescan bots for this server", style("⟳").cyan()),
                format!("  {} Back",           style("←").dim()),
            ]
        };

        let sel = match Select::with_theme(theme)
            .with_prompt("Choose")
            .items(&items)
            .default(0)
            .interact_on(term) {
            Ok(s) => s,
            Err(_) => return,
        };

        if running {
            match sel {
                0 => view_logs_live(term, s),
                1 => {
                    // Stop
                    stop_server(s);
                    term.clear_screen().ok();
                    println!("\n  {} {} stopped.\n", style("■").yellow(), s.name);
                    pause(term);
                    return;
                }
                2 => {
                    // Restart
                    stop_server(s);
                    std::thread::sleep(std::time::Duration::from_secs(2));
                    match start_background(&cfg.servers[idx]) {
                        Ok(pid) => { println!("\n  {} Restarted (pid {pid}).", style("↺").green()); }
                        Err(e)  => { println!("\n  {} Failed: {e}", style("✕").red()); }
                    }
                    pause(term);
                }
                3 => { add_token_prompt(term, theme, cfg, idx); }
                4 => { humanizer_editor(term, theme, cfg, idx); }
                5 => { channel_editor(term, theme, cfg, idx); }
                _ => return,
            }
        } else {
            match sel {
                0 => {
                    // Start background
                    term.clear_screen().ok();
                    print_header();
                    match start_background(&cfg.servers[idx]) {
                        Ok(pid) => {
                            println!(
                                "\n  {} {} started in background (pid {})\n",
                                style("✅").green(), style(&cfg.servers[idx].name).bold(), pid
                            );
                            println!("  {} Use 'View live logs' to monitor.", style("ℹ").dim());
                        }
                        Err(e) => {
                            println!("\n  {} Failed to start: {}", style("✕").red(), e);
                        }
                    }
                    pause(term);
                    return; // back to main menu so status updates
                }
                1 => view_logs_live(term, s),
                2 => { add_token_prompt(term, theme, cfg, idx); }
                3 => { token_remove_menu(term, theme, cfg, idx); }
                4 => { humanizer_editor(term, theme, cfg, idx); }
                5 => { channel_editor(term, theme, cfg, idx); }
                6 => {
                    let n: String = Input::<String>::with_theme(theme)
                        .with_prompt("  New name")
                        .default(cfg.servers[idx].name.clone())
                        .interact_on(term)
                        .unwrap_or_else(|_| cfg.servers[idx].name.clone());
                    cfg.servers[idx].name = n;
                    cfg.save();
                }
                7 => {
                    // Rescan bots
                    let data_dir = base_dir().join(format!("autobump_data_{}", &cfg.servers[idx].id[..8_usize.min(cfg.servers[idx].id.len())]));
                    std::fs::create_dir_all(&data_dir).ok();
                    // Delete cache so next start triggers fresh scan
                    std::fs::remove_file(discovered_path(&data_dir)).ok();
                    println!("\n  {} Bot cache cleared — will rescan on next start.", style("✅").green());
                    pause(term);
                }
                8 => {
                    let ok = Confirm::with_theme(theme)
                        .with_prompt(format!("  Delete {}?", cfg.servers[idx].name))
                        .default(false)
                        .interact_on(term)
                        .unwrap_or(false);
                    if ok { cfg.servers.remove(idx); cfg.save(); return; }
                }
                _ => return,
            }
        }
    }
}

// ── token management ────────────────────────────────────────────────────────────

fn add_token_prompt(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    term.clear_screen().ok();
    print_header();
    println!("  {} Add extra token for rotation\n", style("+").cyan().bold());
    let token: String = Password::with_theme(theme)
        .with_prompt("  Token (hidden)")
        .interact_on(term)
        .unwrap_or_default();
    let token = token.trim().to_string();
    if !token.is_empty() {
        cfg.servers[idx].extra_tokens.push(token);
        cfg.save();
        println!("\n  {} Added. Pool: {} token(s).", style("✅").green(), 1 + cfg.servers[idx].extra_tokens.len());
        pause(term);
    }
}

fn token_remove_menu(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    if cfg.servers[idx].extra_tokens.is_empty() {
        println!("\n  {} No extra tokens to remove.", style("ℹ").dim());
        pause(term);
        return;
    }
    let mut items: Vec<String> = cfg.servers[idx].extra_tokens.iter().enumerate()
        .map(|(i, t)| format!("  Extra {} — {}…{}", i+1, &t[..t.len().min(14)], &t[t.len().saturating_sub(6)..]))
        .collect();
    items.push("  Back".into());

    let sel = Select::with_theme(theme)
        .with_prompt("  Remove which token?")
        .items(&items)
        .default(items.len()-1)
        .interact_on(term)
        .unwrap_or(items.len()-1);

    if sel < cfg.servers[idx].extra_tokens.len() {
        cfg.servers[idx].extra_tokens.remove(sel);
        cfg.save();
        println!("\n  {} Removed.", style("✅").green());
        pause(term);
    }
}

// ── editors ────────────────────────────────────────────────────────────────────

fn humanizer_editor(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    term.clear_screen().ok();
    print_header();
    println!("  {} Humanizer — {}\n", style("⚙").cyan(), style(&cfg.servers[idx].name).bold());

    macro_rules! ask_num {
        ($prompt:expr, $field:expr) => {{
            Input::<String>::with_theme(theme)
                .with_prompt($prompt)
                .default($field.to_string())
                .interact_on(term)
                .unwrap_or_else(|_| $field.to_string())
                .trim().parse()
                .unwrap_or($field)
        }};
    }

    cfg.servers[idx].human_min_delay_s     = ask_num!("  Min delay between bumps (s)", cfg.servers[idx].human_min_delay_s);
    cfg.servers[idx].human_jitter_s        = ask_num!("  Random extra jitter (s)",    cfg.servers[idx].human_jitter_s);
    cfg.servers[idx].round_cooldown_min    = ask_num!("  Round cooldown (min)",        cfg.servers[idx].round_cooldown_min);
    cfg.servers[idx].human_msg_interval_min = ask_num!("  Vent message interval (min)", cfg.servers[idx].human_msg_interval_min);
    cfg.servers[idx].human_messages = Confirm::with_theme(theme)
        .with_prompt("  Send random vent messages?")
        .default(cfg.servers[idx].human_messages)
        .interact_on(term)
        .unwrap_or(cfg.servers[idx].human_messages);
    cfg.save();
    println!("\n  {} Saved.", style("✅").green());
    pause(term);
}

fn channel_editor(term: &Term, theme: &ColorfulTheme, cfg: &mut CliConfig, idx: usize) {
    term.clear_screen().ok();
    print_header();
    cfg.servers[idx].bump_channel_id = Input::<String>::with_theme(theme)
        .with_prompt("  Bump channel ID")
        .default(cfg.servers[idx].bump_channel_id.clone())
        .interact_on(term).unwrap_or_else(|_| cfg.servers[idx].bump_channel_id.clone())
        .trim().to_string();
    cfg.servers[idx].guild_id = Input::<String>::with_theme(theme)
        .with_prompt("  Guild ID")
        .default(cfg.servers[idx].guild_id.clone())
        .interact_on(term).unwrap_or_else(|_| cfg.servers[idx].guild_id.clone())
        .trim().to_string();
    cfg.save();
    println!("\n  {} Saved.", style("✅").green());
    pause(term);
}

// ── setup wizard ───────────────────────────────────────────────────────────────

fn setup_wizard(term: &Term, theme: &ColorfulTheme) -> Option<ServerProfile> {
    term.clear_screen().ok();
    print_header();
    println!("  {} Setup new server\n", style("+ New Server").green().bold());

    let name = Input::<String>::with_theme(theme).with_prompt("  Server name").interact_on(term).ok()?;
    println!();

    let token = Password::with_theme(theme)
        .with_prompt("  Discord token (hidden)")
        .interact_on(term).ok()?;
    let token = token.trim().to_string();
    if token.is_empty() { return None; }

    println!();
    let channel_id = Input::<String>::with_theme(theme)
        .with_prompt("  Bump channel ID")
        .interact_on(term).ok()?.trim().to_string();

    let guild_id = Input::<String>::with_theme(theme)
        .with_prompt("  Guild ID")
        .interact_on(term).ok()?.trim().to_string();

    println!();
    println!("  {} Extra tokens for rotation — blank to finish\n", style("ℹ").dim());
    let mut extra_tokens = Vec::new();
    loop {
        let t = Password::with_theme(theme)
            .with_prompt(format!("  Extra token {} (blank to skip)", extra_tokens.len() + 1))
            .allow_empty_password(true)
            .interact_on(term)
            .unwrap_or_default()
            .trim().to_string();
        if t.is_empty() { break; }
        extra_tokens.push(t);
        println!("  {} Pool: {} token(s)", style("✓").green(), extra_tokens.len() + 1);
    }

    println!();
    let min_s: u64 = Input::<String>::with_theme(theme)
        .with_prompt("  Min delay between bumps (s) [60]")
        .default("60".into())
        .interact_on(term).unwrap_or_else(|_| "60".into())
        .trim().parse().unwrap_or(60);

    let jitter: u64 = Input::<String>::with_theme(theme)
        .with_prompt("  Jitter (s) [90]")
        .default("90".into())
        .interact_on(term).unwrap_or_else(|_| "90".into())
        .trim().parse().unwrap_or(90);

    let vent = Confirm::with_theme(theme)
        .with_prompt("  Send random vent messages in channel?")
        .default(true)
        .interact_on(term).unwrap_or(true);

    let profile = ServerProfile {
        id: new_id(),
        name, token, extra_tokens,
        bump_channel_id: channel_id,
        guild_id,
        human_min_delay_s: min_s,
        human_jitter_s: jitter,
        human_messages: vent,
        human_msg_interval_min: 60,
        round_cooldown_min: 120,
    };

    println!();
    println!("  {} Summary:\n", style("→").cyan());
    println!("    Name:    {}", style(&profile.name).bold());
    println!("    Token:   {}…{}", &profile.token[..profile.token.len().min(14)], &profile.token[profile.token.len().saturating_sub(6)..]);
    println!("    Channel: {}", profile.bump_channel_id);
    println!("    Guild:   {}", profile.guild_id);
    println!("    Pool:    {} token(s)", 1 + profile.extra_tokens.len());
    println!("    Delay:   {}s + 0–{}s", profile.human_min_delay_s, profile.human_jitter_s);
    println!();

    let ok = Confirm::with_theme(theme)
        .with_prompt("  Save?")
        .default(true)
        .interact_on(term).unwrap_or(false);

    if ok { Some(profile) } else { None }
}

// ── bot discovery cache ────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
struct DiscoveredBot {
    bot_id: String,
    name: String,
    cmd_id: String,
    cmd_version: String,
}

fn discovered_path(data_dir: &PathBuf) -> PathBuf {
    data_dir.join("discovered_bots.json")
}

fn load_discovered(data_dir: &PathBuf) -> Option<Vec<DiscoveredBot>> {
    let text = std::fs::read_to_string(discovered_path(data_dir)).ok()?;
    serde_json::from_str(&text).ok()
}

fn save_discovered(data_dir: &PathBuf, bots: &[DiscoveredBot]) {
    if let Ok(json) = serde_json::to_string_pretty(bots) {
        std::fs::write(discovered_path(data_dir), json).ok();
    }
}

async fn scan_and_cache(
    client: &DiscordClient,
    channel_id: &str,
    data_dir: &PathBuf,
) -> Vec<DiscoveredBot> {
    println!("[autobump] scanning guild for /bump bots...");

    // Always resolve guild_id fresh from the channel — ignores any cached/wrong value
    let guild_id = match client.fetch_guild_id().await {
        Ok(id) => id,
        Err(e) => {
            println!("[autobump] could not get guild_id from channel: {e}");
            println!("[autobump] make sure BUMP_CHANNEL_ID is correct");
            return Vec::new();
        }
    };
    println!("[autobump] guild_id: {guild_id}");

    match client.scan_bump_bots(channel_id).await {
        Ok(found) if !found.is_empty() => {
            let bots: Vec<DiscoveredBot> = found
                .iter()
                .map(|(bid, name, cid, cver)| DiscoveredBot {
                    bot_id:      bid.clone(),
                    name:        name.clone(),
                    cmd_id:      cid.clone(),
                    cmd_version: cver.clone(),
                })
                .collect();
            save_discovered(data_dir, &bots);
            println!("[autobump] found {} bots — saved to cache", bots.len());
            bots
        }
        Ok(_) => {
            println!("[autobump] scan returned 0 — trying channel search fallback...");
            // Fallback: search the channel directly for bump commands
            match client.scan_bump_bots_channel(channel_id).await {
                Ok(found) if !found.is_empty() => {
                    let bots: Vec<DiscoveredBot> = found.iter().map(|(bid, name, cid, cver)| DiscoveredBot {
                        bot_id: bid.clone(), name: name.clone(),
                        cmd_id: cid.clone(), cmd_version: cver.clone(),
                    }).collect();
                    save_discovered(data_dir, &bots);
                    println!("[autobump] fallback found {} bots", bots.len());
                    bots
                }
                _ => {
                    println!("[autobump] both scans returned 0 — check that the bot token is a member of the server");
                    Vec::new()
                }
            }
        }
        Err(e) => {
            println!("[autobump] scan failed: {e}");
            Vec::new()
        }
    }
}

// ── headless bump loop ─────────────────────────────────────────────────────────

const VENT_MSGS: &[&str] = &[
    "it sucks doing this all day 💀", "too much work fr",
    "this shit bruh 😭", "working too long, notice me",
    "another day, another bump 😮‍💨", "this never ends does it",
    "im literally going insane rn", "certified grinder fr fr no cap 🫡",
    "bump go brrr 💀", "still alive, barely 💀", "send help 😭",
    "if i bump one more time i might lose it 😭",
    "the grind never stops 🤞", "yall don't even appreciate this smh",
    "okay im not okay 💀",
];

fn random_vent() -> &'static str {
    let seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default().subsec_nanos() as usize;
    VENT_MSGS[seed % VENT_MSGS.len()]
}

async fn bump_loop_headless(profile: ServerProfile) {
    use discord_autobump::settings::SettingsStore;
    use base64::Engine;

    let data_dir = base_dir().join(format!("autobump_data_{}", profile.id));
    std::fs::create_dir_all(&data_dir).ok();

    let store = SettingsStore::open(&data_dir);
    store.set_live_token(profile.token.clone(), "raw".into()).await;
    store.save(SettingsPatch {
        bump_channel_id:        Some(profile.bump_channel_id.clone()),
        guild_id:               Some(profile.guild_id.clone()),
        extra_tokens:           Some(profile.extra_tokens.clone()),
        human_min_delay_s:      Some(profile.human_min_delay_s),
        human_jitter_s:         Some(profile.human_jitter_s),
        human_messages:         Some(profile.human_messages),
        human_msg_interval_min: Some(profile.human_msg_interval_min),
        round_cooldown_min:     Some(profile.round_cooldown_min),
        ..Default::default()
    }).await;

    let bump_mgr = BumpManager::new(store.clone());
    let shutdown = Arc::new(Notify::new());

    let sd = Arc::clone(&shutdown);
    tokio::spawn(async move {
        tokio::signal::ctrl_c().await.ok();
        println!("[autobump] stopping {}", chrono::Local::now().format("%H:%M:%S"));
        sd.notify_one();
    });

    let token_pool = {
        let mut pool = vec![profile.token.clone()];
        for t in &profile.extra_tokens { if !t.is_empty() && !pool.contains(t) { pool.push(t.clone()); } }
        pool
    };

    println!("[autobump] starting {} | {} token(s)", profile.name, token_pool.len());

    // Gateway (primary token only — just for listening to bot replies)
    let gw = DiscordClient::new(&profile.token, "raw", &profile.bump_channel_id, &profile.guild_id);
    let (msg_tx, mut msg_rx) = tokio::sync::mpsc::channel(512);
    let gw2 = gw.clone();
    let tx2 = msg_tx.clone();
    tokio::spawn(async move {
        loop {
            if let Err(e) = gw2.connect_gateway(tx2.clone()).await {
                println!("[autobump] gateway error: {e}");
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    });

    println!("[autobump] connecting gateway...");
    tokio::time::sleep(Duration::from_secs(8)).await;
    println!("[autobump] gateway ready");

    // Fetch own user ID via REST (reliable, works before READY fires)
    let own_id = match gw.fetch_own_id().await {
        Ok(id) => { println!("[autobump] own_id: {id}"); id }
        Err(e) => { println!("[autobump] could not get own_id: {e}"); String::new() }
    };

    // Broadcast fan-out: single gateway msg_rx -> bump handler + command handler
    let (bcast_tx, _) = tokio::sync::broadcast::channel::<discord_autobump::discord::IncomingMessage>(512);
    {
        let btx = bcast_tx.clone();
        tokio::spawn(async move {
            while let Some(msg) = msg_rx.recv().await { btx.send(msg).ok(); }
        });
    }
    let mut bump_rx = bcast_tx.subscribe();

    // bump control channel
    let (bump_ctrl_tx, mut bump_ctrl_rx) = tokio::sync::watch::channel(BumpControl::Start);

    // Command handler task
    let setup_state: SetupState = Arc::new(tokio::sync::RwLock::new(std::collections::HashMap::new()));
    if !own_id.is_empty() {
        let gw_cmd     = gw.clone();
        let store_cmd  = store.clone();
        let data_dir_c = data_dir.clone();
        let ctrl_tx    = bump_ctrl_tx.clone();
        let own        = own_id.clone();
        let setup      = setup_state.clone();
        let mut cmd_rx = bcast_tx.subscribe();

        tokio::spawn(async move {
            loop {
                let msg = match cmd_rx.recv().await {
                    Ok(m) => m,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(_) => break,
                };
                if msg.author_id == own { continue; }

                let content  = msg.raw.get("content").and_then(|v| v.as_str()).unwrap_or("");
                let msg_id   = msg.raw.get("id").and_then(|v| v.as_str()).unwrap_or("");
                let guild_id = msg.raw.get("guild_id").and_then(|v| v.as_str()).unwrap_or("");
                if content.is_empty() || msg_id.is_empty() { continue; }

                let reply_ch   = msg.channel_id.clone();
                let is_running = *ctrl_tx.borrow() == BumpControl::Start;
                let ctx = CommandContext {
                    data_dir: &data_dir_c, store: &store_cmd, client: &gw_cmd,
                    channel_id: &reply_ch, msg_id, guild_id,
                    bump_ctrl: &ctrl_tx, is_running, setup: setup.clone(),
                };

                // Check if user is mid-setup (non-mention reply)
                let is_mention = content.contains(&format!("<@{own}>"))
                    || content.contains(&format!("<@!{own}>"));

                if !is_mention {
                    // Could be a setup wizard reply — check owner and active setup
                    let owners = OwnerList::load(&data_dir_c);
                    if owners.is_owner(&msg.author_id) {
                        let has_setup = {
                            let map = setup.read().await;
                            map.contains_key(&msg.author_id)
                        };
                        if has_setup {
                            println!("[cmd] setup reply from {}: {}", msg.author_id, content);
                            commands::handle_setup_reply(content, &msg.author_id, guild_id, &ctx).await;
                        }
                    }
                    continue;
                }

                if let Some(cmd) = commands::parse(content, &own) {
                    println!("[cmd] from {}: {}", msg.author_id, content);
                    commands::execute(cmd, &msg.author_id, &ctx).await;
                }
            }
        });
    } else {
        println!("[autobump] warning: own_id unknown � command handler disabled");
    }
    // Load or scan discovered bots (once at startup, cached to disk)
    let mut discovered = match load_discovered(&data_dir) {
        Some(bots) if !bots.is_empty() => {
            println!("[autobump] loaded {} bots from cache", bots.len());
            bots
        }
        _ => scan_and_cache(&gw, &profile.bump_channel_id, &data_dir).await,
    };

    if discovered.is_empty() {
        println!("[autobump] no bots in cache — waiting 60s then retrying scan...");
        tokio::time::sleep(Duration::from_secs(60)).await;
        discovered = scan_and_cache(&gw, &profile.bump_channel_id, &data_dir).await;
    }

    if discovered.is_empty() {
        println!("[autobump] still no bots — bumping will be skipped until rescan");
        // Don't exit — keep running so commands still work
    }

    // Build a fake-BumpService list from discovered bots (using default patterns)
    let bump_services: Vec<discord_autobump::config::BumpService> = discovered.iter().map(|d| {
        discord_autobump::config::BumpService {
            id:               format!("disc_{}", d.bot_id),
            name:             d.name.clone(),
            bot_id:           d.bot_id.clone(),
            command:          "bump".into(),
            subcommand:       None,
            base_cooldown_minutes: 120,
            success_patterns: vec![
                "bumped".into(), "successfully bumped".into(),
                "bump done".into(), "bump successful".into(),
                "server has been bumped".into(), "bump sent".into(),
            ],
            cooldown_patterns: vec![
                "please wait".into(), "try again in".into(),
                "cooldown".into(), "you need to wait".into(),
                "hours remaining".into(), "wait".into(),
            ],
            cooldown_regex: None,
            is_extra: true,
        }
    }).collect();

    let mut bump_counter: usize = 0;
    let mut round_counter: usize = 0; // per-ROUND token rotation
    let mut consecutive_fails: std::collections::HashMap<String, u32> = std::collections::HashMap::new();

    'outer: loop {
        // Non-blocking shutdown check
        {
            let mut hit = false;
            tokio::select! {
                biased;
                () = shutdown.notified() => { hit = true; }
                _ = tokio::time::sleep(Duration::ZERO) => {}
            }
            if hit { break 'outer; }
        }

        // Respect start/stop command
        if *bump_ctrl_rx.borrow() == BumpControl::Stop {
            println!("[autobump] paused by command — waiting for start...");
            loop {
                bump_ctrl_rx.changed().await.ok();
                if *bump_ctrl_rx.borrow() == BumpControl::Start { break; }
            }
            println!("[autobump] resuming...");
        }

        let cfg = store.load().await;

        // Bots with too many consecutive failures get skipped this round
        let active: Vec<_> = bump_services.iter()
            .filter(|s| {
                let fails = consecutive_fails.get(&s.bot_id).copied().unwrap_or(0);
                fails < 3  // skip after 3 consecutive fails
            })
            .collect();

        let mut due = Vec::new();
        for s in &active {
            if bump_mgr.is_ready(&s.id).await { due.push(*s); }
        }

        if due.is_empty() {
            let mut min_ms: i64 = i64::MAX;
            for s in &bump_services {
                let ms = bump_mgr.ms_until_ready(&s.id).await;
                if ms < min_ms { min_ms = ms; }
            }
            if min_ms == i64::MAX { min_ms = cfg.round_cooldown_min as i64 * 60_000; }
            let wait = min_ms.max(60_000) as u64;
            println!("[autobump] {} cooldown — next in {}m {}s",
                chrono::Local::now().format("%H:%M:%S"), wait/60_000, (wait%60_000)/1000);
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(wait)) => {}
                () = shutdown.notified() => break,
            }
            continue;
        }

        println!("[autobump] {} round — {} due | {} tokens (using slot {})",
            chrono::Local::now().format("%H:%M:%S"), due.len(), token_pool.len(),
            round_counter % token_pool.len());

        // Per-round token rotation — entire round uses ONE token, next round rotates
        // If extra token fails 401, fall back to main token automatically
        let round_token = token_pool[round_counter % token_pool.len()].clone();
        round_counter += 1;
        let main_token = token_pool[0].clone(); // main always at slot 0

        let total = due.len();
        for (i, svc) in due.iter().enumerate() {
            // DiscordClient::new sets session_id=None → "unknown" which Discord accepts
            let client = DiscordClient::new(&round_token, "raw", &cfg.bump_channel_id, &cfg.guild_id);
            if let Some(d) = discovered.iter().find(|d| d.bot_id == svc.bot_id) {
                client.seed_cache(&d.bot_id, "bump", &d.cmd_id, &d.cmd_version).await;
            }
            let slot = (round_counter - 1) % token_pool.len();
            println!("[autobump] {:>2}/{} {} — bumping (token[{}])...", i+1, total, svc.name, slot);

            match client.send_slash(&svc.bot_id, &svc.command).await {
                Err(e) if e.contains("401") || e.contains("Unauthorized") => {
                    // Extra token 401 — fall back to main token and retry once
                    if round_token != main_token {
                        println!("[autobump] {} token[{}] got 401 — retrying with main token...", svc.name, (round_counter-1)%token_pool.len());
                        let main_client = DiscordClient::new(&main_token, "raw", &cfg.bump_channel_id, &cfg.guild_id);
                        if let Some(d) = discovered.iter().find(|d| d.bot_id == svc.bot_id) {
                            main_client.seed_cache(&d.bot_id, "bump", &d.cmd_id, &d.cmd_version).await;
                        }
                        match main_client.send_slash(&svc.bot_id, &svc.command).await {
                            Ok(()) => {
                                // wait for reply using main client's bump_rx
                                let result2 = tokio::time::timeout(Duration::from_secs(15), async {
                                    loop {
                                        if let Ok(msg) = bump_rx.recv().await {
                                            if msg.author_id == svc.bot_id {
                                                let d = detect(svc, &msg.raw);
                                                if d.result != DetectionKind::Unknown { return Some(d); }
                                            }
                                        } else { return None; }
                                    }
                                }).await;
                                match result2 {
                                    Ok(Some(d)) if d.result == DetectionKind::Success => {
                                        bump_mgr.record_success(&svc.id).await;
                                        println!("[autobump] {} ✅ bumped (fallback to main)", svc.name);
                                    }
                                    _ => { bump_mgr.record_success(&svc.id).await; println!("[autobump] {} ⚠ fallback provisional", svc.name); }
                                }
                                consecutive_fails.remove(&svc.bot_id);
                            }
                            Err(e2) => {
                                println!("[autobump] {} ✕ fallback also failed: {}", svc.name, e2);
                                bump_mgr.record_success(&svc.id).await;
                            }
                        }
                    } else {
                        println!("[autobump] {} ✕ main token 401 — token may be expired", svc.name);
                        bump_mgr.record_success(&svc.id).await;
                    }
                    continue;
                }
                Err(e) => {
                    let fail_str = e.to_string();
                    println!("[autobump] {} ✕ {}", svc.name, fail_str);

                    if fail_str.contains("403") || fail_str.contains("Missing Permissions") {
                        // 403: bot likely needs specific channel perms — skip permanently
                        *consecutive_fails.entry(svc.bot_id.clone()).or_insert(0) += 1;
                        let count = consecutive_fails[&svc.bot_id];
                        if count >= 3 {
                            println!("[autobump] {} disabled after {} 403 errors", svc.name, count);
                        }
                    } else if fail_str.contains("not found in index") || fail_str.contains("command-index") {
                        // Command not in index — bot may have left. Re-scan next startup.
                        println!("[autobump] {} not found in guild — will rescan on next start", svc.name);
                        // Remove from discovered cache so next start triggers rescan
                        discovered.retain(|d| d.bot_id != svc.bot_id);
                        save_discovered(&data_dir, &discovered);
                        *consecutive_fails.entry(svc.bot_id.clone()).or_insert(0) += 1;
                    } else {
                        bump_mgr.record_success(&svc.id).await; // provisional
                    }

                    // Don't delay if this was a hard failure — go to next bot immediately
                    continue;
                }
                Ok(()) => {
                    // Reset fail counter on success
                    consecutive_fails.remove(&svc.bot_id);

                    let result = tokio::time::timeout(Duration::from_secs(15), async {
                        loop {
                            if let Ok(msg) = bump_rx.recv().await {
                                if msg.author_id == svc.bot_id {
                                    let d = detect(svc, &msg.raw);
                                    if d.result != DetectionKind::Unknown { return Some(d); }
                                }
                            } else { return None; }
                        }
                    }).await;

                    match result {
                        Ok(Some(d)) => match d.result {
                            DetectionKind::Success => {
                                bump_mgr.record_success(&svc.id).await;
                                println!("[autobump] {} ✅ bumped", svc.name);
                            }
                            DetectionKind::Cooldown => {
                                let m = d.remaining_ms.map_or(0, |ms| ms/60_000);
                                bump_mgr.record_cooldown(&svc.id, d.remaining_ms).await;
                                println!("[autobump] {} ⏳ cooldown ~{}m", svc.name, m);
                            }
                            _ => {
                                bump_mgr.record_success(&svc.id).await;
                                println!("[autobump] {} ⚠ provisional", svc.name);
                            }
                        },
                        _ => {
                            bump_mgr.record_success(&svc.id).await;
                            println!("[autobump] {} ⚠ no reply — provisional", svc.name);
                        }
                    }
                }
            }

            // Human delay between bots (only after a successful interaction attempt)
            if i + 1 < total {
                use rand::Rng;
                let j = if cfg.human_jitter_s > 0 { rand::thread_rng().gen_range(0..=cfg.human_jitter_s) } else { 0 };
                let w = cfg.human_min_delay_s + j;
                println!("[autobump] waiting {}s before next bot...", w);
                tokio::select! {
                    () = tokio::time::sleep(Duration::from_secs(w)) => {}
                    () = shutdown.notified() => break 'outer,
                }
            }
        }

        println!("[autobump] round complete");

        // Vent message
        if cfg.human_messages {
            use rand::Rng;
            if rand::thread_rng().gen_bool(0.3) {
                let msg = random_vent();
                let c = DiscordClient::new(&round_token, "raw", &cfg.bump_channel_id, &cfg.guild_id);
                if c.send_message(&cfg.bump_channel_id, msg).await.is_ok() {
                    println!("[autobump] vent: {msg}");
                }
            }
        }

        // Sleep until next round
        let mut min_ms: i64 = i64::MAX;
        for s in &bump_services {
            let ms = bump_mgr.ms_until_ready(&s.id).await;
            if ms < min_ms { min_ms = ms; }
        }
        let wait = min_ms.max(60_000).min(cfg.round_cooldown_min as i64 * 60_000 + 15_000) as u64;
        println!("[autobump] sleeping {}m {}s until next round", wait/60_000, (wait%60_000)/1000);
        tokio::select! {
            () = tokio::time::sleep(Duration::from_millis(wait)) => {}
            () = shutdown.notified() => break,
        }
    }

    println!("[autobump] stopped {}", profile.name);
}

fn pause(term: &Term) {
    Input::<String>::new()
        .with_prompt("  Press Enter to continue")
        .allow_empty(true)
        .interact_on(term)
        .ok();
}
