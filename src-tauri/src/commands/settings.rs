//! Settings commands — replaces `electron/ipc/settings.ts` handlers.

use tauri::{AppHandle, Manager};

use crate::error::{AppError, Result};
use crate::models::{AppSettings, AppearancePatch, UpdatesPatch};
use crate::state::AppState;

/// Valid `checkIntervalHours` values (0 = manual only), as in the TS version.
const VALID_INTERVALS: [u32; 4] = [0, 1, 4, 24];

#[tauri::command]
pub fn settings_get(app: AppHandle) -> Result<AppSettings> {
    let state = app
        .try_state::<AppState>()
        .ok_or(AppError::DbNotInitialized)?;
    Ok(crate::settings::get(&state.data_dir))
}

#[tauri::command]
pub fn settings_update_updates(app: AppHandle, patch: UpdatesPatch) -> Result<AppSettings> {
    if let Some(hours) = patch.check_interval_hours {
        if !VALID_INTERVALS.contains(&hours) {
            return Err(AppError::validation("Invalid checkIntervalHours"));
        }
    }
    let state = app
        .try_state::<AppState>()
        .ok_or(AppError::DbNotInitialized)?;
    crate::settings::update_updates(&state.data_dir, &patch)
}

#[tauri::command]
pub fn settings_update_appearance(app: AppHandle, patch: AppearancePatch) -> Result<AppSettings> {
    let state = app
        .try_state::<AppState>()
        .ok_or(AppError::DbNotInitialized)?;
    crate::settings::update_appearance(&state.data_dir, &patch)
}
