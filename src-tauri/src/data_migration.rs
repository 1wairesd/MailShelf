//! One-time data migration from the Electron app's userData directory.
//!
//! Design goals (from docs/migration.md):
//! - Idempotent: a marker file makes repeated runs no-ops.
//! - Crash-safe: each file is copied only when absent at the target; a partial
//!   run resumes on the next start.
//! - Non-destructive: the legacy directory is NEVER modified or deleted — it
//!   remains the user's backup until they remove it themselves.
//! - The database is copied via `VACUUM INTO` from a read-only connection so
//!   a WAL-mode legacy DB is consolidated into a single clean file.

use std::fs;
use std::path::{Path, PathBuf};

use crate::error::Result;

pub const MARKER_FILE: &str = "migration.marker";
pub const DB_FILE: &str = "mailshelf.db";
const LEGACY_APP_NAME: &str = "MailShelf";
// settings.json and salt.bin are copied verbatim. master.key is handled by
// `import_master_key` instead: Electron >= 25 (Chromium os_crypt) wraps it in a
// `v10` AES-GCM blob the runtime DPAPI loader cannot read, so it must be
// translated rather than copied. Chromium's `Local State` (Windows) holds the
// DPAPI-wrapped AES key needed for that translation and is read, never copied.
const MIGRATABLE_FILES: [&str; 2] = ["settings.json", "salt.bin"];
#[cfg(windows)]
const LEGACY_LOCAL_STATE: &str = "Local State";

/// The Electron app's userData directory on this platform, if determinable.
pub fn legacy_data_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var("APPDATA")
            .ok()
            .map(|p| Path::new(&p).join(LEGACY_APP_NAME))
    }
    #[cfg(target_os = "macos")]
    {
        std::env::var("HOME")
            .ok()
            .map(|p| Path::new(&p).join("Library/Application Support/MailShelf"))
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        let config_home = std::env::var("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|_| std::env::var("HOME").map(|h| Path::new(&h).join(".config")))
            .ok()?;
        Some(config_home.join(LEGACY_APP_NAME))
    }
}

/// Migrate Electron data into `target_dir` (the Tauri app data dir), reading
/// the legacy directory from the platform default. Safe to call every startup.
///
/// `legacy` is supplied explicitly by the isolated runtime/test path so a run
/// can migrate a synthetic fixture without ever reading the real user profile.
pub fn migrate_with_legacy(target_dir: &Path, legacy: Option<&Path>) -> Result<()> {
    migrate_from(target_dir, legacy)
}

/// Idempotent, crash-safe core migration with the legacy directory injected.
fn migrate_from(target_dir: &Path, legacy: Option<&Path>) -> Result<()> {
    fs::create_dir_all(target_dir)?;

    let marker = target_dir.join(MARKER_FILE);
    if marker.exists() {
        return Ok(());
    }

    let Some(legacy) = legacy else {
        write_marker(&marker)?;
        return Ok(());
    };

    if !legacy.is_dir() {
        // Fresh install — nothing to migrate.
        write_marker(&marker)?;
        return Ok(());
    }

    let legacy_db = legacy.join(DB_FILE);
    let target_db = target_dir.join(DB_FILE);

    if legacy_db.exists() && !target_db.exists() {
        copy_database(&legacy_db, &target_db)?;
        log::info!("[Migration] Copied database from {}", legacy.display());
    }

    import_master_key(legacy, target_dir)?;

    for name in MIGRATABLE_FILES {
        let src = legacy.join(name);
        let dst = target_dir.join(name);
        if src.exists() && !dst.exists() {
            fs::copy(&src, &dst)?;
            log::info!("[Migration] Copied {name}");
        }
    }

    // Written last: if anything above failed, the next start retries.
    write_marker(&marker)?;
    log::info!("[Migration] Data migration complete");
    Ok(())
}

fn write_marker(marker: &Path) -> Result<()> {
    fs::write(
        marker,
        format!("migrated at {}\n", crate::database::utc_now_iso()),
    )?;
    Ok(())
}

