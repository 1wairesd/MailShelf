//! Database schema & migrations — a 1:1 port of `electron/database/migrations.ts`.
//!
//! Versioning uses SQLite's built-in `PRAGMA user_version`. Each migration is a
//! numbered step applied in order; the pragma is bumped after each one so a
//! step never runs twice. The SQL is intentionally identical to the Electron
//! version so an existing `mailshelf.db` requires no schema change.
//!
//! To add a migration: append a new entry to `migrate` with the next version
//! number. Never edit or renumber an existing entry.

use rusqlite::Connection;

/// The schema version this build expects.
pub const LATEST_SCHEMA_VERSION: i64 = 2;

/// v1 — initial schema: accounts (+ FTS5 mirror & sync triggers), tag_rules,
/// groups, and the account_groups join table.
fn v1_initial_schema(conn: &Connection) -> rusqlite::Result<()> {
    conn.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS accounts (
          id          TEXT PRIMARY KEY,
          email       TEXT NOT NULL,
          password    TEXT NOT NULL DEFAULT '',
          provider    TEXT NOT NULL DEFAULT 'gmail',
          notes       TEXT NOT NULL DEFAULT '',
          tags        TEXT NOT NULL DEFAULT '[]',
          status      TEXT NOT NULL DEFAULT 'active'
                      CHECK(status IN ('active','exhausted','waiting-reset','dead','archived')),
          created_at  TEXT NOT NULL DEFAULT (datetime('now')),
          updated_at  TEXT NOT NULL DEFAULT (datetime('now')),
          last_used_at TEXT,
          archived_at  TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_accounts_status     ON accounts(status);
        CREATE INDEX IF NOT EXISTS idx_accounts_email      ON accounts(email);
        CREATE INDEX IF NOT EXISTS idx_accounts_created_at ON accounts(created_at);
        CREATE INDEX IF NOT EXISTS idx_accounts_updated_at ON accounts(updated_at);

        CREATE VIRTUAL TABLE IF NOT EXISTS accounts_fts USING fts5(
          id UNINDEXED,
          email,
          notes,
          tags,
          content='accounts',
          content_rowid='rowid'
        );

        CREATE TRIGGER IF NOT EXISTS accounts_ai AFTER INSERT ON accounts BEGIN
          INSERT INTO accounts_fts(rowid, id, email, notes, tags)
          VALUES (new.rowid, new.id, new.email, new.notes, new.tags);
        END;

        CREATE TRIGGER IF NOT EXISTS accounts_ad AFTER DELETE ON accounts BEGIN
          INSERT INTO accounts_fts(accounts_fts, rowid, id, email, notes, tags)
          VALUES ('delete', old.rowid, old.id, old.email, old.notes, old.tags);
        END;

        CREATE TRIGGER IF NOT EXISTS accounts_au AFTER UPDATE ON accounts BEGIN
          INSERT INTO accounts_fts(accounts_fts, rowid, id, email, notes, tags)
          VALUES ('delete', old.rowid, old.id, old.email, old.notes, old.tags);
          INSERT INTO accounts_fts(rowid, id, email, notes, tags)
          VALUES (new.rowid, new.id, new.email, new.notes, new.tags);
        END;

        CREATE TABLE IF NOT EXISTS tag_rules (
          id            TEXT PRIMARY KEY,
          filter_type   TEXT NOT NULL DEFAULT 'tag'
                        CHECK(filter_type IN ('tag','group','all')),
          tag           TEXT NOT NULL DEFAULT '',
          group_id      TEXT,
          from_status   TEXT NOT NULL,
          to_status     TEXT NOT NULL,
          trigger       TEXT NOT NULL CHECK(trigger IN ('after_days','day_of_month','day_of_week')),
          trigger_value INTEGER NOT NULL,
          enabled       INTEGER NOT NULL DEFAULT 1,
          created_at    TEXT NOT NULL DEFAULT (datetime('now')),
          updated_at    TEXT NOT NULL DEFAULT (datetime('now')),
          last_run_at   TEXT
        );

        CREATE TABLE IF NOT EXISTS groups (
          id         TEXT PRIMARY KEY,
          name       TEXT NOT NULL,
          color      TEXT NOT NULL DEFAULT '#6366f1',
          position   INTEGER NOT NULL DEFAULT 0,
          created_at TEXT NOT NULL DEFAULT (datetime('now')),
          updated_at TEXT NOT NULL DEFAULT (datetime('now'))
        );

        CREATE TABLE IF NOT EXISTS account_groups (
          account_id TEXT NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
          group_id   TEXT NOT NULL REFERENCES groups(id)   ON DELETE CASCADE,
          PRIMARY KEY (account_id, group_id)
        );

        CREATE INDEX IF NOT EXISTS idx_account_groups_group ON account_groups(group_id);
        "#,
    )
}

