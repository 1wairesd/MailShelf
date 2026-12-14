//! Master-key encryption for stored passwords — port of `electron/crypto.ts`.
//!
//! Wire format is identical to the Electron version so an existing database
//! keeps working: `base64(iv12):base64(authTag16):base64(ciphertext)` using
//! AES-256-GCM. Empty strings are stored as `''` (never encrypted).
//!
//! Key protection strategy:
//! - Windows: DPAPI (CryptProtectData) — same mechanism as Electron
//!   safeStorage, so `master.key` files created by the Electron version
//!   decrypt seamlessly.
//! - macOS: a random wrap key kept in the login keychain wraps the master key
//!   (best effort; Electron-created `master.key` blobs are NOT compatible).
//! - Linux / keychain unavailable: PBKDF2 derivation from machine identifiers,
//!   replicating the Electron fallback exactly (same salt.bin, same input,
//!   same iteration count) so fallback-protected data stays readable.
//!
//! Unlike the Electron version, a key that cannot be decrypted is NEVER
//! deleted or regenerated — the caller surfaces `CryptoInitResult::Unreadable`
//! and the user can recover from a backup without silent data loss.

#[cfg(target_os = "macos")]
mod mac_keychain;
#[cfg(windows)]
mod win_dpapi;

use std::fs;
use std::path::Path;

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use zeroize::Zeroizing;

use crate::error::{AppError, Result};

pub const KEY_FILE: &str = "master.key";
pub const SALT_FILE: &str = "salt.bin";

const IV_LENGTH: usize = 12; // 96-bit IV — optimal for GCM
const AUTH_TAG_LENGTH: usize = 16;
const KEY_LENGTH: usize = 32;
const PBKDF2_ITERATIONS: u32 = 200_000;

/// What the frontend needs from any crypto implementation.
pub trait CryptoProvider {
    /// Encrypt a plaintext. Empty strings return `None` (stored as `''`).
    fn encrypt(&self, plaintext: &str) -> Result<Option<String>>;
    /// Decrypt. `None` on any failure — never surfaces crypto internals.
    fn decrypt(&self, ciphertext: Option<&str>) -> Result<Option<String>>;
}

/// Outcome of [`init`], so callers can react to data-affecting events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CryptoInitResult {
    /// Existing key loaded successfully; stored data is readable.
    Loaded,
    /// No key existed; a fresh one was generated (first run).
    Created,
    /// OS keychain unavailable; key derived via PBKDF2 fallback.
    Fallback,
    /// A key file exists but could not be decrypted. It was NOT deleted or
    /// replaced — previously-encrypted passwords stay unreadable until the
    /// user restores a backup.
    Unreadable,
}

impl CryptoInitResult {
    pub fn as_str(self) -> &'static str {
        match self {
            CryptoInitResult::Loaded => "loaded",
            CryptoInitResult::Created => "created",
            CryptoInitResult::Fallback => "fallback",
            CryptoInitResult::Unreadable => "unreadable",
        }
    }
}

pub struct CryptoStore {
    key: Option<Zeroizing<Vec<u8>>>,
}

impl CryptoStore {
    /// Load, create or fall back to the master key. Never destroys an
    /// existing key file.
    pub fn init(user_data_dir: &Path) -> (Self, CryptoInitResult) {
        if let Err(err) = fs::create_dir_all(user_data_dir) {
            log::error!("Cannot create data directory: {err}");
            return (Self { key: None }, CryptoInitResult::Unreadable);
        }

        match protection_backend() {
            Some(backend) => {
                let key_path = user_data_dir.join(KEY_FILE);
                if key_path.exists() {
                    match read_protected_key(&key_path, backend) {
                        Ok(key) => return (Self { key: Some(key) }, CryptoInitResult::Loaded),
                        Err(err) => {
                            // Key exists but can't be decrypted. Keep the file
                            // untouched so a backup can recover it later.
                            log::warn!("master.key exists but could not be decrypted: {err}");
                            return (Self { key: None }, CryptoInitResult::Unreadable);
                        }
                    }
                }
                match create_protected_key(&key_path, backend) {
                    Ok(key) => (Self { key: Some(key) }, CryptoInitResult::Created),
                    Err(err) => {
                        log::error!("Cannot create master key: {err}");
                        (Self { key: None }, CryptoInitResult::Unreadable)
                    }
                }
            }
            None => {
                log::warn!(
                    "OS keychain is unavailable; passwords are protected with PBKDF2 \
                     derived from machine identifiers. This is weaker than keychain protection."
                );
                let key = derive_key_from_machine(user_data_dir);
                (Self { key: Some(key) }, CryptoInitResult::Fallback)
            }
        }
    }

    /// Test-only constructor: a store backed by a fixed key, so repository
    /// tests don't depend on OS keychain availability.
    #[cfg(test)]
    pub(crate) fn new_for_test(key: [u8; 32]) -> Self {
        Self {
            key: Some(Zeroizing::new(key.to_vec())),
        }
    }
}

