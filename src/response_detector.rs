//! Detects success / cooldown in bot reply messages.
//!
//! Matches message content + embed text against per-service patterns.

use regex::Regex;
use std::sync::LazyLock;

use crate::config::BumpService;

/// What the detector found.
#[derive(Debug, Clone)]
pub struct DetectionResult {
    pub service_id: String,
    pub result: DetectionKind,
    pub remaining_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DetectionKind {
    Success,
    Cooldown,
    Unknown,
}

/// Extract text from a gateway MESSAGE_CREATE payload.
pub fn extract_text(msg: &serde_json::Value) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(content) = msg.get("content").and_then(serde_json::Value::as_str) {
        parts.push(content.to_string());
    }
    if let Some(embeds) = msg.get("embeds").and_then(serde_json::Value::as_array) {
        for embed in embeds {
            if let Some(t) = embed.get("title").and_then(serde_json::Value::as_str) {
                parts.push(t.to_string());
            }
            if let Some(d) = embed.get("description").and_then(serde_json::Value::as_str) {
                parts.push(d.to_string());
            }
            if let Some(f) = embed.get("footer").and_then(|f| f.get("text")).and_then(serde_json::Value::as_str) {
                parts.push(f.to_string());
            }
            if let Some(fields) = embed.get("fields").and_then(serde_json::Value::as_array) {
                for field in fields {
                    if let Some(n) = field.get("name").and_then(serde_json::Value::as_str) {
                        parts.push(n.to_string());
                    }
                    if let Some(v) = field.get("value").and_then(serde_json::Value::as_str) {
                        parts.push(v.to_string());
                    }
                }
            }
        }
    }
    parts.join(" ").to_lowercase()
}

fn matches(text: &str, patterns: &[String]) -> bool {
    patterns.iter().any(|p| text.contains(&p.to_lowercase()))
}

static HOURS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)\s*h(?:ours?)?").unwrap());
static MINS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)\s*m(?:in(?:utes?)?)?").unwrap());
static SECS_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\d+)\s*s(?:ec(?:onds?)?)?").unwrap());

/// Parse human-readable cooldown text into milliseconds.
fn parse_cooldown_ms(text: &str) -> Option<i64> {
    let mut ms: i64 = 0;
    let mut found = false;
    if let Some(caps) = HOURS_RE.captures(text) {
        ms += caps[1].parse::<i64>().unwrap_or(0) * 3_600_000;
        found = true;
    }
    if let Some(caps) = MINS_RE.captures(text) {
        ms += caps[1].parse::<i64>().unwrap_or(0) * 60_000;
        found = true;
    }
    if let Some(caps) = SECS_RE.captures(text) {
        ms += caps[1].parse::<i64>().unwrap_or(0) * 1_000;
        found = true;
    }
    found.then_some(ms)
}

/// Parse cooldown from a per-service regex.
/// Capture group layout: `(hours)(minutes)` or just `(minutes)`.
fn parse_cooldown_regex(text: &str, pattern: &str) -> Option<i64> {
    let re = Regex::new(&format!("(?i){pattern}")).ok()?;
    let caps = re.captures(text)?;
    // Two capture groups → hours + minutes
    if caps.len() >= 3 {
        let hours = caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
        let mins  = caps.get(2).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
        return Some((hours * 60 + mins) * 60_000);
    }
    // One capture group → minutes
    if caps.len() >= 2 {
        let mins = caps.get(1).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
        return Some(mins * 60_000);
    }
    None
}

/// Try to detect success or cooldown from a message, given the service it came from.
pub fn detect(service: &BumpService, msg: &serde_json::Value) -> DetectionResult {
    let text = extract_text(msg);
    if matches(&text, &service.success_patterns) {
        return DetectionResult {
            service_id: service.id.clone(),
            result: DetectionKind::Success,
            remaining_ms: None,
        };
    }
    if matches(&text, &service.cooldown_patterns) {
        // Try precise regex first, then generic parser
        let remaining_ms = service
            .cooldown_regex
            .as_deref()
            .and_then(|re| parse_cooldown_regex(&text, re))
            .or_else(|| parse_cooldown_ms(&text));
        return DetectionResult {
            service_id: service.id.clone(),
            result: DetectionKind::Cooldown,
            remaining_ms,
        };
    }
    DetectionResult {
        service_id: service.id.clone(),
        result: DetectionKind::Unknown,
        remaining_ms: None,
    }
}
