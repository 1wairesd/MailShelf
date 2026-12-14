//! Shared application state managed by Tauri.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use crate::crypto::{CryptoInitResult, CryptoStore};
use crate::error::{AppError, Result};

pub struct AppState {
    /// The SQLite connection. `None` when database initialisation failed —
    /// commands then report "Database not initialized", mirroring Electron.
    pub conn: Mutex<Option<Connection>>,
    /// Master key provider (never `None` — the store itself reports readiness).
    pub crypto: Arc<CryptoStore>,
    pub crypto_result: CryptoInitResult,
    /// Tauri app data directory (`mailshelf.db`, `master.key`, `settings.json`).
    pub data_dir: PathBuf,
}

impl AppState {
    /// Run `f` with the database connection and crypto provider.
    ///
    /// `&mut Connection` is handed out so repository functions can open
    /// transactions; read-only callers simply borrow through it.
    pub fn with_db<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Connection, &CryptoStore) -> Result<T>,
    {
        let mut guard = self
            .conn
            .lock()
            .map_err(|_| AppError::validation("Database state is unavailable"))?;
        let conn = guard.as_mut().ok_or(AppError::DbNotInitialized)?;
        f(conn, &self.crypto)
    }
}