impl CryptoProvider for CryptoStore {
    fn encrypt(&self, plaintext: &str) -> Result<Option<String>> {
        let key = self.key.as_ref().ok_or(AppError::CryptoNotReady)?;
        if plaintext.is_empty() {
            return Ok(None);
        }

        let iv = random_bytes(IV_LENGTH)?;
        let cipher = Aes256Gcm::new_from_slice(key.as_slice())
            .map_err(|_| AppError::Crypto("Invalid key length".into()))?;
        let sealed = cipher
            .encrypt(Nonce::from_slice(&iv), plaintext.as_bytes())
            .map_err(|_| AppError::Crypto("Encryption failed".into()))?;

        // aes-gcm's seal output is tag(16) || ciphertext.
        let (tag, ciphertext) = sealed.split_at(AUTH_TAG_LENGTH);
        Ok(Some(format!(
            "{}:{}:{}",
            BASE64.encode(&iv),
            BASE64.encode(tag),
            BASE64.encode(ciphertext),
        )))
    }

    fn decrypt(&self, ciphertext: Option<&str>) -> Result<Option<String>> {
        let key = self.key.as_ref().ok_or(AppError::CryptoNotReady)?;
        let ciphertext = match ciphertext {
            None | Some("") => return Ok(None),
            Some(s) => s,
        };

        let parts: Vec<&str> = ciphertext.split(':').collect();
        if parts.len() != 3 {
            // Legacy plaintext — return as-is for backward compatibility.
            return Ok(Some(ciphertext.to_string()));
        }

        let iv = match BASE64.decode(parts[0]) {
            Ok(v) if v.len() == IV_LENGTH => v,
            _ => return Ok(None),
        };
        let tag = match BASE64.decode(parts[1]) {
            Ok(v) if v.len() == AUTH_TAG_LENGTH => v,
            _ => return Ok(None),
        };
        let ciphertext_bytes = match BASE64.decode(parts[2]) {
            Ok(v) => v,
            Err(_) => return Ok(None),
        };

        let cipher = Aes256Gcm::new_from_slice(key.as_slice())
            .map_err(|_| AppError::Crypto("Invalid key length".into()))?;
        let mut sealed = tag;
        sealed.extend_from_slice(&ciphertext_bytes);

        match cipher.decrypt(Nonce::from_slice(&iv), sealed.as_slice()) {
            Ok(plaintext) => Ok(Some(String::from_utf8_lossy(&plaintext).into_owned())),
            // Don't log decryption errors — avoids oracle information leakage.
            Err(_) => Ok(None),
        }
    }
}

// ─── OS protection backends ───────────────────────────────────────────────────

enum Backend {
    #[cfg(windows)]
    Dpapi,
    #[cfg(target_os = "macos")]
    Keychain,
}

/// Which OS-level key protection (if any) this platform offers.
fn protection_backend() -> Option<Backend> {
    #[cfg(windows)]
    return Some(Backend::Dpapi);
    #[cfg(target_os = "macos")]
    {
        if mac_keychain::available() {
            Some(Backend::Keychain)
        } else {
            None
        }
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        None
    }
}

fn read_protected_key(path: &Path, backend: Backend) -> Result<Zeroizing<Vec<u8>>> {
    let blob = fs::read(path)?;
    let recovered = match backend {
        #[cfg(windows)]
        Backend::Dpapi => {
            // Electron stored the base64-encoded key inside the DPAPI blob.
            let protected = win_dpapi::unprotect(&blob)?;
            BASE64
                .decode(&protected)
                .map_err(|e| AppError::Crypto(format!("Stored key is not valid base64: {e}")))?
        }
        #[cfg(target_os = "macos")]
        Backend::Keychain => mac_keychain::unwrap(&blob)?,
    };
    if recovered.len() != KEY_LENGTH {
        return Err(AppError::Crypto("Invalid key length".into()));
    }
    Ok(Zeroizing::new(recovered))
}

fn create_protected_key(path: &Path, backend: Backend) -> Result<Zeroizing<Vec<u8>>> {
    let key = Zeroizing::new(random_bytes(KEY_LENGTH)?);

    let blob = match backend {
        #[cfg(windows)]
        Backend::Dpapi => win_dpapi::protect(BASE64.encode(key.as_slice()).as_bytes())?,
        #[cfg(target_os = "macos")]
        Backend::Keychain => mac_keychain::wrap(key.as_slice())?,
    };
    write_private_file(path, &blob)?;
    Ok(key)
}

