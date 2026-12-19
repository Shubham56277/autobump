'use strict';

/**
 * settings.js
 *
 * Runtime-writable settings store.  Values are persisted in data/settings.json
 * so the admin dashboard can update them without a process restart.
 *
 * Priority:
 *   1. data/settings.json  (written by the dashboard)
 *   2. .env / environment variables  (fallback on first run)
 *
 * The bot reads settings on each round start so a save takes effect at the
 * beginning of the next round without needing a restart.
 */

const fs   = require('fs');
const path = require('path');

const FILE = path.join(__dirname, '..', 'data', 'settings.json');

// ── defaults (populated from env on first run) ────────────────────────────────

function envDefaults() {
  return {
    USER_TOKEN:            process.env.USER_TOKEN            || '',
    BUMP_CHANNEL_ID:       process.env.BUMP_CHANNEL_ID       || '',
    BETWEEN_BUMPS_DELAY_S: parseInt(process.env.BETWEEN_BUMPS_DELAY_S || '8', 10),
    ROUND_COOLDOWN_MIN:    parseInt(process.env.ROUND_COOLDOWN_MIN    || '120', 10),
    COOLDOWN_GRACE_S:      parseInt(process.env.COOLDOWN_GRACE_S      || '15', 10),
    ADMIN_PASSWORD:        process.env.ADMIN_PASSWORD         || 'Shubham@233',
    DEBUG:                 process.env.DEBUG === 'true',
  };
}

// ── ensure data dir ───────────────────────────────────────────────────────────

function ensureDir() {
  const dir = path.dirname(FILE);
  if (!fs.existsSync(dir)) fs.mkdirSync(dir, { recursive: true });
}

// ── public API ────────────────────────────────────────────────────────────────

function load() {
  ensureDir();
  if (!fs.existsSync(FILE)) {
    // First run — seed from env
    const defaults = envDefaults();
    fs.writeFileSync(FILE, JSON.stringify(defaults, null, 2));
    return defaults;
  }
  try {
    return JSON.parse(fs.readFileSync(FILE, 'utf8'));
  } catch {
    console.warn('[Settings] Corrupt settings.json — resetting to env defaults');
    const defaults = envDefaults();
    fs.writeFileSync(FILE, JSON.stringify(defaults, null, 2));
    return defaults;
  }
}

function save(data) {
  ensureDir();
  const current = load();
  const merged  = Object.assign({}, current, data);
  fs.writeFileSync(FILE, JSON.stringify(merged, null, 2));
  return merged;
}

/** Convenience: get a single value from the live settings */
function get(key) {
  return load()[key];
}

module.exports = { load, save, get };
