//! App-level and updater commands — replaces `electron/ipc/app.ts` handlers
//! and the updater controls from `electron/main.ts`.

use tauri::{AppHandle, Manager};

use crate::error::{AppError, Result};
use crate::models::UpdateCheckResult;
use crate::state::AppState;

#[tauri::command]
pub fn app_get_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}

/// Opens external links — restricted to GitHub URLs like the Electron version.
#[tauri::command]
pub fn app_open_external(url: String) -> Result<()> {
    if url.starts_with("https://github.com/") {
        open::that(&url).map_err(|e| AppError::Http(e.to_string()))?;
    }
    Ok(())
}

/// Manual update check for the Settings page (no events emitted — the result
/// is rendered inline, matching `app:checkForUpdates`).
#[tauri::command]
pub async fn app_check_for_updates(app: AppHandle) -> Result<UpdateCheckResult> {
    let version = app.package_info().version.to_string();
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || crate::updater::check(&app2, &version))
        .await
        .map_err(|e| AppError::Task(e.to_string()))
}

/// Update check that also emits the renderer events
/// (`updater:update-available` / `updater:update-not-available` /
/// `updater:error`), matching `updater:check`.
#[tauri::command]
pub async fn updater_check(app: AppHandle) -> Result<UpdateCheckResult> {
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || crate::updater::check_and_emit(&app2))
        .await
        .map_err(|e| AppError::Task(e.to_string()))
}

/// "Install" opens the release page — silent binary replacement is not
/// implemented (see `updater.rs` module docs for why).
#[tauri::command]
pub fn updater_install() -> Result<()> {
    crate::updater::install()
}

/// Crypto readiness for the frontend: "loaded" | "created" | "fallback" |
/// "unreadable". The frontend warns the user on "unreadable" — the key file
/// is never deleted or replaced, so recovery from backup stays possible.
#[tauri::command]
pub fn app_get_crypto_status(app: AppHandle) -> String {
    app.try_state::<AppState>()
        .map(|state| state.crypto_result.as_str().to_string())
        .unwrap_or_else(|| "unreadable".to_string())
}