fn write_private_file(path: &Path, data: &[u8]) -> std::io::Result<()> {
    fs::write(path, data)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

// ─── PBKDF2 fallback (replicates the Electron fallback exactly) ──────────────

fn derive_key_from_machine(user_data_dir: &Path) -> Zeroizing<Vec<u8>> {
    let salt_path = user_data_dir.join(SALT_FILE);
    let salt: Vec<u8> = match fs::read(&salt_path) {
        Ok(s) if s.len() >= KEY_LENGTH => s,
        _ => {
            let fresh = random_bytes(KEY_LENGTH).unwrap_or_default();
            if let Err(err) = write_private_file(&salt_path, &fresh) {
                log::error!("Cannot write salt file: {err}");
            }
            fresh
        }
    };

    // Identical construction to the Electron version:
    // pbkdf2("MailShelf:" + machineId, salt.bin, 200_000, 32, sha256)
    let machine_id = ["USERNAME", "COMPUTERNAME", "USER", "HOSTNAME"]
        .iter()
        .filter_map(|name| std::env::var(name).ok())
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>()
        .join("|");
    let machine_id = if machine_id.is_empty() {
        "default".to_string()
    } else {
        machine_id
    };
    let input = format!("MailShelf:{machine_id}");

    let mut out = Zeroizing::new(vec![0u8; KEY_LENGTH]);
    pbkdf2::pbkdf2_hmac::<sha2::Sha256>(input.as_bytes(), &salt, PBKDF2_ITERATIONS, &mut out);
    out
}

// ─── Utilities ────────────────────────────────────────────────────────────────

fn random_bytes(len: usize) -> Result<Vec<u8>> {
    let mut buf = vec![0u8; len];
    getrandom::getrandom(&mut buf)
        .map_err(|_| AppError::Crypto("System randomness unavailable".into()))?;
    Ok(buf)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Round-trip tests use a fixed key so they don't depend on OS keychain
    /// availability (DPAPI / login keychain / PBKDF2 fallback).
    fn store() -> CryptoStore {
        CryptoStore::new_for_test([7u8; 32])
    }

    #[test]
    fn recovers_a_simple_plaintext() {
        let s = store();
        let ct = s.encrypt("hunter2").unwrap().unwrap();
        assert_eq!(s.decrypt(Some(&ct)).unwrap().as_deref(), Some("hunter2"));
    }

    #[test]
    fn recovers_unicode_and_special_characters() {
        let s = store();
        let secret = "пароль🔐 with \"quotes\", commas, and\nnewlines";
        let ct = s.encrypt(secret).unwrap().unwrap();
        assert_eq!(s.decrypt(Some(&ct)).unwrap().as_deref(), Some(secret));
    }

    #[test]
    fn produces_documented_iv_tag_ciphertext_format() {
        let s = store();
        let ct = s.encrypt("abc").unwrap().unwrap();
        let parts: Vec<&str> = ct.split(':').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(BASE64.decode(parts[0]).unwrap().len(), IV_LENGTH);
        assert_eq!(BASE64.decode(parts[1]).unwrap().len(), AUTH_TAG_LENGTH);
    }

    #[test]
    fn uses_a_fresh_iv_each_call() {
        let s = store();
        let a = s.encrypt("same-input").unwrap().unwrap();
        let b = s.encrypt("same-input").unwrap().unwrap();
        assert_ne!(a, b);
        assert_eq!(s.decrypt(Some(&a)).unwrap(), s.decrypt(Some(&b)).unwrap());
    }

    #[test]
    fn empty_plaintext_encrypts_to_none() {
        let s = store();
        assert_eq!(s.encrypt("").unwrap(), None);
    }

    #[test]
    fn decrypting_none_or_empty_returns_none() {
        let s = store();
        assert_eq!(s.decrypt(None).unwrap(), None);
        assert_eq!(s.decrypt(Some("")).unwrap(), None);
    }

    #[test]
    fn legacy_plaintext_passes_through_unchanged() {
        let s = store();
        assert_eq!(
            s.decrypt(Some("legacy-plaintext-password"))
                .unwrap()
                .as_deref(),
            Some("legacy-plaintext-password")
        );
    }

    #[test]
    fn tampered_auth_tag_returns_none_not_error() {
        let s = store();
        let ct = s.encrypt("tamper-me").unwrap().unwrap();
        let mut parts: Vec<String> = ct.split(':').map(str::to_string).collect();
        parts[1] = BASE64.encode([0u8; AUTH_TAG_LENGTH]);
        assert_eq!(s.decrypt(Some(&parts.join(":"))).unwrap(), None);
    }

    #[test]
    fn wrong_length_iv_or_tag_returns_none() {
        let s = store();
        let short_iv = BASE64.encode([0u8; 4]); // not 12 bytes
        let short_tag = BASE64.encode([0u8; 4]); // not 16 bytes
        let data = BASE64.encode(b"x");
        assert_eq!(
            s.decrypt(Some(&format!("{short_iv}:{short_tag}:{data}")))
                .unwrap(),
            None
        );
    }

    #[test]
    fn wrong_key_cannot_decrypt() {
        let ct = CryptoStore::new_for_test([1u8; 32])
            .encrypt("secret")
            .unwrap()
            .unwrap();
        let other = CryptoStore::new_for_test([2u8; 32]);
        assert_eq!(other.decrypt(Some(&ct)).unwrap(), None);
    }

    #[test]
    fn store_without_key_reports_not_ready() {
        let empty = CryptoStore { key: None };
        assert!(empty.encrypt("x").is_err());
        assert!(empty.decrypt(Some("y")).is_err());
    }
}