/// Copy the legacy database into `target`, preferring `VACUUM INTO` from a
/// read-only connection (consolidates WAL into one file, guarantees a
/// consistent snapshot). Falls back to a raw file copy (+ any `-wal`) if the
/// read-only open fails OR the VACUUM errors (e.g. a locked / unrecoverable WAL
/// from a crashed Electron session), so an un-checkpointed row is never lost.
fn copy_database(src: &Path, target: &Path) -> Result<()> {
    let vacuum = crate::database::open_readonly(src).and_then(|conn| {
        // VACUUM INTO doesn't accept bound parameters; the path comes from
        // our own app-data dir, not user input. Single quotes are doubled.
        let quoted = target.to_string_lossy().replace('\'', "''");
        conn.execute_batch(&format!("VACUUM INTO '{quoted}'"))
    });
    match vacuum {
        Ok(()) => Ok(()),
        Err(err) => {
            log::warn!("[Migration] VACUUM INTO unusable ({err}); falling back to file copy");
            copy_database_files(src, target)
        }
    }
}

/// Raw copy of the database plus any side-by-side write-ahead log so SQLite
/// recovers the un-checkpointed frames on first (read-write) open at the target.
fn copy_database_files(src: &Path, target: &Path) -> Result<()> {
    fs::copy(src, target)?;
    let wal = src.with_extension("db-wal");
    if wal.exists() {
        fs::copy(&wal, target.with_extension("db-wal"))?;
        log::info!("[Migration] Copied un-checkpointed WAL alongside the database");
    }
    Ok(())
}

/// Import the legacy `master.key` into `target_dir`, translating Electron's
/// Chromium os_crypt `v10` wrapper (Windows, Electron >= 25) into the native
/// DPAPI protection scheme so the runtime loader reads it unchanged.
///
/// Idempotent (skips when a target key already exists) and never destructive:
/// if the blob cannot be translated the ORIGINAL bytes are copied so
/// `CryptoStore::init` reports `Unreadable` and the user can recover from a
/// backup, instead of a fresh key silently replacing (and orphaning) the old
/// encrypted passwords.
#[cfg(windows)]
fn import_master_key(legacy: &Path, target_dir: &Path) -> Result<()> {
    let src = legacy.join(crate::crypto::KEY_FILE);
    let dst = target_dir.join(crate::crypto::KEY_FILE);
    if !src.exists() || dst.exists() {
        return Ok(());
    }

    let blob = fs::read(&src)?;
    if !crate::crypto::is_chromium_master_key(&blob) {
        // Raw DPAPI blob (old Electron, or an already-Tauri key): copy as-is.
        fs::copy(&src, &dst)?;
        log::info!("[Migration] Copied master.key (DPAPI)");
        return Ok(());
    }

    let recovered = match fs::read(legacy.join(LEGACY_LOCAL_STATE)) {
        Ok(ls) => crate::crypto::recover_chromium_master_key(&blob, &ls),
        Err(err) => Err(crate::error::AppError::Crypto(format!(
            "cannot read Local State: {err}"
        ))),
    };
    match recovered {
        Ok(key) => {
            crate::crypto::write_dpapi_protected_key(&dst, &key)?;
            log::info!("[Migration] Re-protected Electron os_crypt master.key as DPAPI");
        }
        Err(err) => {
            log::error!(
                "[Migration] Could not translate Electron master.key ({err}); copying raw so \
                 the key stays recoverable instead of being silently replaced"
            );
            fs::copy(&src, &dst)?;
        }
    }
    Ok(())
}

