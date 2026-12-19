//! Static service registry — all bump bots discovered in the channel.
//! Extra bots added via the admin dashboard are merged at runtime from settings.

use serde::{Deserialize, Serialize};

/// One bump service definition.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BumpService {
    pub id: String,
    pub name: String,
    pub bot_id: String,
    pub command: String,
    pub success_patterns: Vec<String>,
    pub cooldown_patterns: Vec<String>,
    #[serde(default)]
    pub is_extra: bool,
}

/// All bump bots — hardcoded from guild application-command-index scan.
pub fn static_services() -> Vec<BumpService> {
    vec![
        // ── Tier 1 — most popular ───────────────────────────────────────────
        BumpService {
            id: "disboard".into(), name: "DISBOARD".into(),
            bot_id: "302050872383242240".into(), command: "bump".into(),
            success_patterns: vec!["bump done".into(), "bumped".into(), "server has been bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "you need to wait".into(), "try again in".into()],
            is_extra: false,
        },
        BumpService {
            id: "discadia".into(), name: "Discadia".into(),
            bot_id: "1222548162741538938".into(), command: "bump".into(),
            success_patterns: vec!["has been bumped".into(), "successfully bumped".into(), "bump successful".into()],
            cooldown_patterns: vec!["you can bump again".into(), "please wait".into(), "hours remaining".into()],
            is_extra: false,
        },
        BumpService {
            id: "dhbump".into(), name: "DH Bump".into(),
            bot_id: "826100334534328340".into(), command: "bump".into(),
            success_patterns: vec!["bump sent".into(), "bumped successfully".into(), "your server has been bumped".into(), "bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "dislisting".into(), name: "DisListing".into(),
            bot_id: "879080733564624956".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "successfully bumped".into(), "server bumped".into(), "bump successful".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into(), "hours remaining".into()],
            is_extra: false,
        },
        BumpService {
            id: "discofy".into(), name: "Discofy".into(),
            bot_id: "1528446414076772563".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "server bumped".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["4 hours".into(), "please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "guildseek".into(), name: "GuildSeek".into(),
            bot_id: "1379527568671113226".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "top of the listing".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "dizord".into(), name: "Dizord".into(),
            bot_id: "1452583765472837754".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "server on dizord".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "modmate".into(), name: "ModMate | Bump".into(),
            bot_id: "1562453235313147975".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "discordery".into(), "successfully bumped".into(), "server listing".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        // ── Tier 2 ─────────────────────────────────────────────────────────
        BumpService {
            id: "dsme".into(), name: "DS.ME".into(),
            bot_id: "493224032167002123".into(), command: "bump".into(),
            success_patterns: vec!["successfully bumped".into(), "bump successful".into(), "bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "you can bump again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "discodus".into(), name: "Discodus".into(),
            bot_id: "1159147139960676422".into(), command: "bump".into(),
            success_patterns: vec!["server appear".into(), "bumped".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "dify".into(), name: "D-ify.net".into(),
            bot_id: "1326784586696626176".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "server bumped".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["2 hour cooldown".into(), "please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "dls".into(), name: "DLS".into(),
            bot_id: "341738423134060544".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "successfully bumped".into(), "server bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "greed".into(), name: "greed".into(),
            bot_id: "1149535834756874250".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "bump your server".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "carlbot".into(), name: "Carl-bot".into(),
            bot_id: "235148962103951360".into(), command: "bump".into(),
            success_patterns: vec!["bumped".into(), "server has been bumped".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
        BumpService {
            id: "servermonitoring".into(), name: "Server Monitoring".into(),
            bot_id: "315926021457051650".into(), command: "bump".into(),
            success_patterns: vec!["rank increased".into(), "bumped".into(), "successfully bumped".into()],
            cooldown_patterns: vec!["please wait".into(), "try again in".into(), "cooldown".into()],
            is_extra: false,
        },
    ]
}

/// Returns static + extra services merged. Extras with duplicate bot_ids are dropped.
pub fn all_services(extras: &[BumpService]) -> Vec<BumpService> {
    let all = static_services();
    let static_ids: std::collections::HashSet<String> =
        all.iter().map(|s| s.bot_id.clone()).collect();
    let filtered: Vec<BumpService> = extras
        .iter()
        .filter(|e| !static_ids.contains(&e.bot_id))
        .cloned()
        .collect();
    [all, filtered].concat()
}
