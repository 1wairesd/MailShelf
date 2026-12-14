//! Master-key encryption for stored passwords — port of `electron/crypto.ts`.
//!
//! Wire format is identical to the Electron version so an existing database
//! keeps working: `base64(iv12):base64(authTag16):base64(ciphertext)` using
//! AES-256-GCM. Empty strings are stored as `''` (never encrypted).
//!
//! Key protection strategy:
//! - Windows: DPAPI (CryptProtectData). NOTE: Electron 25+ does NOT use raw
//!   DPAPI for `safeStorage` — it wraps the master key in a Chromium os_crypt
//!   `v10` AES-GCM blob whose AES key lives, DPAPI-wrapped, in Chromium's
//!   `Local State`. `data_migration` translates that blob into this native
//!   DPAPI form at migration time (see `recover_chromium_master_key`), so
//!   Electron-created `master.key` files become readable here; the runtime
//!   itself only ever handles DPAPI blobs.
//! - macOS: a random wrap key kept in the login keychain wraps the master key
//!   (best effort; Electron-created `master.key` blobs are NOT compatible).
//! - Linux: the freedesktop Secret Service (GNOME Keyring / KWallet, via the
//!   `keyring` crate) wraps the master key the same way as the macOS keychain.
//! - No OS secret storage: existing random `master.key` files (0600) stay
//!   readable and legacy `salt.bin` data keeps its PBKDF2 migration shim, but a
//!   FRESH install is refused ([`CryptoInitResult::NoProtection`]) instead of
//!   silently downgrading to an unprotected key file. Only an explicit opt-in
//!   (`MAILSHELF_ALLOW_INSECURE_KEY=1`) creates the 0600 file, and it is
//!   logged as a security downgrade.
//!
//! Unlike the Electron version, a key that cannot be decrypted is NEVER
//! deleted or regenerated — the caller surfaces `CryptoInitResult::Unreadable`
//! and the user can recover from a backup without silent data loss.

#[cfg(target_os = "linux")]
mod linux_secret;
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

/// Result of decrypting a stored password.
///
/// Distinguishes "no password" ([`DecryptOutcome::Absent`]) from "a password
/// exists but could not be decrypted" ([`DecryptOutcome::Unreadable`]). The
/// distinction matters: treating a crypto failure as an empty value would let
/// a later save overwrite the stored ciphertext with `''` and destroy data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DecryptOutcome {
    /// No password is stored (NULL or empty).
    Absent,
    /// A password was recovered (decrypted, or legacy plaintext passed through).
    Value(String),
    /// A password is stored but could not be decrypted — corrupt record,
    /// tampered ciphertext, or a key that doesn't match. Distinct from `Absent`.
    Unreadable,
}

/// What the frontend needs from any crypto implementation.
pub trait CryptoProvider {
    /// Encrypt a plaintext. Empty strings return `None` (stored as `''`).
    fn encrypt(&self, plaintext: &str) -> Result<Option<String>>;
    /// Decrypt a stored value into a typed outcome. Never surfaces crypto
    /// internals; a failure yields [`DecryptOutcome::Unreadable`], not an error.
    fn decrypt(&self, ciphertext: Option<&str>) -> Result<DecryptOutcome>;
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
    /// No OS secret storage and no existing key: a fresh unprotected key was
    /// NOT created (that would be a silent security downgrade). The app runs,
    /// but password storage stays disabled until the user either makes a
    /// secret store available or explicitly opts into file-mode protection
    /// (`MAILSHELF_ALLOW_INSECURE_KEY=1`).
    NoProtection,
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
            CryptoInitResult::NoProtection => "no-protection",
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
                // No OS keychain (Linux, or macOS without a login keychain).
                let key_path = user_data_dir.join(KEY_FILE);
                let salt_path = user_data_dir.join(SALT_FILE);

                // (a) A random key file written by a previous keychain-less run.
                if key_path.exists() {
                    match read_random_key_file(&key_path) {
                        Ok(key) => return (Self { key: Some(key) }, CryptoInitResult::Loaded),
                        Err(err) => {
                            log::warn!("master.key exists but could not be read: {err}");
                            return (Self { key: None }, CryptoInitResult::Unreadable);
                        }
                    }
                }

