//! Human-like timing: Box-Muller Gaussian jitter, quiet hours, daily skip plan,
//! presence rotation delay.

use chrono::Timelike as _;
use rand::Rng;

use crate::settings::Settings;

// ── schedule calc ──────────────────────────────────────────────────────────────

#[derive(Debug, Clone)]
pub struct ScheduleCalc {
    /// Total wait in milliseconds.
    pub delay_ms: u64,
    /// Jitter component added on top of the base cooldown (minutes).
    pub jitter_minutes: f64,
    /// ISO-8601 timestamp of the next scheduled run.
    pub next_run_iso: String,
    /// True when the target time was inside quiet hours and was deferred to wake time.
    pub deferred_by_quiet_hours: bool,
}

// ── distributions ──────────────────────────────────────────────────────────────

/// Box-Muller Gaussian in [min, max].  Re-samples tail outliers (< 1% hit rate).
pub fn gaussian_random(min: f64, max: f64) -> f64 {
    let mut rng = rand::thread_rng();
    loop {
        let u: f64 = rng.r#gen::<f64>().max(f64::EPSILON);
        let v: f64 = rng.r#gen::<f64>().max(f64::EPSILON);
        let n = (-2.0 * u.ln()).sqrt() * (2.0 * std::f64::consts::PI * v).cos();
        let val = n / 5.0 + 0.5; // scale to approx [0,1]
        if (0.0..=1.0).contains(&val) {
            return min + val * (max - min);
        }
    }
}

/// Blended random: 45% uniform, 55% Gaussian — covers the full [min, max] span
/// without always landing near the midpoint.
pub fn human_spread_random(min: f64, max: f64) -> f64 {
    if max <= min {
        return min;
    }
    if rand::thread_rng().r#gen::<f64>() < 0.45 {
        min + rand::thread_rng().r#gen::<f64>() * (max - min)
    } else {
        gaussian_random(min, max)
    }
}

// ── schedule ───────────────────────────────────────────────────────────────────

/// Compute the next bump delay using configured jitter range + optional quiet-hours deferral.
/// `base_cooldown_min` is the bot's stated cooldown period (e.g. 120 for DISBOARD).
pub fn calculate_next_delay_ms(base_cooldown_min: f64, cfg: &Settings) -> ScheduleCalc {
    let min_min = cfg.jitter_min_minutes.max(0.5);
    let max_min = cfg.jitter_max_minutes.max(min_min + 1.0);

    let jitter_minutes = human_spread_random(min_min, max_min);
    let extra_secs = rand::thread_rng().gen_range(0u64..45) as f64;
    let mut total_ms =
        ((base_cooldown_min + jitter_minutes) * 60.0 * 1_000.0 + extra_secs * 1_000.0) as u64;

    let mut deferred = false;
    let target_dt = chrono::Utc::now()
        + chrono::TimeDelta::milliseconds(i64::try_from(total_ms).unwrap_or(i64::MAX));

    if cfg.quiet_hours_enabled && is_within_quiet_hours_at(cfg, &target_dt) {
        deferred = true;
        // Defer to quiet_hours_end_utc + small jitter
        let wake_jitter_min = human_spread_random(min_min, max_min) as u32;
        let mut wake = target_dt
            .with_hour(u32::from(cfg.quiet_hours_end_utc))
            .unwrap_or(target_dt)
            .with_minute(wake_jitter_min % 60)
            .unwrap_or(target_dt)
            .with_second(rand::thread_rng().gen_range(0u32..59))
            .unwrap_or(target_dt);
        if wake <= target_dt {
            wake += chrono::TimeDelta::days(1);
        }
        total_ms = u64::try_from((wake - chrono::Utc::now()).num_milliseconds().max(60_000))
            .unwrap_or(60_000);
    }

    let next_run = chrono::Utc::now()
        + chrono::TimeDelta::milliseconds(i64::try_from(total_ms).unwrap_or(i64::MAX));

    ScheduleCalc {
        delay_ms: total_ms,
        jitter_minutes,
        next_run_iso: next_run.to_rfc3339(),
        deferred_by_quiet_hours: deferred,
    }
}

// ── quiet hours ────────────────────────────────────────────────────────────────

pub fn is_within_quiet_hours(cfg: &Settings) -> bool {
    is_within_quiet_hours_at(cfg, &chrono::Utc::now())
}

fn is_within_quiet_hours_at(
    cfg: &Settings,
    at: &chrono::DateTime<chrono::Utc>,
) -> bool {
    if !cfg.quiet_hours_enabled {
        return false;
    }
    let hour = at.hour();
    let start = u32::from(cfg.quiet_hours_start_utc);
    let end = u32::from(cfg.quiet_hours_end_utc);
    if start < end {
        hour >= start && hour < end
    } else {
        // window wraps midnight (e.g. 22–06)
        hour >= start || hour < end
    }
}

// ── daily skip plan ────────────────────────────────────────────────────────────

/// Generate `target_skips` random timestamps spread across a 24h window.
/// Returns `(target_skips, planned_timestamps_ms)`.
pub fn generate_daily_skip_plan(
    window_start_ms: u64,
    min_miss: u32,
    max_miss: u32,
) -> (u32, Vec<u64>) {
    let mut rng = rand::thread_rng();
    let safe_max = max_miss.max(min_miss);
    let target = min_miss + rng.gen_range(0..=(safe_max - min_miss));

    if target == 0 {
        return (0, Vec::new());
    }

    // Spread skips across 35m–21.8h window to avoid early/late clustering
    let min_start_ms: u64 = 35 * 60 * 1_000;
    let max_end_ms: u64 = (21.8 * 3_600.0 * 1_000.0) as u64;
    let usable = max_end_ms - min_start_ms;
    let slice_ms = usable / u64::from(target);

    let mut timestamps = Vec::with_capacity(target as usize);
    for i in 0..target {
        let slice_start = min_start_ms + u64::from(i) * slice_ms;
        let slice_end = slice_start + slice_ms;
        let padding = (slice_ms as f64 * 0.12) as u64;
        let low = slice_start + padding;
        let high = (slice_end.saturating_sub(padding)).max(low + 60_000);
        let offset = low + rng.gen_range(0..(high - low));
        timestamps.push(window_start_ms + offset);
    }

    timestamps.sort_unstable();
    (target, timestamps)
}

// ── presence timing ────────────────────────────────────────────────────────────

/// Return next presence rotation delay: base ± 10% with natural variance.
pub fn calculate_presence_rotation_delay_ms(cfg: &Settings) -> u64 {
    let base_ms = f64::from(cfg.presence_rotation_minutes.max(15)) * 60_000.0;
    human_spread_random(base_ms * 0.9, base_ms * 1.1) as u64
}
