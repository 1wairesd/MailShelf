//! MailShelf — Tauri application entry point.
//!
//! Startup order mirrors the Electron version:
//! 1. one-time data migration from the legacy userData directory,
//! 2. crypto init (master key),
//! 3. database open + migrations,
//! 4. shared state, main window,
//! 5. scheduler and periodic update checks.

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
    let data_dir = app.path().app_data_dir()?;

    // One-time migration from the Electron app's userData directory.
    // Failure here must not block startup — the app can run on an empty DB
    // and the migration retries on the next start (idempotent by design).
    if let Err(err) = data_migration::migrate(&data_dir) {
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

    Ok(())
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
