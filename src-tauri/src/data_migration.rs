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
const MIGRATABLE_FILES: [&str; 3] = ["settings.json", "master.key", "salt.bin"];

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
/// consistent snapshot). Falls back to a raw file copy if the read-only open
/// fails (e.g. locked WAL shm file).
fn copy_database(src: &Path, target: &Path) -> Result<()> {
    match crate::database::open_readonly(src) {
        Ok(conn) => {
            // VACUUM INTO doesn't accept bound parameters; the path comes from
            // our own app-data dir, not user input. Single quotes are doubled.
            let quoted = target.to_string_lossy().replace('\'', "''");
            conn.execute_batch(&format!("VACUUM INTO '{quoted}'"))?;
            Ok(())
        }
        Err(err) => {
            log::warn!("[Migration] VACUUM INTO failed ({err}); falling back to file copy");
            fs::copy(src, target)?;
            // If a WAL file exists, the latest data may live there — copy it
            // too so SQLite can recover on first open.
            let wal = src.with_extension("db-wal");
            if wal.exists() {
                let wal_target = target.with_extension("db-wal");
                fs::copy(&wal, &wal_target)?;
            }
            Ok(())
        }
    }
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