/// v2 — additive column migrations for databases created before v1's schema
/// included them. On a fresh database these columns already exist from v1, so
/// every check is a no-op. Kept idempotent for safety.
fn v2_add_columns(conn: &Connection) -> rusqlite::Result<()> {
    if !has_column(conn, "accounts", "archived_at")? {
        conn.execute_batch("ALTER TABLE accounts ADD COLUMN archived_at TEXT")?;
    }
    if !has_column(conn, "tag_rules", "filter_type")? {
        conn.execute_batch(
            "ALTER TABLE tag_rules ADD COLUMN filter_type TEXT NOT NULL DEFAULT 'tag'",
        )?;
    }
    if !has_column(conn, "tag_rules", "group_id")? {
        conn.execute_batch("ALTER TABLE tag_rules ADD COLUMN group_id TEXT")?;
    }
    Ok(())
}

fn has_column(conn: &Connection, table: &str, column: &str) -> rusqlite::Result<bool> {
    // Table names come from this module only — never from user input.
    let sql = format!("PRAGMA table_info({table})");
    let mut stmt = conn.prepare(&sql)?;
    let names = stmt.query_map([], |row| row.get::<_, String>(1))?;
    for name in names {
        if name? == column {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Apply any migrations the database hasn't seen yet, in order, then record the
/// new version. Runs inside a transaction so a failed migration leaves the
/// version untouched and the DB in its prior state.
pub fn migrate(conn: &mut Connection) -> rusqlite::Result<()> {
    let current: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;

    if current >= LATEST_SCHEMA_VERSION {
        return Ok(());
    }

    {
        let tx = conn.transaction()?;
        for version in current..LATEST_SCHEMA_VERSION {
            match version {
                0 => v1_initial_schema(&tx)?,
                1 => v2_add_columns(&tx)?,
                _ => unreachable!("migration index out of range"),
            }
        }
        tx.commit()?;
    }

    // PRAGMA user_version can't be parameterised — value is a trusted constant.
    conn.pragma_update(None, "user_version", LATEST_SCHEMA_VERSION)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fresh_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        conn
    }

    fn user_version(conn: &Connection) -> i64 {
        conn.query_row("PRAGMA user_version", [], |row| row.get(0))
            .unwrap()
    }

    fn columns(conn: &Connection, table: &str) -> Vec<String> {
        let mut stmt = conn
            .prepare(&format!("PRAGMA table_info({table})"))
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(1))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect()
    }

    fn table_names(conn: &Connection) -> Vec<String> {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table'")
            .unwrap();
        stmt.query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .filter_map(|r| r.ok())
            .collect()
    }

    #[test]
    fn fresh_db_creates_all_core_tables() {
        let conn = fresh_db();
        let names = table_names(&conn);
        for table in [
            "accounts",
            "tag_rules",
            "groups",
            "account_groups",
            "accounts_fts",
        ] {
            assert!(names.contains(&table.to_string()), "missing table {table}");
        }
    }

    #[test]
    fn fresh_db_has_single_create_columns() {
        let conn = fresh_db();
        let rule_cols = columns(&conn, "tag_rules");
        assert!(rule_cols.contains(&"filter_type".to_string()));
        assert!(rule_cols.contains(&"group_id".to_string()));
        assert!(rule_cols.contains(&"last_run_at".to_string()));
        assert!(columns(&conn, "accounts").contains(&"archived_at".to_string()));
    }

    #[test]
    fn fresh_db_records_latest_version() {
        let conn = fresh_db();
        assert_eq!(user_version(&conn), LATEST_SCHEMA_VERSION);
    }

    #[test]
    fn filter_type_check_constraint_is_enforced() {
        let conn = fresh_db();
        let result = conn.execute(
            "INSERT INTO tag_rules (id, filter_type, from_status, to_status, trigger, trigger_value) \
             VALUES ('x', 'bogus', 'active', 'dead', 'after_days', 1)",
            [],
        );
        assert!(result.is_err());
    }

    #[test]
    fn migrate_is_idempotent() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrate(&mut conn).unwrap();
        let before = {
            let mut n = table_names(&conn);
            n.sort();
            n
        };

        migrate(&mut conn).unwrap();
        let mut after = table_names(&conn);
        after.sort();
        assert_eq!(before, after);
        assert_eq!(user_version(&conn), LATEST_SCHEMA_VERSION);
    }

    /// Seeds a database shaped like a real shipped v1.0.x install: tables
    /// exist, user_version is 0, tag_rules lacks filter_type/group_id and
    /// accounts lacks archived_at, with pre-existing user data.
    fn seed_legacy_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            r#"
            CREATE TABLE accounts (
              id TEXT PRIMARY KEY, email TEXT NOT NULL, password TEXT NOT NULL DEFAULT '',
              provider TEXT NOT NULL DEFAULT 'gmail', notes TEXT NOT NULL DEFAULT '',
              tags TEXT NOT NULL DEFAULT '[]', status TEXT NOT NULL DEFAULT 'active',
              created_at TEXT NOT NULL DEFAULT (datetime('now')),
              updated_at TEXT NOT NULL DEFAULT (datetime('now')),
              last_used_at TEXT
            );
            CREATE TABLE tag_rules (
              id TEXT PRIMARY KEY, tag TEXT NOT NULL, from_status TEXT NOT NULL,
              to_status TEXT NOT NULL, trigger TEXT NOT NULL, trigger_value INTEGER NOT NULL,
              enabled INTEGER NOT NULL DEFAULT 1,
              created_at TEXT NOT NULL DEFAULT (datetime('now')),
              updated_at TEXT NOT NULL DEFAULT (datetime('now')), last_run_at TEXT
            );
            INSERT INTO accounts (id, email) VALUES ('acc-1', 'legacy@example.com');
            INSERT INTO tag_rules (id, tag, from_status, to_status, trigger, trigger_value)
            VALUES ('rule-1', 'vip', 'active', 'dead', 'after_days', 30);
            "#,
        )
        .unwrap();
        conn
    }

    #[test]
    fn legacy_db_upgrade_preserves_data() {
        let mut conn = seed_legacy_db();
        // Preconditions: old shape, version 0.
        assert!(!columns(&conn, "tag_rules").contains(&"filter_type".to_string()));
        assert_eq!(user_version(&conn), 0);

        migrate(&mut conn).unwrap();

        let rule_cols = columns(&conn, "tag_rules");
        assert!(rule_cols.contains(&"filter_type".to_string()));
        assert!(rule_cols.contains(&"group_id".to_string()));
        assert!(columns(&conn, "accounts").contains(&"archived_at".to_string()));
        assert_eq!(user_version(&conn), LATEST_SCHEMA_VERSION);

        // Existing rows preserved; migrated columns get their defaults.
        let email: String = conn
            .query_row("SELECT email FROM accounts WHERE id = 'acc-1'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(email, "legacy@example.com");
        let filter_type: String = conn
            .query_row(
                "SELECT filter_type FROM tag_rules WHERE id = 'rule-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(filter_type, "tag");
    }

    #[test]
    fn fts5_mirror_stays_in_sync() {
        let conn = fresh_db();
        conn.execute(
            "INSERT INTO accounts (id, email, password, provider, notes, tags, status, created_at, updated_at) \
             VALUES ('a1', 'findme@example.com', '', 'gmail', 'note', '[]', 'active', '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z')",
            [],
        )
        .unwrap();
        let hits: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM accounts_fts WHERE accounts_fts MATCH '\"findme\"*'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(hits, 1);

        // UPDATE trigger re-indexes.
        conn.execute(
            "UPDATE accounts SET email = 'changed@example.com' WHERE id = 'a1'",
            [],
        )
        .unwrap();
        let stale: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM accounts_fts WHERE accounts_fts MATCH '\"findme\"*'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stale, 0);
    }
}
