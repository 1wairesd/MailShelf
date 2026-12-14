//! Tauri commands — the IPC surface replacing `electron/ipc/*`.
//!
//! Every command that touches the database is `async` and runs on a blocking
//! thread pool: Tauri executes synchronous commands on the main thread, which
//! would freeze the UI during disk I/O.

pub mod accounts;
pub mod app;
pub mod data;
pub mod groups;
pub mod settings;
pub mod tag_rules;
pub mod validators;

use tauri::{AppHandle, Manager};

use crate::crypto::CryptoStore;
use crate::error::{AppError, Result};
use crate::state::AppState;

/// Run `f` with the database connection and crypto provider (blocking).
pub fn db<F, T>(app: &AppHandle, f: F) -> Result<T>
where
    F: FnOnce(&mut rusqlite::Connection, &CryptoStore) -> Result<T>,
{
    let state = app
        .try_state::<AppState>()
        .ok_or(AppError::DbNotInitialized)?;
    state.with_db(f)
}

/// Blocking-variant of [`db`] for use inside `spawn_blocking`.
pub async fn db_async<F, T>(app: &AppHandle, f: F) -> Result<T>
where
    F: FnOnce(&mut rusqlite::Connection, &CryptoStore) -> Result<T> + Send + 'static,
    T: Send + 'static,
{
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || db(&app, f))
        .await
        .map_err(|e| AppError::Task(e.to_string()))?
}

/// Convert a dialog `FilePath` to a local path.
pub fn file_path_to_buf(path: tauri_plugin_dialog::FilePath) -> std::path::PathBuf {
    match path {
        tauri_plugin_dialog::FilePath::Path(p) => p,
        tauri_plugin_dialog::FilePath::Url(u) => u
            .to_file_path()
            .unwrap_or_else(|_| std::path::PathBuf::from(u.as_str())),
    }
}
