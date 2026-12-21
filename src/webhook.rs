//! Discord webhook notifier — sends embed alerts on bump events.
//!
//! No-ops silently when `url` is None so callers never need to guard.

use std::time::Duration;

#[derive(Debug, Clone, Default)]
pub struct WebhookField {
    pub name: String,
    pub value: String,
    pub inline: bool,
}

impl WebhookField {
    pub fn new(name: impl Into<String>, value: impl Into<String>, inline: bool) -> Self {
        Self { name: name.into(), value: value.into(), inline }
    }
}

pub struct WebhookNotifier {
    url: Option<String>,
    client: reqwest::Client,
}

impl WebhookNotifier {
    pub fn new(url: Option<String>) -> Self {
        let url = url.and_then(|u| if u.trim().is_empty() { None } else { Some(u) });
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("webhook client build failed");
        Self { url, client }
    }

    /// Fire-and-forget embed alert.  Returns immediately — delivery errors are logged only.
    pub async fn send_alert(
        &self,
        title: impl AsRef<str>,
        description: impl AsRef<str>,
        color: u32,
        fields: Vec<WebhookField>,
    ) {
        let Some(ref url) = self.url else { return };

        let field_json: Vec<serde_json::Value> = fields
            .into_iter()
            .map(|f| serde_json::json!({
                "name":   f.name,
                "value":  f.value,
                "inline": f.inline,
            }))
            .collect();

        let payload = serde_json::json!({
            "username": "AutoBump Telemetry",
            "embeds": [{
                "title":       title.as_ref(),
                "description": description.as_ref(),
                "color":       color,
                "fields":      field_json,
                "timestamp":   chrono::Utc::now().to_rfc3339(),
                "footer":      { "text": "autobump v4" }
            }]
        });

        if let Err(e) = self
            .client
            .post(url)
            .json(&payload)
            .send()
            .await
        {
            tracing::warn!("[webhook] delivery failed: {e}");
        }
    }
}
