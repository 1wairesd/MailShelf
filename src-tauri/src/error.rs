//! Typed application errors.
//!
//! Errors are serialised as plain strings so the frontend receives a
//! human-readable message through the Tauri IPC boundary — the same shape
//! the Electron version produced via rejected promises.

use serde::ser::Serializer;

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error("{0}")]
    Validation(String),

    #[error("Database error: {0}")]
    Db(#[from] rusqlite::Error),

    #[error("Database not initialized")]
    DbNotInitialized,

    #[error("Crypto error: {0}")]
    Crypto(String),

    #[error("Encryption key not available")]
    CryptoNotReady,

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Json(#[from] serde_json::Error),

    #[error("Network error: {0}")]
    Http(String),

    #[error("Background task failed: {0}")]
    Task(String),
}

/// Tauri serialises command errors for the frontend. Emitting a bare string
/// keeps `invoke(...).catch(e => ...)` ergonomics identical to the Electron IPC.
impl serde::Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl AppError {
    pub fn validation(msg: impl Into<String>) -> Self {
        AppError::Validation(msg.into())
    }
}

pub type Result<T> = std::result::Result<T, AppError>;
