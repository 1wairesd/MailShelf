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

/// Migrate Electron data into `target_dir` (the Tauri app data dir).
/// Safe to call on every startup.
pub fn migrate(target_dir: &Path) -> Result<()> {
    fs::create_dir_all(target_dir)?;

    let marker = target_dir.join(MARKER_FILE);
    if marker.exists() {
        return Ok(());
    }

    let Some(legacy) = legacy_data_dir() else {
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