                // (b) Legacy Electron data protected by the PBKDF2 fallback.
                //     Derive the existing key ONLY so previously-stored passwords
                //     stay readable — a controlled migration shim, never used to
                //     protect new data.
                if salt_path.exists() {
                    log::warn!(
                        "Legacy keychain-less data detected (salt.bin); deriving the existing \
                         key to decrypt stored passwords. This is weaker protection — consider \
                         re-entering passwords on a system with a keychain."
                    );
                    match derive_legacy_machine_key(user_data_dir) {
                        Ok(key) => return (Self { key: Some(key) }, CryptoInitResult::Fallback),
                        Err(err) => {
                            log::error!("Legacy key derivation failed: {err}");
                            return (Self { key: None }, CryptoInitResult::Unreadable);
                        }
                    }
                }

                // (c) Fresh install, no OS protection. Writing a bare random
                //     key file here would be a SILENT security downgrade — a
                //     0600 plaintext key is not equivalent to DPAPI/Keychain
                //     protection. Refuse unless the user explicitly opted in.
                if !insecure_key_opt_in(std::env::var("MAILSHELF_ALLOW_INSECURE_KEY").ok()) {
                    log::error!(
                        "No OS secret storage available; refusing to create an unprotected \
                         master key. Install a Secret Service provider (GNOME Keyring, KWallet), \
                         or set MAILSHELF_ALLOW_INSECURE_KEY=1 to accept file-mode (0600) \
                         protection explicitly."
                    );
                    return (Self { key: None }, CryptoInitResult::NoProtection);
                }
                log::warn!(
                    "Creating an UNPROTECTED master key file (0600) because the user opted in \
                     via MAILSHELF_ALLOW_INSECURE_KEY — any process of this user can read it."
                );
                match create_random_key_file(&key_path) {
                    Ok(key) => (Self { key: Some(key) }, CryptoInitResult::Created),
                    Err(err) => {
                        log::error!("Cannot create master key: {err}");
                        (Self { key: None }, CryptoInitResult::Unreadable)
                    }
                }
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

        // aes-gcm's seal output is ciphertext || tag(16). Electron/Node stores
        // base64(iv):base64(authTag):base64(ciphertext), so split the tag off the
        // END to stay byte-compatible with the Electron app.
        let (ciphertext, tag) = sealed.split_at(sealed.len() - AUTH_TAG_LENGTH);
        Ok(Some(format!(
            "{}:{}:{}",
            BASE64.encode(&iv),
            BASE64.encode(tag),
            BASE64.encode(ciphertext),
        )))
    }

    fn decrypt(&self, ciphertext: Option<&str>) -> Result<DecryptOutcome> {
        let key = self.key.as_ref().ok_or(AppError::CryptoNotReady)?;
        let ciphertext = match ciphertext {
            None | Some("") => return Ok(DecryptOutcome::Absent),
            Some(s) => s,
        };

        let parts: Vec<&str> = ciphertext.split(':').collect();
        if parts.len() != 3 {
            // Legacy plaintext — return as-is for backward compatibility.
            return Ok(DecryptOutcome::Value(ciphertext.to_string()));
        }

        let iv = match BASE64.decode(parts[0]) {
            Ok(v) if v.len() == IV_LENGTH => v,
            _ => return Ok(DecryptOutcome::Unreadable),
        };
        let tag = match BASE64.decode(parts[1]) {
            Ok(v) if v.len() == AUTH_TAG_LENGTH => v,
            _ => return Ok(DecryptOutcome::Unreadable),
        };
        let ciphertext_bytes = match BASE64.decode(parts[2]) {
            Ok(v) => v,
            Err(_) => return Ok(DecryptOutcome::Unreadable),
        };

        let cipher = Aes256Gcm::new_from_slice(key.as_slice())
            .map_err(|_| AppError::Crypto("Invalid key length".into()))?;
        // RustCrypto's open() wants ciphertext || tag; the stored field order is
        // iv:authTag:ciphertext, so append the tag AFTER the ciphertext. This is
        // what makes an Electron-produced ciphertext (Node's tag is its own
        // field, not appended) decrypt correctly here.
        let mut sealed = ciphertext_bytes;
        sealed.extend_from_slice(&tag);

        match cipher.decrypt(Nonce::from_slice(&iv), sealed.as_slice()) {
            Ok(plaintext) => Ok(DecryptOutcome::Value(
                String::from_utf8_lossy(&plaintext).into_owned(),
            )),
            // Don't log decryption errors — avoids oracle information leakage.
            Err(_) => Ok(DecryptOutcome::Unreadable),
        }
    }
}

