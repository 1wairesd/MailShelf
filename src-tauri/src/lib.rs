//! MailShelf — Tauri application entry point.
//!
//! Startup order mirrors the Electron version:
//! 1. one-time data migration from the legacy userData directory,
//! 2. crypto init (master key),
//! 3. database open + migrations,
//! 4. shared state, main window,
//! 5. scheduler and periodic update checks.

#[cfg(test)]
mod bench;
mod commands;
mod crypto;
mod data_migration;
mod database;
mod error;
mod models;
mod scheduler;
mod settings;
mod state;
mod updater;

use std::sync::{Arc, Mutex};

use tauri::{App, Emitter, Manager, WebviewUrl, WebviewWindowBuilder};

use crate::state::AppState;

pub fn run() {
    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(setup)
        .invoke_handler(tauri::generate_handler![
            // Accounts
            commands::accounts::accounts_get_all,
            commands::accounts::accounts_get_by_id,
            commands::accounts::accounts_reveal_password,
            commands::accounts::accounts_duplicate,
            commands::accounts::accounts_create,
            commands::accounts::accounts_update,
            commands::accounts::accounts_delete,
            commands::accounts::accounts_bulk_delete,
            commands::accounts::accounts_bulk_update_status,
            commands::accounts::accounts_bulk_update_tag,
            commands::accounts::accounts_get_stats,
            commands::accounts::accounts_get_tags,
            commands::accounts::accounts_get_tag_counts,
            commands::accounts::accounts_get_tags_and_counts,
            // Groups
            commands::groups::groups_get_all,
            commands::groups::groups_get_counts,
            commands::groups::groups_create,
            commands::groups::groups_update,
            commands::groups::groups_delete,
            commands::groups::groups_add_accounts,
            commands::groups::groups_remove_accounts,
            commands::groups::groups_move_accounts,
            commands::groups::groups_get_account_groups,
            // Tag rules
            commands::tag_rules::tag_rules_get_all,
            commands::tag_rules::tag_rules_create,
            commands::tag_rules::tag_rules_update,
            commands::tag_rules::tag_rules_delete,
            commands::tag_rules::tag_rules_run,
            commands::tag_rules::tag_rules_run_forced,
            // Settings
            commands::settings::settings_get,
            commands::settings::settings_update_updates,
            commands::settings::settings_update_appearance,
            // Import / export
            commands::data::data_export,
            commands::data::data_export_csv,
            commands::data::data_import,
            // App & updater
            commands::app::app_get_version,
            commands::app::app_open_external,
            commands::app::app_check_for_updates,
            commands::app::updater_check,
            commands::app::updater_install,
            commands::app::app_get_crypto_status,
        ])
        .build(tauri::generate_context!())
        .expect("error while building MailShelf");

    app.run(|_app_handle, event| {
        if let tauri::RunEvent::ExitRequested { .. } = event {
            scheduler::request_shutdown();
            updater::request_shutdown();
        }
    });
}

