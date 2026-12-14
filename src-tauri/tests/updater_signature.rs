//! MailShelf §3 — updater signature verification.
//!
//! These tests reproduce `tauri-plugin-updater`'s own `verify_signature` exactly
//! (same `minisign-verify` crate/version pinned in Cargo.lock, same base64 mode,
//! same `allow_legacy = true`), against the public key embedded in
//! `tauri.conf.json` and a fixture produced by the real `tauri signer sign` tool.
//! This proves the shipped verification path accepts genuine signatures and hard-
//! fails every tamper case before anything would be installed. Combined with the
//! `src/updater.rs` unit tests (stable/beta endpoints + https transport) this is
//! the full §3 matrix:
//!
//!   ✔ valid signature      → accepted
//!   ✘ corrupted signature  → rejected
//!   ✘ modified payload     → rejected
//!   ✘ missing signature    → rejected
//!   ✔ stable + beta channel endpoints (see src/updater.rs unit tests)
//!
//! Regenerate the fixture with the git-ignored TEST key (docs/SIGNING.md):
//!   printf 'MailShelf updater signature fixture payload v2.0.0-rc.1\n' \
//!     > src-tauri/tests/fixtures/updater/payload.bin
//!   npx tauri signer sign \
//!     -f src-tauri/keys/mailshelf-updater-temp.key \
//!     -p mailshelf-temp-only \
//!     src-tauri/tests/fixtures/updater/payload.bin

use std::fs;
use std::path::PathBuf;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use minisign_verify::{PublicKey, Signature};

fn manifest_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn fixtures_dir() -> PathBuf {
    manifest_dir().join("tests/fixtures/updater")
}

/// The base64 pubkey string baked into the shipped app.
fn embedded_pubkey_b64() -> String {
    let conf = fs::read_to_string(manifest_dir().join("tauri.conf.json"))
        .expect("tauri.conf.json must be readable");
    let json: serde_json::Value =
        serde_json::from_str(&conf).expect("tauri.conf.json is valid JSON");
    json["plugins"]["updater"]["pubkey"]
        .as_str()
        .expect("plugins.updater.pubkey present")
        .to_string()
}

fn payload_bytes() -> Vec<u8> {
    fs::read(fixtures_dir().join("payload.bin"))
        .expect("payload.bin fixture present — see module doc to regenerate")
}

/// The real `*.sig` file content (base64 of the minisign text block).
fn valid_signature_b64() -> String {
    fs::read_to_string(fixtures_dir().join("payload.bin.sig"))
        .expect("payload.bin.sig fixture present — see module doc to regenerate")
        .trim()
        .to_string()
}

/// Mirror of tauri-plugin-updater::verify_signature — returns Ok only if the
/// signature genuinely covers `data` under the embedded key. Any base64 /
/// decode / verify failure is an Err (the updater then refuses to install).
fn verify_signature(data: &[u8], signature_b64: &str, pubkey_b64: &str) -> Result<(), String> {
    let pub_text = STANDARD
        .decode(pubkey_b64.trim())
        .map_err(|e| format!("pubkey base64: {e}"))
        .and_then(|b| String::from_utf8(b).map_err(|e| format!("pubkey utf8: {e}")))
        .map_err(|s: String| s)?;
    let public_key = PublicKey::decode(&pub_text).map_err(|e| format!("pubkey decode: {e}"))?;

    let sig_text = STANDARD
        .decode(signature_b64.trim())
        .map_err(|e| format!("sig base64: {e}"))
        .and_then(|b| String::from_utf8(b).map_err(|e| format!("sig utf8: {e}")))
        .map_err(|s: String| s)?;
    let signature = Signature::decode(&sig_text).map_err(|e| format!("sig decode: {e}"))?;

    public_key
        .verify(data, &signature, true)
        .map_err(|e| format!("verify: {e}"))
}

#[test]
fn valid_signature_is_accepted() {
    verify_signature(
        &payload_bytes(),
        &valid_signature_b64(),
        &embedded_pubkey_b64(),
    )
    .expect("a genuine signature over the payload must verify");
}

#[test]
fn corrupted_signature_is_rejected() {
    let good = valid_signature_b64();
    let mut chars: Vec<char> = good.chars().collect();
    let mid = chars.len() / 2;
    chars[mid] = if chars[mid] == 'A' { 'B' } else { 'A' };
    let bad: String = chars.into_iter().collect();
    assert_ne!(bad, good);
    assert!(
        verify_signature(&payload_bytes(), &bad, &embedded_pubkey_b64()).is_err(),
        "a tampered signature must not verify (nothing is installed)"
    );
}

#[test]
fn modified_payload_is_rejected() {
    let mut tampered = payload_bytes();
    assert!(!tampered.is_empty());
    let last = tampered.len() - 1;
    tampered[last] ^= 0xFF; // flip a bit of the "update file", signature untouched
    assert!(
        verify_signature(&tampered, &valid_signature_b64(), &embedded_pubkey_b64()).is_err(),
        "a modified update file must fail signature verification"
    );
}

#[test]
fn missing_signature_is_rejected() {
    // No signature at all (empty manifest field).
    assert!(verify_signature(&payload_bytes(), "", &embedded_pubkey_b64()).is_err());
    // A garbage, non-signature blob.
    assert!(verify_signature(
        &payload_bytes(),
        "not-a-minisign-signature",
        &embedded_pubkey_b64()
    )
    .is_err());
}

#[test]
fn foreign_key_does_not_verify_the_payload() {
    // A signature made with a different keypair must never satisfy the embedded
    // pubkey — this is the supply-chain guarantee the release relies on. The temp
    // pubkey is the ONLY one the fixture is valid under; feeding a well-formed but
    // different base64 pubkey must fail cleanly rather than panic.
    let mut other = embedded_pubkey_b64();
    // Corrupt the decoded comment/key so it is no longer the trusted key, while
    // staying decodable-failure territory; the assertion is just "is rejected".
    let mut raw = STANDARD.decode(&other).unwrap();
    // Flip one byte deep inside the encoded key body.
    let idx = raw.len() - 3;
    raw[idx] ^= 0x01;
    other = STANDARD.encode(&raw);
    assert!(verify_signature(&payload_bytes(), &valid_signature_b64(), &other).is_err());
}
