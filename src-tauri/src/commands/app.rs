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
/// is rendered inline, matching `app:checkForUpdates`). Uses the official signed
/// Tauri updater; the manifest is fetched over https and verified.
#[tauri::command]
pub async fn app_check_for_updates(app: AppHandle) -> Result<UpdateCheckResult> {
    Ok(crate::updater::check(&app).await)
}

/// Update check that also emits the renderer events
/// (`updater:update-available` / `updater:update-not-available` /
/// `updater:error`), matching `updater:check`.
#[tauri::command]
pub async fn updater_check(app: AppHandle) -> Result<UpdateCheckResult> {
    Ok(crate::updater::check_and_emit(&app).await)
}

/// Download the signed update, verify its minisign signature against the
/// embedded public key, and install it. Verification is never bypassed.
#[tauri::command]
pub async fn updater_install(app: AppHandle) -> Result<()> {
    crate::updater::install(&app).await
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
