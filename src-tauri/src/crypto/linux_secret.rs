//! Linux freedesktop.org Secret Service integration.
//!
//! Mirrors the macOS strategy: a random 32-byte wrap key lives in the system
//! secret store (GNOME Keyring / KWallet via the Secret Service D-Bus API,
//! accessed through the `keyring` crate's zbus backend) and wraps the
//! `master.key` file with AES-256-GCM. The file on disk never contains the
//! bare master key.
//!
//! Platform caveat (docs/migration.md §13): this path compiles for Linux and
//! is built by CI, but has NOT been exercised on a live Linux desktop with a
//! running Secret Service provider yet. When no provider is reachable,
//! `available()` returns false and the caller must NOT silently fall back to
//! an unprotected key file — a fresh install is explicitly refused instead
//! (`CryptoInitResult::NoProtection`).

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use keyring::Entry;

use crate::error::{AppError, Result};

const WRAP_SERVICE: &str = "MailShelf";
const WRAP_ACCOUNT: &str = "master-key-wrap";
const IV_LENGTH: usize = 12;
const AUTH_TAG_LENGTH: usize = 16;
const WRAP_KEY_LENGTH: usize = 32;

/// True when the Secret Service store initialised and the wrap item can be
/// read or created without error.
pub fn available() -> bool {
    load_or_create_wrap_key().is_ok()
}

/// Wrap master key bytes: iv(12) || tag(16) || ciphertext (same layout as the
/// macOS keychain wrapper).
pub fn wrap(data: &[u8]) -> Result<Vec<u8>> {
    let wrap_key = load_or_create_wrap_key()?;
    let mut iv = vec![0u8; IV_LENGTH];
    getrandom::getrandom(&mut iv)
        .map_err(|_| AppError::Crypto("System randomness unavailable".into()))?;

    let cipher = Aes256Gcm::new_from_slice(&wrap_key)
        .map_err(|_| AppError::Crypto("Invalid wrap key".into()))?;
    let sealed = cipher
        .encrypt(Nonce::from_slice(&iv), data)
        .map_err(|_| AppError::Crypto("Secret Service wrap failed".into()))?;

    let mut out = Vec::with_capacity(IV_LENGTH + sealed.len());
    out.extend_from_slice(&iv);
    out.extend_from_slice(&sealed);
    Ok(out)
}

pub fn unwrap(data: &[u8]) -> Result<Vec<u8>> {
    if data.len() < IV_LENGTH + AUTH_TAG_LENGTH {
        return Err(AppError::Crypto("Corrupted wrapped key".into()));
    }
    let wrap_key = load_or_create_wrap_key()?;
    let (iv, sealed) = data.split_at(IV_LENGTH);

    let cipher = Aes256Gcm::new_from_slice(&wrap_key)
        .map_err(|_| AppError::Crypto("Invalid wrap key".into()))?;
    cipher
        .decrypt(Nonce::from_slice(iv), sealed)
        .map_err(|_| AppError::Crypto("Secret Service unwrap failed".into()))
}

/// Fetch the wrap key from the Secret Service, creating it once on first use.
/// An existing item of the wrong length is treated as a hard error — it is
/// never silently replaced, matching the macOS module's rule.
fn load_or_create_wrap_key() -> Result<Vec<u8>> {
    // store_status() reports the one-time initialisation result of the
    // platform store (NoStorageFound / locked collection / unsupported
    // platform all surface here as Err). The `?` is the real side effect: it
    // propagates any initialisation failure; the resolved status value is unused.
    Entry::store_status()
        .as_ref()
        .map_err(|e| AppError::Crypto(format!("Secret Service unavailable: {e}")))?;

    let entry = Entry::new(WRAP_SERVICE, WRAP_ACCOUNT)
        .map_err(|e| AppError::Crypto(format!("Secret Service entry failed: {e}")))?;

    match entry.get_secret() {
        Ok(key) if key.len() == WRAP_KEY_LENGTH => Ok(key),
        Ok(_) => Err(AppError::Crypto(
            "Secret Service item has unexpected length".into(),
        )),
        // No item yet (or it cannot be read) — create it only when absent.
        Err(keyring::Error::NoEntry) => {
            let mut key = vec![0u8; WRAP_KEY_LENGTH];
            getrandom::getrandom(&mut key)
                .map_err(|_| AppError::Crypto("System randomness unavailable".into()))?;
            entry
                .set_secret(&key)
                .map_err(|e| AppError::Crypto(format!("Cannot store Secret Service item: {e}")))?;
            Ok(key)
        }
        Err(e) => Err(AppError::Crypto(format!("Secret Service read failed: {e}"))),
    }
}
