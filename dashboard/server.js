'use strict';

const express     = require('express');
const settings    = require('../src/settings');
const bumpManager = require('../src/bumpManager');

const app = express();
app.use(express.urlencoded({ extended: true }));
app.use(express.json());

let _restartFn = null;
function registerRestartCallback(fn) { _restartFn = fn; }

// ── hardcoded credentials ─────────────────────────────────────────────────────

const LOGIN_USER = 'lucifer';
const LOGIN_PASS = 'Shubham@233';

// ── helpers ───────────────────────────────────────────────────────────────────

function fmtMs(ms) {
  if (ms <= 0) return '0s';
  const h = Math.floor(ms / 3_600_000);
  const m = Math.floor((ms % 3_600_000) / 60_000);
  const s = Math.floor((ms % 60_000) / 1_000);
  const p = [];
  if (h) p.push(h + 'h');
  if (m) p.push(m + 'm');
  if (s || !p.length) p.push(s + 's');
  return p.join(' ');
}

function fmtAgo(ts) {
  if (!ts) return 'never';
  const d = Date.now() - new Date(ts).getTime();
  const h = Math.floor(d / 3_600_000);
  const m = Math.floor((d % 3_600_000) / 60_000);
  const s = Math.floor((d % 60_000) / 1_000);
  if (h > 0) return h + 'h ' + m + 'm ago';
  if (m > 0) return m + 'm ' + s + 's ago';
  return s + 's ago';
}

// ── session auth (cookie-based, no repeated prompts) ──────────────────────────

const activeSessions = new Set();

function generateToken() {
  return require('crypto').randomBytes(32).toString('hex');
}

function requireSession(req, res, next) {
  const token = req.headers['x-session'] || req.query?.session || '';
  if (activeSessions.has(token)) return next();
  res.status(401).json({ error: 'Not logged in' });
}

// ── auth API ──────────────────────────────────────────────────────────────────

app.post('/api/login', (req, res) => {
  const { username, password } = req.body;
  if (username === LOGIN_USER && password === LOGIN_PASS) {
    const token = generateToken();
    activeSessions.add(token);
    return res.json({ ok: true, session: token });
  }
  res.status(403).json({ ok: false, error: 'Invalid username or password' });
});

// ── API routes (all session-gated, no extra passwords) ────────────────────────

app.get('/api/status', (_req, res) => {
  try {
    const rows = bumpManager.getStatusAll();
    res.json({
      ok: true,
      updatedAt: new Date().toISOString(),
      services: rows.map(r => ({
        id:          r.service.id,
        name:        r.service.name,
        botId:       r.service.botId,
        ready:       r.ready,
        msRemaining: r.msRemaining,
        timer:       r.ready ? 'READY' : fmtMs(r.msRemaining),
        totalBumps:  r.state.totalBumps ?? 0,
        lastBumpAt:  r.state.lastBumpAt,
        lastAgo:     fmtAgo(r.state.lastBumpAt),
        lastResult:  r.state.lastResult,
        isExtra:     !!r.service.isExtra,
      })),
    });
  } catch (e) {
    res.status(500).json({ ok: false, error: e.message });
  }
});

app.get('/api/discord-info', requireSession, (_req, res) => {
  const cfg = settings.load();
  // Return masked token + channel info for display
  const masked = cfg.USER_TOKEN ? '***' + cfg.USER_TOKEN.slice(-6) : 'Not set';
  res.json({
    ok: true,
    token: masked,
    channelId: cfg.BUMP_CHANNEL_ID || 'Not set',
  });
});

app.post('/api/restart', requireSession, (_req, res) => {
  res.json({ ok: true });
  if (_restartFn) setTimeout(_restartFn, 300);
});

app.get('/api/bots', requireSession, (_req, res) => {
  const { getAllServices, STATIC_SERVICES } = require('../config');
  const staticIds = new Set(STATIC_SERVICES.map(s => s.botId));
  res.json({
    ok: true,
    bots: getAllServices().map(s => ({
      id: s.id, name: s.name, botId: s.botId,
      command: s.command, isExtra: !staticIds.has(s.botId),
    })),
  });
});

