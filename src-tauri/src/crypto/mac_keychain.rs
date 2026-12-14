//! macOS login-keychain integration (best effort).
//!
//! A random 32-byte wrap key is stored as a generic password item and used
//! with AES-256-GCM to wrap/unwrap `master.key` on disk. This is NOT
//! compatible with Electron's safeStorage blobs — macOS users migrating from
//! the Electron version may need to re-enter passwords (documented
//! limitation in docs/migration.md). If the keychain is unavailable, the
//! caller falls back to PBKDF2 derivation, matching Electron's fallback.

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use security_framework::passwords::{get_generic_password, set_generic_password};

use crate::error::{AppError, Result};

const WRAP_SERVICE: &str = "MailShelf";
const WRAP_ACCOUNT: &str = "master-key-wrap";
const IV_LENGTH: usize = 12;
const AUTH_TAG_LENGTH: usize = 16;
const WRAP_KEY_LENGTH: usize = 32;

/// True when the login keychain can be read/written without prompting.
pub fn available() -> bool {
    match load_or_create_wrap_key() {
        Ok(_) => true,
        Err(_) => false,
    }
}

/// Wrap master key bytes: iv(12) || tag(16) || ciphertext.
pub fn wrap(data: &[u8]) -> Result<Vec<u8>> {
    let wrap_key = load_or_create_wrap_key()?;
    let mut iv = vec![0u8; IV_LENGTH];
    getrandom::getrandom(&mut iv)
        .map_err(|_| AppError::Crypto("System randomness unavailable".into()))?;

    let cipher = Aes256Gcm::new_from_slice(&wrap_key)
        .map_err(|_| AppError::Crypto("Invalid wrap key".into()))?;
    let sealed = cipher
        .encrypt(Nonce::from_slice(&iv), data)
        .map_err(|_| AppError::Crypto("Keychain wrap failed".into()))?;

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
        .map_err(|_| AppError::Crypto("Keychain unwrap failed".into()))
}

fn load_or_create_wrap_key() -> Result<Vec<u8>> {
    if let Some(existing) = get_generic_password(WRAP_SERVICE, WRAP_ACCOUNT)
        .map_err(|e| AppError::Crypto(format!("Keychain access failed: {e}")))?
    {
        if existing.len() == WRAP_KEY_LENGTH {
            return Ok(existing);
        }
        // Wrong-length item — treat the keychain as unusable rather than
        // silently replacing it.
        return Err(AppError::Crypto(
            "Keychain item has unexpected length".into(),
        ));
    }

    let mut key = vec![0u8; WRAP_KEY_LENGTH];
    getrandom::getrandom(&mut key)
        .map_err(|_| AppError::Crypto("System randomness unavailable".into()))?;
    set_generic_password(WRAP_SERVICE, WRAP_ACCOUNT, &key)
        .map_err(|e| AppError::Crypto(format!("Cannot store keychain item: {e}")))?;
    Ok(key)
}