/// Non-Windows Electron stored `master.key` as a plain random file (Linux) or a
/// Keychain-wrapped blob (macOS); copy it verbatim and let the runtime loader
/// handle it (Linux reads the plain file; macOS is documented as incompatible).
#[cfg(not(windows))]
fn import_master_key(legacy: &Path, target_dir: &Path) -> Result<()> {
    let src = legacy.join(crate::crypto::KEY_FILE);
    let dst = target_dir.join(crate::crypto::KEY_FILE);
    if src.exists() && !dst.exists() {
        fs::copy(&src, &dst)?;
        log::info!("[Migration] Copied master.key");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn unique_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mailshelf-dmig-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Build a legacy Electron-style dir: a real migrated SQLite DB plus the
    /// three sidecar files the migration copies.
    fn seed_legacy() -> PathBuf {
        let legacy = unique_dir("legacy");
        let db_path = legacy.join(DB_FILE);
        let mut conn = rusqlite::Connection::open(&db_path).unwrap();
        crate::database::migrations::migrate(&mut conn).unwrap();
        conn.execute(
            "INSERT INTO accounts (id, email) VALUES ('acc-1', 'legacy@example.com')",
            [],
        )
        .unwrap();
        drop(conn);

        fs::write(legacy.join("settings.json"), b"{}").unwrap();
        fs::write(legacy.join("master.key"), b"fake-key-blob").unwrap();
        fs::write(legacy.join("salt.bin"), b"0123456789abcdef").unwrap();
        legacy
    }

    #[test]
    fn copies_db_and_sidecars_then_writes_marker() {
        let legacy = seed_legacy();
        let target = unique_dir("target");

        migrate_from(&target, Some(legacy.as_path())).unwrap();

        assert!(target.join(DB_FILE).exists());
        assert!(target.join("settings.json").exists());
        assert!(target.join("master.key").exists());
        assert!(target.join("salt.bin").exists());
        assert!(target.join(MARKER_FILE).exists());

        // The copied database is a valid, queryable SQLite file.
        let conn = rusqlite::Connection::open(target.join(DB_FILE)).unwrap();
        let email: String = conn
            .query_row("SELECT email FROM accounts WHERE id = 'acc-1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(email, "legacy@example.com");

        fs::remove_dir_all(&legacy).ok();
        fs::remove_dir_all(&target).ok();
    }

    #[test]
    fn second_run_is_a_no_op() {
        let legacy = seed_legacy();
        let target = unique_dir("target");

        migrate_from(&target, Some(legacy.as_path())).unwrap();
        // Mutate the migrated master.key; a re-run must not touch it.
        let key_path = target.join("master.key");
        fs::write(&key_path, b"user-edited").unwrap();

        migrate_from(&target, Some(legacy.as_path())).unwrap();
        assert_eq!(fs::read(&key_path).unwrap(), b"user-edited");

        fs::remove_dir_all(&legacy).ok();
        fs::remove_dir_all(&target).ok();
    }

    #[test]
    fn existing_target_files_are_not_overwritten() {
        let legacy = seed_legacy();
        let target = unique_dir("target");
        fs::write(target.join("settings.json"), b"keep-me").unwrap();

        migrate_from(&target, Some(legacy.as_path())).unwrap();
        // settings.json already existed -> legacy version not copied over it.
        assert_eq!(fs::read(target.join("settings.json")).unwrap(), b"keep-me");
        // But the missing files were still copied.
        assert!(target.join(DB_FILE).exists());

        fs::remove_dir_all(&legacy).ok();
        fs::remove_dir_all(&target).ok();
    }

    #[test]
    fn no_legacy_dir_still_writes_marker() {
        let target = unique_dir("target");
        migrate_from(&target, None).unwrap();
        assert!(target.join(MARKER_FILE).exists());
        assert!(!target.join(DB_FILE).exists());
        fs::remove_dir_all(&target).ok();
    }

    /// A run interrupted AFTER copying some files but BEFORE the marker must
    /// resume on the next start and finish — every file ends up present and the
    /// file already at the target is never clobbered.
    #[test]
    fn interrupted_migration_resumes_and_completes() {
        let legacy = seed_legacy();
        let target = unique_dir("target");

        // Simulate a crash mid-migration: only settings.json got written, no
        // marker yet, database/key/salt are still missing.
        fs::write(target.join("settings.json"), b"partial").unwrap();

        migrate_from(&target, Some(legacy.as_path())).unwrap();

        // The remaining files were migrated and the marker was written last.
        assert!(
            target.join(DB_FILE).exists(),
            "database must be copied on resume"
        );
        assert!(
            target.join("master.key").exists(),
            "key must be copied on resume"
        );
        assert!(
            target.join("salt.bin").exists(),
            "salt must be copied on resume"
        );
        assert!(
            target.join(MARKER_FILE).exists(),
            "marker must be written last"
        );
        // The file already present at the target was left untouched.
        assert_eq!(fs::read(target.join("settings.json")).unwrap(), b"partial");

        // A valid, queryable database proves the copy ran exactly once.
        let conn = rusqlite::Connection::open(target.join(DB_FILE)).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1, "exactly one migrated account");

        fs::remove_dir_all(&legacy).ok();
        fs::remove_dir_all(&target).ok();
    }

    #[test]
    fn legacy_dir_is_never_modified_or_deleted() {
        let legacy = seed_legacy();
        let target = unique_dir("target");

        migrate_from(&target, Some(legacy.as_path())).unwrap();

        // All legacy source files remain intact.
        assert!(legacy.join(DB_FILE).exists());
        assert!(legacy.join("master.key").exists());
        assert!(legacy.join("settings.json").exists());

        fs::remove_dir_all(&legacy).ok();
        fs::remove_dir_all(&target).ok();
    }
}