app.post('/api/bots/add', requireSession, async (req, res) => {
  const rawId = (req.body.botId || '').trim();
  if (!/^\d{17,19}$/.test(rawId))
    return res.status(400).json({ error: 'Invalid bot ID — must be a 17–19 digit Discord snowflake.' });

  const { getAllServices } = require('../config');
  if (getAllServices().some(s => s.botId === rawId))
    return res.status(400).json({ error: 'That bot ID is already in the list.' });

  let botName = 'Bot ' + rawId;
  try {
    const cfg = settings.load();
    botName = await new Promise(resolve => {
      const https = require('https');
      const r = https.get({
        hostname: 'discord.com',
        path: '/api/v10/users/' + rawId,
        headers: { Authorization: cfg.USER_TOKEN || '' },
        timeout: 6000,
      }, res2 => {
        let body = '';
        res2.on('data', c => body += c);
        res2.on('end', () => {
          try { const d = JSON.parse(body); resolve(d.username || d.global_name || ('Bot ' + rawId)); }
          catch { resolve('Bot ' + rawId); }
        });
      });
      r.on('error', () => resolve('Bot ' + rawId));
      r.on('timeout', () => { r.destroy(); resolve('Bot ' + rawId); });
    });
  } catch (_) {}

  const newSvc = {
    id: 'extra_' + rawId, name: botName, botId: rawId, command: 'bump', isExtra: true,
    successPatterns: ['bumped', 'successfully bumped', 'bump done', 'server has been bumped'],
    cooldownPatterns: ['please wait', 'try again in', 'cooldown', 'you need to wait'],
  };

  const cfg    = settings.load();
  const extras = Array.isArray(cfg.EXTRA_SERVICES) ? cfg.EXTRA_SERVICES : [];
  extras.push(newSvc);
  settings.save({ EXTRA_SERVICES: extras });

  console.log(`[Dashboard] Added bot: ${botName} (${rawId})`);
  res.json({ ok: true, bot: { id: newSvc.id, name: botName, botId: rawId } });
});

app.post('/api/bots/remove', requireSession, (req, res) => {
  const botId = (req.body.botId || '').trim();
  const { STATIC_SERVICES } = require('../config');
  if (STATIC_SERVICES.some(s => s.botId === botId))
    return res.status(400).json({ error: 'Cannot remove a built-in bot.' });
  const cfg    = settings.load();
  const extras = (cfg.EXTRA_SERVICES || []).filter(s => s.botId !== botId);
  settings.save({ EXTRA_SERVICES: extras });
  res.json({ ok: true });
});

app.post('/api/settings', requireSession, (req, res) => {
  const updated = settings.save({
    USER_TOKEN:            (req.body.USER_TOKEN            || '').trim() || undefined,
    BUMP_CHANNEL_ID:       (req.body.BUMP_CHANNEL_ID       || '').trim(),
    BETWEEN_BUMPS_DELAY_S: Math.max(3,  parseInt(req.body.BETWEEN_BUMPS_DELAY_S || '8',   10)),
    ROUND_COOLDOWN_MIN:    Math.max(30, parseInt(req.body.ROUND_COOLDOWN_MIN    || '120', 10)),
    COOLDOWN_GRACE_S:      Math.max(0,  parseInt(req.body.COOLDOWN_GRACE_S      || '15',  10)),
    DEBUG:                 req.body.DEBUG === 'true' || req.body.DEBUG === true,
  });
  res.json({ ok: true, settings: updated });
});

app.get('/api/settings', requireSession, (_req, res) => {
  const cfg = settings.load();
  res.json({
    ok: true,
    settings: {
      ...cfg,
      USER_TOKEN: cfg.USER_TOKEN ? '***' + cfg.USER_TOKEN.slice(-6) : '',
    },
  });
});

// ── single page ───────────────────────────────────────────────────────────────

app.get('/',      (_req, res) => res.send(mainPageHtml()));
app.get('/admin', (_req, res) => res.redirect('/'));

// ── full single-page HTML ─────────────────────────────────────────────────────

