//! OS keyring integration for persistent Discord token storage.
//!
//! Wraps Windows Credential Manager / macOS Keychain / Secret Service via the
//! `keyring` crate. Tokens are stored under a fixed service + account key.
//! All calls are synchronous OS APIs — keep off the async hot path.
//!
//! Error modes:
//!   - keyring unavailable (headless / no secret-service daemon) → returns Err, caller logs and falls back to in-memory token
//!   - no stored token                                            → load returns None

const KEYRING_SERVICE: &str = "discord-autobump";
const KEYRING_ACCOUNT: &str = "user_token";

/// Persist a Discord user token to the OS credential store.
pub fn save_to_keyring(token: &str) -> Result<(), String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|e| format!("keyring entry create: {e}"))?
        .set_password(token)
        .map_err(|e| format!("keyring write: {e}"))
}

/// Load the stored Discord token. Returns None when no entry exists.
pub fn load_from_keyring() -> Option<String> {
    let entry = keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT).ok()?;
    entry.get_password().ok()
}

/// Delete the stored token from the OS credential store.
pub fn clear_keyring() -> Result<(), String> {
    keyring::Entry::new(KEYRING_SERVICE, KEYRING_ACCOUNT)
        .map_err(|e| format!("keyring entry create: {e}"))?
        .delete_credential()
        .map_err(|e| format!("keyring delete: {e}"))
}
