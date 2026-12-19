# AutoBump

Multi-token Discord selfbot auto-bumper with humanizer, web dashboard, and 24/7 hosting support.

## Features

- **15 bump bots** supported out of the box (DISBOARD, Discadia, DH Bump, DisListing, Discofy, GuildSeek, Dizord, ModMate, and more)
- **Multi-token humanizer** — rotate between multiple selfbot tokens per bump
- **Human delays** — configurable min delay + random jitter between bumps
- **Random vent messages** — sends human-like messages in the channel periodically
- **Web dashboard** — real-time status, bot management, settings
- **Vercel + Wispbyte** — host dashboard on Vercel, bot on Wispbyte (free)

## Setup

### 1. Configure settings

```bash
cp data/settings.example.json data/settings.json
# Edit data/settings.json with your token, channel ID, guild ID
```

### 2. Run locally

```bash
PORT=4000 cargo run --release
```

Open `http://localhost:4000/admin`

### 3. Deploy to Wispbyte (free 24/7)

1. Create a **Rust** server on [wispbyte.com](https://wispbyte.com)
2. Upload this repo
3. Copy `data/settings.example.json` → `data/settings.json` and fill in your values
4. Startup command: `cargo run --release`
5. Set env var: `PORT=8080`

### 4. Deploy dashboard to Vercel

Upload the `vercel/` folder to [vercel.com](https://vercel.com).  
On first visit, enter your Wispbyte server URL (e.g. `http://node1.wispbyte.com:25400`).

## Environment Variables

| Variable | Description |
|---|---|
| `PORT` | HTTP port for the dashboard (default: 3000) |
| `RUST_LOG` | Log level: `info` or `debug` |

## Settings

Edit `data/settings.json`:

| Field | Description |
|---|---|
| `USER_TOKEN` | Your Discord user token |
| `BUMP_CHANNEL_ID` | Channel ID where bump bots are present |
| `GUILD_ID` | Your server's guild ID |
| `EXTRA_TOKENS` | Additional tokens for humanizer rotation |
| `HUMAN_MIN_DELAY_S` | Minimum seconds between bumps (default: 60) |
| `HUMAN_JITTER_S` | Random extra seconds added (default: 90) |
| `HUMAN_MESSAGES` | Send random vent messages (default: true) |
| `HUMAN_MSG_INTERVAL_MIN` | Minutes between vent messages (default: 60) |