// ─── OS protection backends ───────────────────────────────────────────────────

enum Backend {
    #[cfg(windows)]
    Dpapi,
    #[cfg(target_os = "macos")]
    Keychain,
    #[cfg(target_os = "linux")]
    SecretService,
}

/// True only when the environment value is the exact opt-in `"1"`. Pure so it
/// can be unit-tested on every platform (the Linux init path itself only
/// compiles/runs where no OS backend exists).
fn insecure_key_opt_in(env_val: Option<String>) -> bool {
    env_val.as_deref() == Some("1")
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
    #[cfg(target_os = "linux")]
    {
        if linux_secret::available() {
            Some(Backend::SecretService)
        } else {
            None
        }
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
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
        #[cfg(target_os = "linux")]
        Backend::SecretService => linux_secret::unwrap(&blob)?,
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
        #[cfg(target_os = "linux")]
        Backend::SecretService => linux_secret::wrap(key.as_slice())?,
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

// ─── Electron safeStorage (Chromium os_crypt) import — Windows only ───────────
//
// The module header claims Windows DPAPI matches Electron safeStorage. That is
// only true for OLD Electron releases. Electron 25+ (Chromium 111+) switched
// `safeStorage` to Chromium's os_crypt: on Windows a blob is
//   "v10" || nonce(12) || AES-256-GCM(plaintext) || tag(16)
// where the AES-256 key is itself stored in Chromium's `Local State` as
//   os_crypt.encrypted_key = base64( "DPAPI" || CryptProtectData(aes_key) )
// and the Electron implementation encrypted the master key as
//   safeStorage.encryptString(masterKey.toString('base64'))
// so the GCM plaintext is base64(master_key), NOT the raw key bytes.
//
// The functions below recover that 32-byte master key so migration can
// re-protect it as a native DPAPI blob (see `data_migration`). This is the
// only place that understands Electron's on-disk crypto wrapper.

/// True when a `master.key` blob is a Chromium os_crypt `v10` wrapper rather
/// than a raw DPAPI blob (the case old Electron and Tauri itself produce).
#[cfg(windows)]
pub(crate) fn is_chromium_master_key(blob: &[u8]) -> bool {
    blob.starts_with(b"v10")
}

/// Recover the 32-byte master key from an Electron `v10` `master.key` plus the
/// Chromium `Local State` JSON that wraps the AES key with DPAPI. Pure
/// transformation — reads nothing from disk, so it is unit-testable.
#[cfg(windows)]
pub(crate) fn recover_chromium_master_key(
    blob: &[u8],
    local_state: &[u8],
) -> Result<Zeroizing<Vec<u8>>> {
    const DPAPI_MAGIC: &[u8] = b"DPAPI";
    const V10_PREFIX: usize = 3;

    let json: serde_json::Value = serde_json::from_slice(local_state)
        .map_err(|e| AppError::Crypto(format!("Local State is not valid JSON: {e}")))?;
    let enc_key_b64 = json
        .get("os_crypt")
        .and_then(|o| o.get("encrypted_key"))
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Crypto("Local State has no os_crypt.encrypted_key".into()))?;
    let enc_key = BASE64
        .decode(enc_key_b64)
        .map_err(|e| AppError::Crypto(format!("os_crypt.encrypted_key is not base64: {e}")))?;
    if enc_key.len() < DPAPI_MAGIC.len() || &enc_key[..DPAPI_MAGIC.len()] != DPAPI_MAGIC {
        return Err(AppError::Crypto(
            "os_crypt.encrypted_key lacks the DPAPI prefix".into(),
        ));
    }
    let aes_key = win_dpapi::unprotect(&enc_key[DPAPI_MAGIC.len()..])?;
    if aes_key.len() != KEY_LENGTH {
        return Err(AppError::Crypto("os_crypt AES key is not 32 bytes".into()));
    }

    if !blob.starts_with(b"v10") || blob.len() < V10_PREFIX + IV_LENGTH + AUTH_TAG_LENGTH {
        return Err(AppError::Crypto(
            "master.key is not a complete v10 blob".into(),
        ));
    }
    let nonce = &blob[V10_PREFIX..V10_PREFIX + IV_LENGTH];
    let sealed = &blob[V10_PREFIX + IV_LENGTH..]; // ciphertext || tag
    let cipher = Aes256Gcm::new_from_slice(&aes_key)
        .map_err(|_| AppError::Crypto("invalid os_crypt AES key length".into()))?;
    let inner = cipher
        .decrypt(Nonce::from_slice(nonce), sealed)
        .map_err(|_| AppError::Crypto("os_crypt v10 decryption failed".into()))?;

    let key = BASE64
        .decode(&inner)
        .map_err(|e| AppError::Crypto(format!("unwrapped master key is not base64: {e}")))?;
    if key.len() != KEY_LENGTH {
        return Err(AppError::Crypto(
            "unwrapped master key is not 32 bytes".into(),
        ));
    }
    Ok(Zeroizing::new(key))
}

/// Re-protect a recovered master key as a native DPAPI blob — byte-identical to
/// what [`create_protected_key`] writes for a fresh key, so the normal runtime
/// loader reads a migrated Electron key through the standard Windows path.
#[cfg(windows)]
pub(crate) fn write_dpapi_protected_key(path: &Path, key: &[u8]) -> Result<()> {
    let blob = win_dpapi::protect(BASE64.encode(key).as_bytes())?;
    write_private_file(path, &blob)?;
    Ok(())
}

// ─── Keychain-less key storage (random key file) ────────────────────────────────
//
// When no OS keychain is available and there is no legacy data, the master key
// is a random 32-byte value written to `master.key` and protected by filesystem
// permissions (0o600 on unix). It is deliberately NOT derived from public
// machine identifiers — that construction is reproducible by anyone who knows
// the username and provides no real secrecy.

/// Read a random master key written by a previous keychain-less run.
fn read_random_key_file(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let raw = fs::read(path)?;
    if raw.len() != KEY_LENGTH {
        return Err(AppError::Crypto("Invalid key length".into()));
    }
    Ok(Zeroizing::new(raw))
}

/// Create a random master key protected by file permissions (0o600 on unix).
fn create_random_key_file(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let key = Zeroizing::new(random_bytes(KEY_LENGTH)?);
    write_private_file(path, key.as_slice())?;
    Ok(key)
}

// ─── Legacy PBKDF2 derivation (migration shim ONLY) ─────────────────────────
//
// Replicates the old Electron fallback exactly so data created by it stays
// readable. This is used exclusively to decrypt existing `salt.bin`-protected
// records during migration — never to protect new data.

fn derive_legacy_machine_key(user_data_dir: &Path) -> Result<Zeroizing<Vec<u8>>> {
    let salt_path = user_data_dir.join(SALT_FILE);
    let salt =
        fs::read(&salt_path).map_err(|e| AppError::Crypto(format!("Cannot read salt.bin: {e}")))?;
    if salt.len() < KEY_LENGTH {
        return Err(AppError::Crypto(
            "salt.bin is too short to derive a key".into(),
        ));
    }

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
    Ok(out)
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
        assert_eq!(
            s.decrypt(Some(&ct)).unwrap(),
            DecryptOutcome::Value("hunter2".to_string())
        );
    }

    #[test]
    fn recovers_unicode_and_special_characters() {
        let s = store();
        let secret = "пароль🔐 with \"quotes\", commas, and\nnewlines";
        let ct = s.encrypt(secret).unwrap().unwrap();
        assert_eq!(
            s.decrypt(Some(&ct)).unwrap(),
            DecryptOutcome::Value(secret.to_string())
        );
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
    fn decrypting_none_or_empty_is_absent() {
        let s = store();
        assert_eq!(s.decrypt(None).unwrap(), DecryptOutcome::Absent);
        assert_eq!(s.decrypt(Some("")).unwrap(), DecryptOutcome::Absent);
    }

    #[test]
    fn legacy_plaintext_passes_through_unchanged() {
        let s = store();
        assert_eq!(
            s.decrypt(Some("legacy-plaintext-password")).unwrap(),
            DecryptOutcome::Value("legacy-plaintext-password".to_string())
        );
    }

    #[test]
    fn tampered_auth_tag_is_unreadable_not_absent() {
        let s = store();
        let ct = s.encrypt("tamper-me").unwrap().unwrap();
        let mut parts: Vec<String> = ct.split(':').map(str::to_string).collect();
        parts[1] = BASE64.encode([0u8; AUTH_TAG_LENGTH]);
        assert_eq!(
            s.decrypt(Some(&parts.join(":"))).unwrap(),
            DecryptOutcome::Unreadable
        );
    }

    #[test]
    fn wrong_length_iv_or_tag_is_unreadable() {
        let s = store();
        let short_iv = BASE64.encode([0u8; 4]); // not 12 bytes
        let short_tag = BASE64.encode([0u8; 4]); // not 16 bytes
        let data = BASE64.encode(b"x");
        assert_eq!(
            s.decrypt(Some(&format!("{short_iv}:{short_tag}:{data}")))
                .unwrap(),
            DecryptOutcome::Unreadable
        );
    }

    #[test]
    fn wrong_key_is_unreadable_not_absent() {
        let ct = CryptoStore::new_for_test([1u8; 32])
            .encrypt("secret")
            .unwrap()
            .unwrap();
        let other = CryptoStore::new_for_test([2u8; 32]);
        // A stored password that fails to decrypt must be reported as
        // Unreadable, never confused with Absent (which would allow a later
        // save to overwrite the ciphertext with an empty value).
        assert_eq!(
            other.decrypt(Some(&ct)).unwrap(),
            DecryptOutcome::Unreadable
        );
    }

    #[test]
    fn absent_and_unreadable_are_distinct() {
        let s = store();
        let ct = s.encrypt("real").unwrap().unwrap();
        let other = CryptoStore::new_for_test([3u8; 32]);
        assert_ne!(
            other.decrypt(Some(&ct)).unwrap(),
            other.decrypt(None).unwrap()
        );
    }

    #[test]
    fn store_without_key_reports_not_ready() {
        let empty = CryptoStore { key: None };
        assert!(empty.encrypt("x").is_err());
        assert!(empty.decrypt(Some("y")).is_err());
    }

    #[test]
    fn random_key_file_round_trips() {
        let dir = std::env::temp_dir().join(format!(
            "mailshelf-crypto-roundtrip-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let key_path = dir.join(KEY_FILE);

        let key = create_random_key_file(&key_path).unwrap();
        assert_eq!(key.len(), KEY_LENGTH);
        assert!(key_path.exists());

        // A second store reading the same file recovers the identical key.
        let reloaded = read_random_key_file(&key_path).unwrap();
        assert_eq!(*reloaded, *key);

        // A corrupt / wrong-length file is rejected, not silently accepted.
        fs::write(&key_path, b"too-short").unwrap();
        assert!(read_random_key_file(&key_path).is_err());

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn insecure_key_opt_in_requires_exact_one() {
        assert!(insecure_key_opt_in(Some("1".into())));
        assert!(!insecure_key_opt_in(Some("0".into())));
        assert!(!insecure_key_opt_in(Some("true".into())));
        assert!(!insecure_key_opt_in(Some(String::new())));
        assert!(!insecure_key_opt_in(None));
    }

    #[test]
    fn init_result_status_strings_are_stable() {
        // `app_get_crypto_status` exposes these to the frontend; keep them fixed.
        assert_eq!(CryptoInitResult::Loaded.as_str(), "loaded");
        assert_eq!(CryptoInitResult::Created.as_str(), "created");
        assert_eq!(CryptoInitResult::Fallback.as_str(), "fallback");
        assert_eq!(CryptoInitResult::NoProtection.as_str(), "no-protection");
        assert_eq!(CryptoInitResult::Unreadable.as_str(), "unreadable");
    }
}
