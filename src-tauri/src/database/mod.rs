pub mod accounts;
pub mod groups;
pub mod migrations;
pub mod tag_rules;

use rusqlite::{Connection, OpenFlags};
use std::path::Path;

/// Open (or create) the MailShelf database with the same pragmas the Electron
/// version used, then bring the schema up to date.
pub fn open(path: &Path) -> rusqlite::Result<Connection> {
    let mut conn = Connection::open(path)?;
    conn.pragma_update(None, "journal_mode", "WAL")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    migrations::migrate(&mut conn)?;
    Ok(conn)
}

/// Open an existing database without allowing any writes — used to read the
/// legacy Electron database during the one-time data migration.
pub fn open_readonly(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

/// ISO-8601 UTC timestamp with milliseconds, identical in shape to
/// `new Date().toISOString()` ("2026-12-14T05:00:00.000Z").
pub fn utc_now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// SQLite has a hard limit on bound parameters per statement. Bulk operations
/// chunk their id lists so huge selections can't exceed it.
pub const MAX_PARAMS_PER_CHUNK: usize = 900;

/// Split a slice into chunks of at most `size` items.
pub fn chunked<T: Clone>(items: &[T], size: usize) -> Vec<Vec<T>> {
    items.chunks(size).map(|c| c.to_vec()).collect()
}