fn setup(app: &mut App) -> Result<(), Box<dyn std::error::Error>> {
    let handle = app.handle().clone();
    let (data_dir, isolated) = resolve_data_dir(app)?;

    if isolated {
        // Keep the WebView2 browser profile inside the isolated directory too,
        // so an automated run leaves nothing under the real user profile. This
        // env var is read by the WebView2 loader directly (not a known folder),
        // so it reliably redirects the browser data.
        let wv2 = data_dir.join("webview2");
        let _ = std::fs::create_dir_all(&wv2);
        std::env::set_var("WEBVIEW2_USER_DATA_FOLDER", &wv2);
    }

    // One-time migration from the Electron app's userData directory. Failure
    // here must not block startup — the app can run on an empty DB and the
    // migration retries on the next start (idempotent by design). Under an
    // isolated profile we NEVER read the real legacy dir unless the caller
    // explicitly points MAILSHELF_LEGACY_DIR at a synthetic fixture.
    let legacy = migration_legacy_dir(isolated);
    if let Err(err) = data_migration::migrate_with_legacy(&data_dir, legacy.as_deref()) {
        log::error!("[Migration] Failed: {err}");
    }

    let (crypto, crypto_result) = crypto::CryptoStore::init(&data_dir);

    let db_path = data_dir.join(data_migration::DB_FILE);
    let conn = match database::open(&db_path) {
        Ok(conn) => Some(conn),
        Err(err) => {
            // Electron parity: log and continue; commands then report
            // "Database not initialized" until the next restart.
            log::error!("[MailShelf] FATAL: Database init failed: {err}");
            None
        }
    };

    handle.manage(AppState {
        conn: Mutex::new(conn),
        crypto: Arc::new(crypto),
        crypto_result,
        data_dir,
    });

    create_main_window(app)?;

    scheduler::start(handle.clone());
    updater::start_periodic(handle.clone());

    if crypto_result == crypto::CryptoInitResult::Unreadable {
        // The frontend shows a warning dialog for this event. The key file was
        // NOT deleted or replaced — stored passwords stay unreadable until the
        // user restores a backup or re-enters them.
        let _ = handle.emit("app:key-unreadable", ());
    }
    if crypto_result == crypto::CryptoInitResult::NoProtection {
        // No OS secret storage and no existing key: the app deliberately did
        // NOT create an unprotected master key (no silent security downgrade).
        // The frontend tells the user how to proceed.
        let _ = handle.emit("app:no-secure-storage", ());
    }

    Ok(())
}

/// Where the app keeps `mailshelf.db` / `master.key` / `settings.json`.
///
/// Production always uses Tauri's `app_data_dir()` (a Windows *known folder*
/// resolved via `SHGetKnownFolderPath`). `MAILSHELF_DATA_DIR` forces a fully
/// isolated directory for automated runtime and migration tests. This seam is
/// necessary because overriding `APPDATA`/`LOCALAPPDATA` in a child process
/// environment does NOT redirect those known folders — an env-only approach
/// still writes to the real user profile. The variable is unset in production,
/// so behaviour is byte-for-byte identical and no security control is relaxed
/// (capabilities, CSP and crypto are untouched).
fn resolve_data_dir(
    app: &App,
) -> std::result::Result<(std::path::PathBuf, bool), Box<dyn std::error::Error>> {
    if let Some(dir) = std::env::var_os("MAILSHELF_DATA_DIR") {
        if !dir.is_empty() {
            let path = std::path::PathBuf::from(dir);
            std::fs::create_dir_all(&path)?;
            log::warn!("[MailShelf] Using isolated data dir: {}", path.display());
            return Ok((path, true));
        }
    }
    Ok((app.path().app_data_dir()?, false))
}

/// The legacy Electron directory to migrate from.
///
/// A normal launch auto-detects the real `%APPDATA%/MailShelf` (etc.). An
/// isolated launch never does — it migrates only when `MAILSHELF_LEGACY_DIR`
/// explicitly supplies a synthetic fixture, guaranteeing a test run cannot read
/// real user data even if the machine has it.
fn migration_legacy_dir(isolated: bool) -> Option<std::path::PathBuf> {
    if isolated {
        return std::env::var_os("MAILSHELF_LEGACY_DIR")
            .filter(|v| !v.is_empty())
            .map(std::path::PathBuf::from);
    }
    data_migration::legacy_data_dir()
}