function mainPageHtml() {
  return `<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="UTF-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>AutoBump — Dashboard</title>
<style>
:root{
  --bg:#0a0c10;--surface:#111318;--border:#1e2228;--border2:#2a2f3a;
  --text:#e6edf3;--muted:#8b949e;--dim:#484f58;
  --blue:#58a6ff;--green:#3fb950;--red:#f85149;--orange:#f0883e;--yellow:#e3b341;
  --green-bg:#1a3d22;--red-bg:#3d1a1a;--blue-bg:#1a2a3d;
  --purple:#a371f7;--purple-bg:#1a1a3d;
}
*{box-sizing:border-box;margin:0;padding:0}
body{background:var(--bg);color:var(--text);font-family:'Segoe UI',system-ui,sans-serif;min-height:100vh}

/* ── login ── */
.login-wrap{display:flex;align-items:center;justify-content:center;min-height:100vh;background:radial-gradient(ellipse at center,#0d1117 0%,#0a0c10 70%)}
.login-box{background:var(--surface);border:1px solid var(--border2);border-radius:16px;padding:40px;width:380px;box-shadow:0 8px 32px rgba(0,0,0,.5)}
.login-box h1{color:var(--blue);margin-bottom:6px;font-size:1.4rem;text-align:center}
.login-box .sub{color:var(--muted);font-size:.82rem;text-align:center;margin-bottom:28px}
.login-box label{display:block;font-size:.78rem;color:var(--muted);margin-bottom:5px;font-weight:500}
.login-box input{width:100%;background:var(--bg);border:1px solid var(--border2);color:var(--text);padding:11px 14px;border-radius:8px;font-size:.92rem;margin-bottom:16px;transition:border .15s}
.login-box input:focus{outline:none;border-color:var(--blue)}
.login-box button{width:100%;padding:12px;border-radius:8px;border:none;background:linear-gradient(135deg,#58a6ff,#a371f7);color:#fff;font-size:.95rem;font-weight:700;cursor:pointer;transition:opacity .15s}
.login-box button:hover{opacity:.9}
.login-err{color:var(--red);font-size:.8rem;text-align:center;margin-bottom:12px;min-height:20px}

/* ── header ── */
header{background:var(--surface);border-bottom:1px solid var(--border);padding:0 24px;height:56px;display:flex;align-items:center;justify-content:space-between;position:sticky;top:0;z-index:100}
.logo{display:flex;align-items:center;gap:10px;font-weight:700;font-size:1.05rem;color:var(--blue)}
.logo svg{width:22px;height:22px}
.user-info{display:flex;align-items:center;gap:10px}
.user-badge{display:flex;align-items:center;gap:6px;background:var(--bg);border:1px solid var(--border2);border-radius:8px;padding:5px 12px;font-size:.78rem;color:var(--muted)}
.user-badge .dot{width:6px;height:6px;border-radius:50%;background:var(--green);box-shadow:0 0 4px var(--green)}
.header-actions{display:flex;align-items:center;gap:8px}
.btn{display:inline-flex;align-items:center;gap:6px;padding:7px 14px;border-radius:6px;border:1px solid var(--border2);background:var(--surface);color:var(--muted);cursor:pointer;font-size:.82rem;text-decoration:none;transition:all .15s}
.btn:hover{color:var(--text);border-color:var(--muted)}
.status-dot{width:8px;height:8px;border-radius:50%;background:var(--green);box-shadow:0 0 6px var(--green);flex-shrink:0}
.status-dot.off{background:var(--red);box-shadow:0 0 6px var(--red)}

/* ── layout ── */
.container{max-width:1200px;margin:0 auto;padding:24px}
.progress-wrap{height:2px;background:var(--border);margin-bottom:24px;border-radius:1px}
.progress-fill{height:100%;background:var(--blue);border-radius:1px;transition:width .1s linear}

/* ── tabs ── */
.tabs{display:flex;gap:4px;margin-bottom:24px;background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:4px}
.tab{flex:1;padding:10px;text-align:center;border-radius:8px;cursor:pointer;font-size:.85rem;font-weight:500;color:var(--muted);transition:all .15s}
.tab:hover{color:var(--text)}
.tab.active{background:var(--blue-bg);color:var(--blue);border:1px solid rgba(88,166,255,.3)}
.tab-content{display:none}
.tab-content.active{display:block}

/* ── stat cards ── */
.stats{display:grid;grid-template-columns:repeat(auto-fit,minmax(140px,1fr));gap:12px;margin-bottom:24px}
.stat{background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:16px;text-align:center}
.stat .n{font-size:2rem;font-weight:700;color:var(--blue);line-height:1}
.stat .l{font-size:.7rem;color:var(--muted);margin-top:5px;text-transform:uppercase;letter-spacing:.06em}

/* ── action bar ── */
.action-bar{background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:14px 18px;margin-bottom:24px;display:flex;align-items:center;gap:12px;flex-wrap:wrap}
.action-bar span{font-size:.82rem;color:var(--muted);margin-right:4px}
.qa-btn{display:inline-flex;align-items:center;gap:5px;padding:6px 14px;border-radius:6px;border:1px solid var(--border2);background:transparent;color:var(--text);cursor:pointer;font-size:.82rem;transition:all .15s}
.qa-btn:hover{background:var(--border2)}
.qa-btn.green{border-color:var(--green);color:var(--green)}
.qa-btn.green:hover{background:var(--green-bg)}
.qa-btn.red{border-color:var(--red);color:var(--red)}
.qa-btn.red:hover{background:var(--red-bg)}
.qa-btn.blue{border-color:var(--blue);color:var(--blue)}
.qa-btn.blue:hover{background:var(--blue-bg)}
.qa-btn.purple{border-color:var(--purple);color:var(--purple)}
.qa-btn.purple:hover{background:var(--purple-bg)}

/* ── service grid ── */
.grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(300px,1fr));gap:12px}
.card{background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:18px;transition:border-color .2s}
.card.ready{border-color:var(--green)}
.card.waiting{border-color:#3d2a1a}
.card-top{display:flex;justify-content:space-between;align-items:center;margin-bottom:12px}
.card-name{font-weight:600;font-size:.95rem;display:flex;align-items:center;gap:7px}
.card-id{font-size:.65rem;color:var(--dim);font-family:monospace}
.badge{font-size:.65rem;font-weight:700;padding:3px 9px;border-radius:20px;white-space:nowrap}
.badge.ready{background:var(--green-bg);color:var(--green)}
.badge.waiting{background:#3d2a1a;color:var(--orange)}
.countdown{font-size:2rem;font-weight:700;color:var(--orange);font-variant-numeric:tabular-nums;min-height:2.5rem;line-height:1;margin-bottom:10px}
.countdown.ready-text{color:var(--green);font-size:1.4rem}
.card-foot{display:flex;justify-content:space-between;align-items:center;font-size:.72rem;color:var(--muted);border-top:1px solid var(--border);padding-top:10px;margin-top:4px}
.result-dot{display:inline-block;width:7px;height:7px;border-radius:50%;margin-right:4px;vertical-align:middle}
.result-dot.success{background:var(--green)}
.result-dot.cooldown{background:var(--orange)}
.result-dot.skipped,.result-dot.null{background:var(--dim)}

/* ── settings panel ── */
.section{background:var(--surface);border:1px solid var(--border);border-radius:10px;padding:22px;margin-bottom:18px}
.section h2{font-size:.88rem;font-weight:600;color:var(--blue);margin-bottom:16px;padding-bottom:8px;border-bottom:1px solid var(--border)}
.field{margin-bottom:14px}
.field label{display:block;font-size:.78rem;color:var(--muted);margin-bottom:5px;font-weight:500}
.field input{width:100%;background:var(--bg);border:1px solid var(--border2);color:var(--text);padding:9px 12px;border-radius:6px;font-size:.88rem}
.field input:focus{outline:none;border-color:var(--blue)}
.hint{font-size:.7rem;color:var(--dim);margin-top:3px}
.row3{display:grid;grid-template-columns:1fr 1fr 1fr;gap:10px}
.wrap{position:relative}
.wrap input{padding-right:70px}
.show-btn{position:absolute;right:8px;top:50%;transform:translateY(-50%);background:var(--border2);border:none;color:var(--muted);padding:3px 8px;border-radius:4px;cursor:pointer;font-size:.72rem}

/* ── bot management ── */
.bot-row{display:flex;align-items:center;justify-content:space-between;padding:9px 0;border-bottom:1px solid var(--border)}
.bot-row:last-child{border:none}
.bot-info .bot-name{font-weight:600;font-size:.88rem}
.bot-info .bot-id{font-size:.7rem;color:var(--dim);font-family:monospace}
.remove-btn{background:none;border:1px solid var(--red);color:var(--red);padding:3px 10px;border-radius:4px;cursor:pointer;font-size:.72rem}
.remove-btn:hover{background:var(--red-bg)}
.builtin-tag{font-size:.68rem;color:var(--dim);border:1px solid var(--border2);padding:2px 7px;border-radius:4px}
.add-row{display:flex;gap:8px;margin-top:12px}
.add-row input{flex:1;margin:0}
.add-row button{background:var(--blue-bg);color:var(--blue);border:1px solid var(--blue);padding:9px 16px;border-radius:6px;cursor:pointer;font-size:.82rem;white-space:nowrap}

/* ── modal ── */
.modal-backdrop{display:none;position:fixed;inset:0;background:rgba(0,0,0,.7);z-index:200;align-items:center;justify-content:center}
.modal-backdrop.open{display:flex}
.modal{background:var(--surface);border:1px solid var(--border2);border-radius:12px;padding:28px;width:420px;max-width:90vw}
.modal h3{font-size:1rem;margin-bottom:16px;color:var(--blue)}
.modal input{width:100%;background:var(--bg);border:1px solid var(--border2);color:var(--text);padding:9px 12px;border-radius:6px;font-size:.9rem;margin-bottom:12px}
.modal input:focus{outline:none;border-color:var(--blue)}
.modal-actions{display:flex;gap:8px;margin-top:4px}
.modal-actions button{flex:1;padding:9px;border-radius:6px;border:none;cursor:pointer;font-size:.88rem;font-weight:600}
.modal-actions .confirm{background:var(--green-bg);color:var(--green);border:1px solid var(--green)}
.modal-actions .cancel{background:var(--border);color:var(--muted);border:1px solid var(--border2)}
.save-btn{background:var(--green-bg);color:var(--green);border:1px solid var(--green);padding:10px 24px;border-radius:6px;cursor:pointer;font-size:.9rem;font-weight:600;margin-top:8px}
.save-btn:hover{background:#265c2e}

/* ── toast ── */
.msg-toast{position:fixed;bottom:24px;right:24px;padding:12px 18px;border-radius:8px;font-size:.85rem;font-weight:500;z-index:300;opacity:0;transform:translateY(10px);transition:all .2s}
.msg-toast.show{opacity:1;transform:translateY(0)}
.msg-toast.ok{background:#1f4a26;color:var(--green);border:1px solid var(--green)}
.msg-toast.err{background:var(--red-bg);color:var(--red);border:1px solid var(--red)}

.footer{font-size:.7rem;color:var(--dim);text-align:right;margin-top:16px}
.check-row{display:flex;align-items:center;gap:8px}
input[type=checkbox]{width:15px;height:15px;accent-color:var(--blue)}
.msg{padding:10px 14px;border-radius:6px;margin-bottom:16px;font-size:.85rem}
.msg.ok{background:var(--green-bg);color:var(--green);border:1px solid var(--green)}
.msg.err{background:var(--red-bg);color:var(--red);border:1px solid var(--red)}
</style>
</head>
<body>

<!-- ═══ LOGIN SCREEN ═══ -->
<div id="loginScreen">
  <div class="login-wrap">
    <div class="login-box">
      <h1>⚡ AutoBump</h1>
      <div class="sub">Discord Auto-Bump Manager</div>
      <div class="login-err" id="loginErr"></div>
      <label>Username</label>
      <input type="text" id="loginUser" placeholder="Enter username" autocomplete="off">
      <label>Password</label>
      <input type="password" id="loginPass" placeholder="Enter password">
      <button onclick="doLogin()">Log In</button>
    </div>
  </div>
</div>

<!-- ═══ MAIN APP (hidden until login) ═══ -->
<div id="mainApp" style="display:none">
  <header>
    <div class="logo">
      <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2"><path d="M13 10V3L4 14h7v7l9-11h-7z"/></svg>
      AutoBump
    </div>
    <div class="user-info">
      <div class="user-badge">
        <span class="dot"></span>
        <span id="discordInfo">Loading…</span>
      </div>
      <span class="status-dot" id="sdot"></span>
      <span id="slabel" style="font-size:.78rem;color:var(--muted)">connecting…</span>
      <button class="btn" onclick="doLogout()">🚪 Logout</button>
    </div>
  </header>

  <div class="container">
    <div class="progress-wrap"><div class="progress-fill" id="pfill" style="width:100%"></div></div>

    <!-- Tabs -->
    <div class="tabs">
      <div class="tab active" onclick="switchTab('monitor')">📊 Monitor</div>
      <div class="tab" onclick="switchTab('bots')">🤖 Bots</div>
      <div class="tab" onclick="switchTab('settings')">⚙ Settings</div>
    </div>

    <!-- ═══ TAB: MONITOR ═══ -->
    <div class="tab-content active" id="tab-monitor">
      <div class="stats" id="stats"></div>
      <div class="action-bar">
        <span>Actions:</span>
        <button class="qa-btn green" onclick="openAddBot()">➕ Add Bot</button>
        <button class="qa-btn blue"  onclick="manualRefresh()">🔄 Refresh</button>
        <button class="qa-btn red"   onclick="restartBot()">⚡ Restart Bot</button>
      </div>
      <div class="grid" id="grid"></div>
      <div class="footer" id="footer"></div>
    </div>

    <!-- ═══ TAB: BOTS ═══ -->
    <div class="tab-content" id="tab-bots">
      <div class="section">
        <h2>🤖 Bump Bot List</h2>
        <div id="botList">Loading…</div>
        <div class="add-row">
          <input type="text" id="addBotId" placeholder="Bot ID to add (17–19 digits)">
          <button onclick="addBot()">➕ Add Bot</button>
        </div>
        <div id="botMsg" style="min-height:20px;font-size:.78rem;margin-top:8px"></div>
      </div>
    </div>

    <!-- ═══ TAB: SETTINGS ═══ -->
    <div class="tab-content" id="tab-settings">
      <div id="settingsMsg"></div>
      <div class="section">
        <h2>🔗 Discord Connection</h2>
        <div class="field">
          <label>User Token</label>
          <div class="wrap">
            <input type="password" id="USER_TOKEN" value="" placeholder="Paste your Discord user token" autocomplete="off">
            <button class="show-btn" onclick="toggleToken()">Show</button>
          </div>
          <div class="hint">Your Discord account token. Never share this with anyone.</div>
        </div>
        <div class="field">
          <label>Bump Channel ID</label>
          <input type="text" id="BUMP_CHANNEL_ID" value="" placeholder="e.g. 123456789012345678">
          <div class="hint">The channel where all bump bots are present.</div>
        </div>
      </div>
      <div class="section">
        <h2>⏱ Timing</h2>
        <div class="row3">
          <div class="field">
            <label>Delay Between Bumps (s)</label>
            <input type="number" id="BETWEEN_BUMPS_DELAY_S" min="3" max="60">
            <div class="hint">Pause between each bot.</div>
          </div>
          <div class="field">
            <label>Round Cooldown (min)</label>
            <input type="number" id="ROUND_COOLDOWN_MIN" min="30" max="1440">
            <div class="hint">Wait after all bots bumped.</div>
          </div>
          <div class="field">
            <label>Grace Buffer (s)</label>
            <input type="number" id="COOLDOWN_GRACE_S" min="0" max="120">
            <div class="hint">Extra cooldown buffer.</div>
          </div>
        </div>
        <div class="field">
          <div class="check-row">
            <input type="checkbox" id="DEBUG">
            <label for="DEBUG" style="margin:0;cursor:pointer">Enable verbose debug logging</label>
          </div>
        </div>
      </div>
      <button class="save-btn" onclick="saveSettings()">💾 Save Settings</button>
      <button class="save-btn" style="background:var(--blue-bg);color:var(--blue);border-color:var(--blue);margin-left:10px" onclick="restartBot()">🔄 Restart Bot</button>
    </div>
  </div>
</div>

<!-- Add Bot Modal -->
<div class="modal-backdrop" id="addModal">
  <div class="modal">
    <h3>➕ Add Bump Bot</h3>
    <label style="font-size:.78rem;color:var(--muted);display:block;margin-bottom:5px">Bot ID (Discord snowflake)</label>
    <input type="text" id="newBotId" placeholder="e.g. 302050872383242240" autocomplete="off">
    <div id="addMsg" style="font-size:.78rem;min-height:18px;margin-bottom:8px;color:var(--red)"></div>
    <div class="modal-actions">
      <button class="confirm" onclick="submitAddBot()">Add Bot</button>
      <button class="cancel"  onclick="closeAddBot()">Cancel</button>
    </div>
  </div>
</div>

<div class="msg-toast" id="toast"></div>

<script>
// ── state ─────────────────────────────────────────────────────────────────────
let SESSION = localStorage.getItem('autobump_session') || '';
const TICK = 10000;
let rem = TICK, iv;

// ── auth ──────────────────────────────────────────────────────────────────────
function doLogin() {
  const user = document.getElementById('loginUser').value.trim();
  const pass = document.getElementById('loginPass').value;
  fetch('/api/login', {
    method: 'POST',
    headers: { 'Content-Type': 'application/json' },
    body: JSON.stringify({ username: user, password: pass }),
  }).then(r => r.json()).then(d => {
    if (d.ok) {
      SESSION = d.session;
      localStorage.setItem('autobump_session', SESSION);
      showApp();
    } else {
      document.getElementById('loginErr').textContent = d.error || 'Login failed';
    }
  }).catch(e => {
    document.getElementById('loginErr').textContent = 'Connection error';
  });
}
function doLogout() {
  SESSION = '';
  localStorage.removeItem('autobump_session');
  document.getElementById('mainApp').style.display = 'none';
  document.getElementById('loginScreen').style.display = '';
}
function showApp() {
  document.getElementById('loginScreen').style.display = 'none';
  document.getElementById('mainApp').style.display = '';
  refresh();
  loadDiscordInfo();
  loadSettings();
  loadBots();
}

// ── check session on load ─────────────────────────────────────────────────────
if (SESSION) {
  fetch('/api/settings?session=' + SESSION).then(r => {
    if (r.ok) showApp();
    else { SESSION = ''; localStorage.removeItem('autobump_session'); }
  }).catch(() => {});
}

document.getElementById('loginPass').addEventListener('keydown', e => { if (e.key === 'Enter') doLogin(); });
document.getElementById('loginUser').addEventListener('keydown', e => { if (e.key === 'Enter') document.getElementById('loginPass').focus(); });

// ── API helper (auto-injects session) ─────────────────────────────────────────
function api(url, opts = {}) {
  opts.headers = opts.headers || {};
  opts.headers['x-session'] = SESSION;
  return fetch(url, opts).then(r => {
    if (r.status === 401) { doLogout(); throw new Error('Session expired'); }
    return r.json();
  });
}

// ── tabs ──────────────────────────────────────────────────────────────────────
function switchTab(name) {
  document.querySelectorAll('.tab').forEach(t => t.classList.remove('active'));
  document.querySelectorAll('.tab-content').forEach(t => t.classList.remove('active'));
  event.target.classList.add('active');
  document.getElementById('tab-' + name).classList.add('active');
  if (name === 'bots') loadBots();
  if (name === 'settings') loadSettings();
}

// ── discord info ──────────────────────────────────────────────────────────────
function loadDiscordInfo() {
  api('/api/discord-info').then(d => {
    if (d.ok) {
      document.getElementById('discordInfo').textContent = 'Token: ' + d.token + ' | Channel: ' + d.channelId;
    }
  }).catch(() => {});
}

// ── progress bar ──────────────────────────────────────────────────────────────
function startBar() {
  clearInterval(iv);
  rem = TICK;
  iv = setInterval(() => {
    rem -= 100;
    document.getElementById('pfill').style.width = Math.max(0, rem / TICK * 100) + '%';
    if (rem <= 0) clearInterval(iv);
  }, 100);
}

// ── toast ─────────────────────────────────────────────────────────────────────
function toast(msg, ok) {
  const t = document.getElementById('toast');
  t.textContent = msg;
  t.className = 'msg-toast show ' + (ok ? 'ok' : 'err');
  setTimeout(() => t.className = 'msg-toast', 3000);
}

// ── format ────────────────────────────────────────────────────────────────────
function fmtMs(ms) {
  if (ms <= 0) return '0s';
  const h = Math.floor(ms / 3600000), m = Math.floor((ms % 3600000) / 60000), s = Math.floor((ms % 60000) / 1000);
  const p = [];
  if (h) p.push(h + 'h'); if (m) p.push(m + 'm'); if (s || !p.length) p.push(s + 's');
  return p.join(' ');
}

function stat(n, l, c) {
  return '<div class="stat"><div class="n" style="color:' + c + '">' + n + '</div><div class="l">' + l + '</div></div>';
}

// ── render status ─────────────────────────────────────────────────────────────
function render(d) {
  const svcs = d.services;
  const ready = svcs.filter(s => s.ready).length;
  const total = svcs.reduce((a, s) => a + s.totalBumps, 0);

  const dot = document.getElementById('sdot');
  const lbl = document.getElementById('slabel');
  dot.className = ready > 0 ? 'status-dot' : 'status-dot off';
  lbl.textContent = ready + ' ready, ' + (svcs.length - ready) + ' waiting';

  document.getElementById('stats').innerHTML =
    stat(ready, 'Ready', 'var(--green)') +
    stat(svcs.length - ready, 'Waiting', 'var(--orange)') +
    stat(svcs.length, 'Services', 'var(--blue)') +
    stat(total, 'Total Bumps', 'var(--muted)');

  document.getElementById('grid').innerHTML = svcs.map(s => {
    const cls = s.ready ? 'ready' : 'waiting';
    const dot2 = s.lastResult || 'null';
    const badge = s.ready ? '<span class="badge ready">🟢 READY</span>' : '<span class="badge waiting">⏳ WAITING</span>';
    const timer = s.ready ? '<div class="countdown ready-text">✅ Ready to bump</div>' : '<div class="countdown">' + fmtMs(s.msRemaining) + '</div>';
    const removeBtn = s.isExtra ? '<button onclick="removeBot(\\'' + s.botId + '\\')" style="background:none;border:none;color:var(--red);cursor:pointer;font-size:.75rem;padding:0">✕ Remove</button>' : '';
    return '<div class="card ' + cls + '"><div class="card-top"><div class="card-name">' + s.name + '<span class="card-id">' + s.botId + '</span></div>' + badge + '</div>' + timer + '<div class="card-foot"><span><span class="result-dot ' + dot2 + '"></span>' + (s.lastResult || 'no data') + '</span><span>' + s.totalBumps + ' bumps</span><span>' + s.lastAgo + '</span>' + removeBtn + '</div></div>';
  }).join('');

  document.getElementById('footer').textContent = 'Updated ' + new Date(d.updatedAt).toLocaleTimeString();
}

// ── refresh ───────────────────────────────────────────────────────────────────
async function refresh() {
  startBar();
  try {
    const r = await fetch('/api/status');
    const d = await r.json();
    if (d.ok) render(d);
  } catch (e) { console.warn('refresh failed', e.message); }
}
function manualRefresh() { rem = TICK; refresh(); }
setInterval(() => { if (SESSION) refresh(); }, TICK);

// ── add bot (modal) ───────────────────────────────────────────────────────────
function openAddBot() {
  document.getElementById('addModal').classList.add('open');
  document.getElementById('newBotId').focus();
}
function closeAddBot() {
  document.getElementById('addModal').classList.remove('open');
  document.getElementById('newBotId').value = '';
  document.getElementById('addMsg').textContent = '';
}
async function submitAddBot() {
  const id = document.getElementById('newBotId').value.trim();
  const msg = document.getElementById('addMsg');
  if (!id) { msg.textContent = 'Enter a bot ID.'; return; }
  msg.style.color = 'var(--muted)'; msg.textContent = 'Resolving…';
  try {
    const d = await api('/api/bots/add', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ botId: id }),
    });
    if (d.ok) { toast('✅ Added ' + d.bot.name, true); closeAddBot(); refresh(); loadBots(); }
    else { msg.style.color = 'var(--red)'; msg.textContent = d.error; }
  } catch (e) { msg.textContent = e.message; }
}

// ── remove bot ────────────────────────────────────────────────────────────────
async function removeBot(botId) {
  if (!confirm('Remove bot ' + botId + '?')) return;
  try {
    const d = await api('/api/bots/remove', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ botId }),
    });
    if (d.ok) { toast('Removed.', true); refresh(); loadBots(); }
    else toast(d.error, false);
  } catch (e) { toast(e.message, false); }
}

// ── add bot (inline in bots tab) ──────────────────────────────────────────────
async function addBot() {
  const id = document.getElementById('addBotId').value.trim();
  const msg = document.getElementById('botMsg');
  if (!id) { msg.style.color = 'var(--red)'; msg.textContent = 'Enter a bot ID first.'; return; }
  msg.style.color = 'var(--muted)'; msg.textContent = 'Resolving…';
  try {
    const d = await api('/api/bots/add', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ botId: id }),
    });
    if (d.ok) {
      msg.style.color = 'var(--green)'; msg.textContent = '✅ Added ' + d.bot.name;
      document.getElementById('addBotId').value = '';
      loadBots(); refresh();
    } else { msg.style.color = 'var(--red)'; msg.textContent = '❌ ' + d.error; }
  } catch (e) { msg.textContent = e.message; }
}

// ── bot list ──────────────────────────────────────────────────────────────────
async function loadBots() {
  try {
    const d = await api('/api/bots');
    if (!d.ok) return;
    const el = document.getElementById('botList');
    if (!d.bots.length) { el.innerHTML = '<span style="color:var(--dim);font-size:.82rem">No bots</span>'; return; }
    el.innerHTML = d.bots.map(b =>
      '<div class="bot-row"><div class="bot-info"><div class="bot-name">' + b.name + '</div><div class="bot-id">' + b.botId + '</div></div>' +
      (b.isExtra
        ? '<button class="remove-btn" onclick="removeBot(\\'' + b.botId + '\\')">Remove</button>'
        : '<span class="builtin-tag">built-in</span>') +
      '</div>'
    ).join('');
  } catch (e) {}
}

// ── restart bot ───────────────────────────────────────────────────────────────
async function restartBot() {
  try {
    const d = await api('/api/restart', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: '{}',
    });
    if (d.ok) toast('Bot is restarting…', true);
    else toast(d.error, false);
  } catch (e) { toast(e.message, false); }
}

// ── settings ──────────────────────────────────────────────────────────────────
async function loadSettings() {
  try {
    const d = await api('/api/settings?session=' + SESSION);
    if (!d.ok) return;
    const c = d.settings;
    document.getElementById('BUMP_CHANNEL_ID').value = c.BUMP_CHANNEL_ID || '';
    document.getElementById('BETWEEN_BUMPS_DELAY_S').value = c.BETWEEN_BUMPS_DELAY_S || 8;
    document.getElementById('ROUND_COOLDOWN_MIN').value = c.ROUND_COOLDOWN_MIN || 120;
    document.getElementById('COOLDOWN_GRACE_S').value = c.COOLDOWN_GRACE_S || 15;
    document.getElementById('DEBUG').checked = !!c.DEBUG;
  } catch (e) {}
}

async function saveSettings() {
  const body = {
    USER_TOKEN: document.getElementById('USER_TOKEN').value.trim() || undefined,
    BUMP_CHANNEL_ID: document.getElementById('BUMP_CHANNEL_ID').value.trim(),
    BETWEEN_BUMPS_DELAY_S: document.getElementById('BETWEEN_BUMPS_DELAY_S').value,
    ROUND_COOLDOWN_MIN: document.getElementById('ROUND_COOLDOWN_MIN').value,
    COOLDOWN_GRACE_S: document.getElementById('COOLDOWN_GRACE_S').value,
    DEBUG: document.getElementById('DEBUG').checked,
  };
  if (!body.USER_TOKEN) delete body.USER_TOKEN;
  try {
    const d = await api('/api/settings', {
      method: 'POST', headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
    });
    const el = document.getElementById('settingsMsg');
    if (d.ok) {
      el.innerHTML = '<div class="msg ok">✅ Settings saved — changes take effect next round.</div>';
      loadDiscordInfo();
    } else {
      el.innerHTML = '<div class="msg err">❌ ' + (d.error || 'Save failed') + '</div>';
    }
    setTimeout(() => el.innerHTML = '', 4000);
  } catch (e) { toast(e.message, false); }
}

function toggleToken() {
  const i = document.getElementById('USER_TOKEN');
  const b = i.nextElementSibling;
  i.type = i.type === 'password' ? 'text' : 'password';
  b.textContent = i.type === 'password' ? 'Show' : 'Hide';
}

// ── keyboard ──────────────────────────────────────────────────────────────────
document.addEventListener('keydown', e => {
  if (e.key === 'Escape') closeAddBot();
  if (e.key === 'Enter' && document.getElementById('addModal').classList.contains('open')) submitAddBot();
});
</script>
</body>
</html>`;
}

// ── start ─────────────────────────────────────────────────────────────────────

function start(restartCallback) {
  if (restartCallback) registerRestartCallback(restartCallback);
  const port = parseInt(process.env.PORT || '3000', 10);
  app.listen(port, '0.0.0.0', () => {
    console.log('[Dashboard] http://0.0.0.0:' + port);
  });
}

module.exports = { app, start };
