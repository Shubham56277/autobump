# Discord Selfbot Method — Rust Implementation

> How this codebase sends slash commands as a user account without any selfbot library.

---

## Overview

No `discord.js-selfbot-v13`. No library abstractions. Everything is raw:
- WebSocket gateway for receiving messages and acquiring `session_id`
- Direct `POST /interactions` for sending slash commands
- Full browser header stack on every request

---

## 1. Gateway Connection

**Endpoint:**
```
wss://gateway.discord.gg/?v=10&encoding=json&compress=zlib-stream
```

**Why zlib-stream:**  
Discord uses one continuous zlib stream per connection. The decompressor state (sliding window dictionary) must be preserved across all frames — never reset between messages. Each complete message ends with the flush marker `0x00 0x00 0xFF 0xFF`.

**Handshake sequence:**
1. Connect WebSocket
2. Receive `op:10 HELLO` → extract `heartbeat_interval`
3. Send `op:2 IDENTIFY` with token + properties (see below)
4. Receive `op:0 READY` → extract `session_id` and own `user.id`
5. Start heartbeat loop at `heartbeat_interval` ms, sending `op:1` with current sequence

**IDENTIFY payload:**
```json
{
  "op": 2,
  "d": {
    "token": "<USER_TOKEN>",
    "capabilities": 16381,
    "properties": {
      "os": "Windows",
      "browser": "Chrome",
      "device": "",
      "system_locale": "en-US",
      "browser_user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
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
}
```

**Key:** `capabilities: 16381` matches the Chrome client. Wrong value = Discord rejects the session silently.

---

## 2. HTTP Header Stack

Every REST request must carry these headers or Discord fingerprints the client as a bot/script:

| Header | Value |
|---|---|
| `Authorization` | `<raw_token>` (no "Bearer" prefix for user tokens) |
| `User-Agent` | `Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36` |
| `X-Super-Properties` | base64-encoded JSON (see below) |
| `X-Discord-Locale` | `en-US` |
| `Content-Type` | `application/json` (on POST) |

**X-Super-Properties** — base64(JSON):
```json
{
  "os": "Windows",
  "browser": "Chrome",
  "device": "",
  "system_locale": "en-US",
  "browser_user_agent": "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36",
  "browser_version": "131.0.0.0",
  "os_version": "10",
  "referrer": "",
  "referring_domain": "",
  "referrer_current": "",
  "referring_domain_current": "",
  "release_channel": "stable",
  "client_build_number": 364780,
  "client_event_source": null
}
```

Base64-encode this JSON string (standard, no padding strip) and send as the header value.

---

## 3. Finding the Slash Command

Before sending `/bump`, resolve the command ID and version for the target bot. Discord rejects interactions with wrong IDs.

**Endpoint:**
```
GET /api/v10/guilds/{guild_id}/application-command-index
```

Returns `application_commands[]` — find the entry where:
- `application_id` == target bot's ID
- `name` == `"bump"`

Extract `id` and `version`. Cache per `(bot_id, command_name)` — this doesn't change unless the bot redeploys.

**Alternative discovery** (finds all bump bots in a channel):
```
GET /api/v10/channels/{channel_id}/application-commands/search?type=1&query=bump&limit=25&include_applications=true
```
Paginate via `next_cursor` until empty. Cross-ref `applications[]` for bot names.

---

## 4. Sending the Slash Command

**Endpoint:**
```
POST /api/v10/interactions
```

**Payload:**
```json
{
  "type": 2,
  "application_id": "<BOT_ID>",
  "guild_id": "<GUILD_ID>",
  "channel_id": "<CHANNEL_ID>",
  "session_id": "<SESSION_ID_FROM_READY>",
  "data": {
    "version": "<CMD_VERSION>",
    "id": "<CMD_ID>",
    "name": "bump",
    "type": 1,
    "options": [],
    "application_command": {
      "id": "<CMD_ID>",
      "application_id": "<BOT_ID>",
      "version": "<CMD_VERSION>",
      "name": "bump",
      "type": 1,
      "description": "",
      "dm_permission": true,
      "integration_types": [0],
      "nsfw": false,
      "options": []
    },
    "attachments": []
  },
  "nonce": "<NONCE>",
  "analytics_location": "slash_ui"
}
```

**Nonce generation** — Discord snowflake format:
```
nonce = (unix_ms - 1420070400000) << 22
```
Send as a string (not integer).

**Success response:** HTTP 204 No Content. Anything else = rejection.

**Critical:** `session_id` must come from the READY event of an active gateway connection. A missing or fake session_id causes a 40002 or silent drop.

---

## 5. Detecting the Bot's Reply

Listen on the gateway for `MESSAGE_CREATE` and `MESSAGE_UPDATE` events in the bump channel. Filter by:
- `channel_id` == bump channel
- `author.id` == target bot's ID

Match the message content / embeds against success and cooldown patterns per service. If no reply within 15 seconds, record provisional success (slash was sent, no rejection received).

---

## 6. Token Rotation (Multi-Account)

Build a pool: `[primary_token, ...extra_tokens]`, deduplicated.  
Round-robin via `token[bump_counter % pool.len()]` — each bump increments the counter.

The gateway connection uses the primary token. REST calls for each bump use the rotated token. Each token gets its own `reqwest::Client` instance per bump call.

---

## 7. Human Behaviour Layer

Bare slash commands at machine speed trigger rate-limit flags.

- **Between bumps:** `min_delay_s + rand(0..jitter_s)` seconds sleep. Default: 60s min.
- **Vent messages:** background task posts random casual messages to the bump channel at `interval_min ± 25%` minute intervals. Makes the account look like a bored human doing manual bumps.
- **Delay is mandatory** — same token sending 10 bumps back to back in one second is an instant flag.

---

## 8. Known Fingerprint Risks

| Risk | Detail |
|---|---|
| `client_build_number` is static | Discord rotates this with every deploy. Stale value is a soft flag. Should be fetched from `https://discord.com/api/v10/updates/stable` or scraped from the client JS at startup. |
| TLS fingerprint | `reqwest` with `rustls` has a different JA3/JA4 than Chrome. Cloudflare sits in front of Discord's API and scores this. Mitigated partially by correct headers but not fully solvable in pure Rust without a Chrome-native TLS stack. |
| Single IP, many tokens | Rotating tokens from one IP is detectable. Proxy per token is the clean fix. |
| Gateway from one token, REST from another | This is fine — Discord doesn't require REST and gateway to use the same token. |

---

## 9. Quick Reference — Endpoints Used

| Purpose | Method | URL |
|---|---|---|
| Get own user | GET | `/api/v10/users/@me` |
| Get channel info (resolve guild_id) | GET | `/api/v10/channels/{channel_id}` |
| List guild slash commands | GET | `/api/v10/guilds/{guild_id}/application-command-index` |
| Search channel bump commands | GET | `/api/v10/channels/{channel_id}/application-commands/search` |
| Send slash command | POST | `/api/v10/interactions` |
| Send message | POST | `/api/v10/channels/{channel_id}/messages` |
| Gateway | WS | `wss://gateway.discord.gg/?v=10&encoding=json&compress=zlib-stream` |