/// Creates the main window in Rust so title-bar behaviour can differ per
/// platform (Electron used `frame: false` + `titleBarStyle: hiddenInset`).
fn create_main_window(app: &mut App) -> tauri::Result<()> {
    let mut builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
        .title("MailShelf")
        .inner_size(1280.0, 800.0)
        .min_inner_size(900.0, 600.0)
        .resizable(true)
        .visible(false)
        .center();

    #[cfg(not(target_os = "macos"))]
    {
        // Custom TitleBar.tsx renders the frame, like Electron's frame: false.
        builder = builder.decorations(false);
    }
    #[cfg(target_os = "macos")]
    {
        // Electron used titleBarStyle: 'hiddenInset' — traffic lights overlay
        // the custom title bar.
        builder = builder
            .title_bar_style(tauri::TitleBarStyle::Transparent)
            .hidden_title(true);
    }

    let window = builder.build()?;
    window.show()?;
    Ok(())
}

#[cfg(test)]
mod startup_tests {
    //! Automated counterpart to a manual cold start: it runs the *real*
    //! production bootstrap used by [`setup`] — `CryptoStore::init` followed by
    //! `database::open` (which applies the schema migrations) — against an
    //! isolated temporary directory. It never touches a real user profile or
    //! the legacy Electron data dir (migration is driven by
    //! `migrate_with_legacy` with an injected/absent fixture, never the
    //! auto-detected `%APPDATA%`). Together with the `data_migration` unit
    //! tests this proves the on-disk startup path and post-restart persistence.

    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::crypto::{CryptoInitResult, CryptoStore};
    use crate::database;
    use crate::database::accounts::AccountRepository;
    use crate::models::{AccountFilters, CreateAccountInput};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mailshelf-startup-{tag}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn cold_start_bootstraps_crypto_and_db_and_persists_across_restart() {
        let dir = temp_dir("cold");
        let db_path = dir.join("mailshelf.db");

        // 1. First run: no key exists -> a fresh one is created and written.
        //    On a platform with no OS secret storage (e.g. headless Linux CI
        //    without GNOME Keyring / KWallet) `init` deliberately refuses to
        //    provision an unprotected key and returns `NoProtection`. That is
        //    the correct security behaviour, not a regression, so this
        //    create/persist/reload path only runs where a key is actually
        //    provisioned; elsewhere it self-skips instead of asserting.
        let (crypto, crypto_result) = CryptoStore::init(&dir);
        if matches!(crypto_result, CryptoInitResult::NoProtection) {
            eprintln!("skipping cold-start bootstrap: no OS secret storage on this platform");
            fs::remove_dir_all(&dir).ok();
            return;
        }
        assert_eq!(crypto_result, CryptoInitResult::Created);
        assert!(
            dir.join("master.key").exists(),
            "master.key must be created"
        );

        // 2. Real on-disk DB open applies the schema migrations.
        let conn = database::open(&db_path).expect("database::open");

        // 3. Write an account with a password through the production repository.
        let account = AccountRepository::create(
            &conn,
            &crypto,
            &CreateAccountInput {
                email: "startup@example.com".to_string(),
                password: Some("hunter2".to_string()),
                provider: None,
                notes: None,
                tags: None,
                status: None,
            },
        )
        .unwrap();
        assert!(account.has_password);
        drop(conn);

        // 4. Simulate a restart: re-init the key from the same directory and
        //    reopen the database. The existing key must LOAD, not be recreated.
        let (crypto2, crypto2_result) = CryptoStore::init(&dir);
        assert_eq!(crypto2_result, CryptoInitResult::Loaded);
        let conn2 = database::open(&db_path).expect("database reopen");

        // 5. Data survived, and the stored ciphertext decrypts with the reloaded
        //    key through the on-demand reveal path.
        let all = AccountRepository::get_all(&conn2, &AccountFilters::default()).unwrap();
        assert_eq!(all.len(), 1);
        let revealed = AccountRepository::reveal_password(&conn2, &crypto2, &account.id).unwrap();
        assert_eq!(revealed.state, "value");
        assert_eq!(revealed.password.as_deref(), Some("hunter2"));

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unreadable_key_is_reported_and_never_deleted() {
        // Hard security rule: an unreadable/corrupt master.key must yield
        // `Unreadable` and leave the file on disk untouched so a backup can
        // recover it — the app must NOT silently create a replacement key.
        // This is the automated evidence for the migration "key corruption"
        // scenario (docs/migration.md §13).
        let dir = temp_dir("unreadable");
        let key = dir.join("master.key");
        fs::write(&key, b"not-a-valid-key").unwrap();

        let (_crypto, result) = CryptoStore::init(&dir);
        assert_eq!(result, CryptoInitResult::Unreadable);
        assert!(key.exists(), "corrupt key file must not be deleted");
        assert_eq!(fs::read(&key).unwrap(), b"not-a-valid-key");

        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn isolated_launch_never_reads_the_real_legacy_dir() {
        // Safety guarantee for automated runs: an isolated launch returns no
        // legacy directory unless MAILSHELF_LEGACY_DIR is set explicitly, so it
        // can never read (or migrate) a real user's Electron profile.
        std::env::remove_var("MAILSHELF_LEGACY_DIR");
        assert_eq!(
            super::migration_legacy_dir(true),
            None,
            "isolated run must not auto-detect the real legacy dir"
        );

        let fixture = std::env::temp_dir().join("mailshelf-fixture-dir");
        std::env::set_var("MAILSHELF_LEGACY_DIR", &fixture);
        assert_eq!(
            super::migration_legacy_dir(true),
            Some(fixture),
            "an explicit fixture must be honoured"
        );
        std::env::remove_var("MAILSHELF_LEGACY_DIR");
    }
}

/// Opt-in migration test against a REAL Electron fixture (generated by
/// `scripts/electron-seed` via `safeStorage`). It is skipped unless
/// `MAILSHELF_FIXTURE_LEGACY` points at a directory containing the genuine
/// Electron `mailshelf.db` (+ `-wal`), `master.key` and `seed-manifest.json`.
///
/// This is the only check that proves, end to end, that:
///   * Rust decrypts an Electron-produced Windows `safeStorage` (DPAPI) blob;
///   * a legacy DB with an un-checkpointed WAL migrates cleanly;
///   * every stored password (incl. unicode + WAL-only rows) decrypts;
///   * the source directory is left byte-for-byte untouched.
#[cfg(all(test, windows))]
mod electron_migration_tests {
    use std::fs;
    use std::path::PathBuf;

    use crate::crypto::{CryptoInitResult, CryptoStore};
    use crate::data_migration;
    use crate::database;
    use crate::database::accounts::AccountRepository;

    fn fixture_dir() -> Option<PathBuf> {
        let p = std::env::var_os("MAILSHELF_FIXTURE_LEGACY").map(PathBuf::from)?;
        if p.join("mailshelf.db").exists() && p.join("master.key").exists() {
            Some(p)
        } else {
            None
        }
    }

    fn sha_like(bytes: &[u8]) -> u128 {
        // FNV-1a, enough to prove byte-identity before/after without a dep.
        let mut h: u128 = 0xcbf29ce484222325;
        for b in bytes {
            h ^= *b as u128;
            h = h.wrapping_mul(0x100000001b3);
        }
        h
    }

    #[test]
    fn migrates_real_electron_fixture_and_decrypts_every_password() {
        let Some(legacy) = fixture_dir() else {
            eprintln!("SKIP electron_migration_tests: set MAILSHELF_FIXTURE_LEGACY to a seeded Electron dir");
            return;
        };

        // Snapshot the source data files (ignore the -shm index SQLite may
        // recreate) so we can assert the migration never mutates user data.
        let read = |name: &str| fs::read(legacy.join(name)).unwrap_or_default();
        let db_before = read("mailshelf.db");
        let wal_before = read("mailshelf.db-wal");
        let key_before = read("master.key");

        // Fresh, isolated target for the migrated copy.
        let target = std::env::temp_dir().join(format!(
            "mailshelf-mig-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&target).unwrap();

        // 1. Migrate from the real Electron dir.
        data_migration::migrate_with_legacy(&target, Some(&legacy)).unwrap();

        // 2. Rust must LOAD the Electron master.key (proves DPAPI compat).
        let (crypto, init) = CryptoStore::init(&target);
        assert_eq!(
            init,
            CryptoInitResult::Loaded,
            "the copied Electron DPAPI key must load, not be recreated"
        );

        // 3. Open the migrated DB and read every stored password.
        let conn = database::open(&target.join("mailshelf.db")).unwrap();
        let ids: Vec<(String, String)> = conn
            .prepare("SELECT id, email FROM accounts")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert!(
            ids.len() >= 6,
            "expected >=6 accounts (5 known + 1 WAL), got {}",
            ids.len()
        );

        // No row may be Unreadable; empty password -> Absent; else Value.
        let mut unreadable = 0;
        let mut values = 0;
        let mut absent = 0;
        for (id, _email) in &ids {
            match AccountRepository::reveal_password(&conn, &crypto, id).unwrap() {
                r if r.state == "unreadable" => unreadable += 1,
                r if r.state == "absent" => absent += 1,
                r if r.state == "value" => {
                    assert!(r.password.is_some());
                    values += 1;
                }
                other => panic!("unexpected reveal state: {other:?}"),
            }
        }
        assert_eq!(
            unreadable, 0,
            "a decrypted-from-Electron password must never be Unreadable"
        );
        assert!(
            values >= 5,
            "expected >=5 decrypted passwords, got {values}"
        );
        assert_eq!(absent, 1, "exactly one account (dave) has no password");

        // 4. Cross-check exact plaintexts against the seed manifest.
        let manifest_raw = fs::read_to_string(legacy.join("seed-manifest.json")).unwrap();
        let manifest: serde_json::Value = serde_json::from_str(&manifest_raw).unwrap();
        for entry in manifest["known"].as_array().unwrap() {
            let id = entry["id"].as_str().unwrap();
            let want = entry["password"].as_str().unwrap();
            let got = AccountRepository::reveal_password(&conn, &crypto, id).unwrap();
            if want.is_empty() {
                assert_eq!(got.state, "absent", "empty password -> absent for {id}");
            } else {
                assert_eq!(got.state, "value");
                assert_eq!(
                    got.password.as_deref(),
                    Some(want),
                    "password mismatch for {id}"
                );
            }
        }

        // 5. Groups + tag rules migrated; settings.json copied.
        let groups: i64 = conn
            .query_row("SELECT count(*) FROM groups", [], |r| r.get(0))
            .unwrap();
        let rules: i64 = conn
            .query_row("SELECT count(*) FROM tag_rules", [], |r| r.get(0))
            .unwrap();
        assert_eq!(groups, 2, "both groups must migrate");
        assert_eq!(rules, 3, "all three tag rules must migrate");
        assert!(
            target.join("settings.json").exists(),
            "settings.json must be copied"
        );

        // 6. Source data files are byte-for-byte unchanged.
        assert_eq!(
            sha_like(&read("mailshelf.db")),
            sha_like(&db_before),
            "legacy db changed"
        );
        assert_eq!(
            sha_like(&read("mailshelf.db-wal")),
            sha_like(&wal_before),
            "legacy wal changed"
        );
        assert_eq!(
            sha_like(&read("master.key")),
            sha_like(&key_before),
            "legacy key changed"
        );

        // 7. Idempotent re-run must be a no-op (marker present).
        let key_path = target.join("master.key");
        fs::write(&key_path, b"do-not-overwrite").unwrap();
        data_migration::migrate_with_legacy(&target, Some(&legacy)).unwrap();
        assert_eq!(
            fs::read(&key_path).unwrap(),
            b"do-not-overwrite",
            "re-run must not clobber"
        );

        drop(conn);
        fs::remove_dir_all(&target).ok();
    }
}
