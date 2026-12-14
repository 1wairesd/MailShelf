//! Account repository — port of `electron/database/accounts.ts`.

use rusqlite::{params, Connection};

use crate::crypto::{CryptoProvider, DecryptOutcome};
use crate::error::{AppError, Result};
use crate::models::{
    Account, AccountFilters, AccountStats, AccountStatus, CreateAccountInput, ExportAccount,
    RevealPasswordResult, SortField, SortOrder, TagsAndCounts, UpdateAccountInput,
};

use super::{chunked, utc_now_iso, MAX_PARAMS_PER_CHUNK};

// ─── Row mapping ──────────────────────────────────────────────────────────────

#[derive(Clone)]
struct AccountRow {
    id: String,
    email: String,
    password: String,
    provider: String,
    notes: String,
    tags: String,
    status: String,
    created_at: String,
    updated_at: String,
    last_used_at: Option<String>,
    archived_at: Option<String>,
}

impl AccountRow {
    fn from_row(row: &rusqlite::Row) -> rusqlite::Result<Self> {
        Ok(AccountRow {
            id: row.get("id")?,
            email: row.get("email")?,
            // Older rows can hold NULL despite the NOT NULL constraint.
            password: row
                .get::<_, Option<String>>("password")?
                .unwrap_or_default(),
            provider: row.get("provider")?,
            notes: row.get("notes")?,
            tags: row.get("tags")?,
            status: row.get("status")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
            last_used_at: row.get("last_used_at")?,
            archived_at: row.get("archived_at")?,
        })
    }

    /// Map a row to the UI-facing [`Account`]. The stored password is NEVER
    /// decrypted here — only `has_password` is exposed. Decryption happens on
    /// demand in [`AccountRepository::reveal_password`], so list/detail
    /// payloads never carry plaintext secrets.
    fn into_account(self) -> Result<Account> {
        let tags: Vec<String> = serde_json::from_str(&self.tags).unwrap_or_default();
        let status = AccountStatus::parse(&self.status).ok_or_else(|| {
            AppError::validation(format!("Unknown status in DB: {}", self.status))
        })?;
        Ok(Account {
            id: self.id,
            email: self.email,
            has_password: !self.password.is_empty(),
            provider: self.provider,
            notes: self.notes,
            tags,
            status,
            created_at: self.created_at,
            updated_at: self.updated_at,
            last_used_at: self.last_used_at,
            archived_at: self.archived_at,
        })
    }

    /// Map a row to the export-only [`ExportAccount`], decrypting the stored
    /// password. Used exclusively by the explicit export action. A record that
    /// cannot be decrypt contributes an empty password to the backup rather
    /// than aborting the whole export (parity with the Electron version).
    fn into_export(self, crypto: &dyn CryptoProvider) -> Result<ExportAccount> {
        let tags: Vec<String> = serde_json::from_str(&self.tags).unwrap_or_default();
        let status = AccountStatus::parse(&self.status).ok_or_else(|| {
            AppError::validation(format!("Unknown status in DB: {}", self.status))
        })?;
        let password = match crypto.decrypt(Some(&self.password))? {
            DecryptOutcome::Value(v) => v,
            DecryptOutcome::Absent | DecryptOutcome::Unreadable => String::new(),
        };
        Ok(ExportAccount {
            id: self.id,
            email: self.email,
            password,
            provider: self.provider,
            notes: self.notes,
            tags,
            status,
            created_at: self.created_at,
            updated_at: self.updated_at,
            last_used_at: self.last_used_at,
            archived_at: self.archived_at,
        })
    }
}

// ─── Repository ───────────────────────────────────────────────────────────────

pub struct AccountRepository;

impl AccountRepository {
    pub fn get_all(conn: &Connection, filters: &AccountFilters) -> Result<Vec<Account>> {
        let sort_by = filters.sort_by.unwrap_or(SortField::CreatedAt);
        let sort_order = filters.sort_order.unwrap_or(SortOrder::Desc);

        // Whitelisted sort fields prevent SQL injection through ORDER BY.
        let conditions = build_conditions(filters);
        let params: Vec<String> = condition_params(&conditions, filters);

        let mut rows: Vec<AccountRow> = match filters.search.as_deref() {
            Some(search) if !search.trim().is_empty() => {
                Self::search_accounts(conn, search, &conditions, &params, sort_by, sort_order)?
            }
            _ => Self::plain_query(conn, &conditions, &params, sort_by, sort_order)?,
        };

        // Tag filter is post-processed since tags are stored as JSON.
        if let Some(tags) = &filters.tags {
            if !tags.is_empty() {
                rows.retain(|row| {
                    let parsed: Vec<String> = serde_json::from_str(&row.tags).unwrap_or_default();
                    tags.iter().all(|t| parsed.iter().any(|pt| pt == t))
                });
            }
        }

        rows.into_iter().map(|row| row.into_account()).collect()
    }

    fn plain_query(
        conn: &Connection,
        conditions: &[&str],
        params: &[String],
        sort_by: SortField,
        sort_order: SortOrder,
    ) -> Result<Vec<AccountRow>> {
        let where_clause = if conditions.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", conditions.join(" AND "))
        };
        let sql = format!(
            "SELECT * FROM accounts a {where_clause} ORDER BY {} {}",
            sort_by.column(),
            sort_order.as_sql()
        );
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt
            .query_map(param_refs(params).as_slice(), AccountRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    fn search_accounts(
        conn: &Connection,
        search: &str,
        conditions: &[&str],
        params: &[String],
        sort_by: SortField,
        sort_order: SortOrder,
    ) -> Result<Vec<AccountRow>> {
        // ── FTS5 attempt ──────────────────────────────────────────────────────
        let tokens: Vec<&str> = search
            .split_whitespace()
            .filter(|t| !t.is_empty())
            .collect();
        let mut rows: Vec<AccountRow> = Vec::new();

        if !tokens.is_empty() {
            let fts_query: Vec<String> = tokens
                .iter()
                .map(|t| {
                    // Strip FTS5 special characters, then prefix-match each token.
                    let clean: String = t
                        .chars()
                        .filter(|c| !matches!(c, '"' | '*' | '^' | '('))
                        .collect();
                    format!("\"{clean}\"*")
                })
                .collect();
            let fts_q = fts_query.join(" OR ");
            let and_clause = if conditions.is_empty() {
                String::new()
            } else {
                format!("AND {}", conditions.join(" AND "))
            };
            let sql = format!(
                "SELECT a.* FROM accounts a \
                 INNER JOIN accounts_fts fts ON a.id = fts.id \
                 WHERE accounts_fts MATCH ? {and_clause} \
                 ORDER BY a.{} {}",
                sort_by.column(),
                sort_order.as_sql()
            );

            let mut args: Vec<String> = Vec::with_capacity(params.len() + 1);
            args.push(fts_q);
            args.extend_from_slice(params);

            // FTS query can fail on pathological input — fall through to LIKE,
            // exactly like the Electron version.
            if let Ok(mut stmt) = conn.prepare(&sql) {
                if let Ok(mapped) =
                    stmt.query_map(param_refs(&args).as_slice(), AccountRow::from_row)
                {
                    rows = mapped
                        .collect::<rusqlite::Result<Vec<_>>>()
                        .unwrap_or_default();
                }
            }
        }

        // ── LIKE fallback ─────────────────────────────────────────────────────
        if rows.is_empty() {
            let escaped = search.trim().replace('%', "\\%").replace('_', "\\_");
            let like_pattern = format!("%{escaped}%");
            let mut like_conditions: Vec<&str> = conditions.to_vec();
            like_conditions.push(
                "(a.email LIKE ? ESCAPE '\\' OR a.notes LIKE ? ESCAPE '\\' OR a.tags LIKE ? ESCAPE '\\')",
            );
            let sql = format!(
                "SELECT * FROM accounts a WHERE {} ORDER BY {} {}",
                like_conditions.join(" AND "),
                sort_by.column(),
                sort_order.as_sql()
            );
            let mut args: Vec<String> = params.to_vec();
            args.extend_from_slice(&[like_pattern.clone(), like_pattern.clone(), like_pattern]);

            let mut stmt = conn.prepare(&sql)?;
            rows = stmt
                .query_map(param_refs(&args).as_slice(), AccountRow::from_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?;
        }

        Ok(rows)
    }

    pub fn get_by_id(conn: &Connection, id: &str) -> Result<Option<Account>> {
        let row = conn
            .query_row(
                "SELECT * FROM accounts WHERE id = ?1",
                params![id],
                AccountRow::from_row,
            )
            .ok();
        match row {
            Some(row) => Ok(Some(row.into_account()?)),
            None => Ok(None),
        }
    }

    pub fn create(
        conn: &Connection,
        crypto: &dyn CryptoProvider,
        input: &CreateAccountInput,
    ) -> Result<Account> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = utc_now_iso();
        let password = crypto
            .encrypt(input.password.as_deref().unwrap_or(""))?
            .unwrap_or_default();
        let tags = serde_json::to_string(input.tags.as_deref().unwrap_or(&[]))?;

        conn.execute(
            "INSERT INTO accounts (id, email, password, provider, notes, tags, status, created_at, updated_at, archived_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL)",
            params![
                id,
                input.email.trim().to_lowercase(),
                password,
                input.provider.as_deref().unwrap_or("gmail"),
                input.notes.as_deref().unwrap_or(""),
                tags,
                input.status.unwrap_or(AccountStatus::Active).as_str(),
                now,
                now,
            ],
        )?;

        Ok(Self::get_by_id(conn, &id)?.expect("just-created account"))
    }

    /// Decrypt and return a single account's password on explicit user request.
    ///
    /// This is the ONLY path that hands a plaintext password to the frontend,
    /// and it is never called for list/detail payloads. The returned state
    /// distinguishes a recovered value from "absent" and "unreadable" so the UI
    /// can tell the user apart without ever overwriting the stored ciphertext.
    pub fn reveal_password(
        conn: &Connection,
        crypto: &dyn CryptoProvider,
        id: &str,
    ) -> Result<RevealPasswordResult> {
        let stored: Option<String> = conn
            .query_row(
                "SELECT password FROM accounts WHERE id = ?1",
                params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .ok()
            .flatten();
        // A missing account behaves like "no password to reveal".
        let Some(stored) = stored else {
            return Ok(RevealPasswordResult {
                state: "absent",
                password: None,
            });
        };
        match crypto.decrypt(Some(&stored))? {
            DecryptOutcome::Value(v) => Ok(RevealPasswordResult {
                state: "value",
                password: Some(v),
            }),
            DecryptOutcome::Absent => Ok(RevealPasswordResult {
                state: "absent",
                password: None,
            }),
            DecryptOutcome::Unreadable => Ok(RevealPasswordResult {
                state: "unreadable",
                password: None,
            }),
        }
    }

    /// Duplicate an account, preserving the stored ciphertext verbatim.
    ///
    /// Implemented as INSERT ... SELECT so the password is copied byte-for-byte
    /// — it is never decrypted or re-encrypted, which avoids any chance of
    /// overwriting good ciphertext with an empty value.
    pub fn duplicate(conn: &Connection, id: &str) -> Result<Option<Account>> {
        let new_id = uuid::Uuid::new_v4().to_string();
        let now = utc_now_iso();
        let changes = conn.execute(
            "INSERT INTO accounts \
             (id, email, password, provider, notes, tags, status, created_at, updated_at, last_used_at, archived_at) \
             SELECT ?1, 'copy-' || email, password, provider, notes, tags, status, ?2, ?2, last_used_at, archived_at \
             FROM accounts WHERE id = ?3",
            params![new_id, now, id],
        )?;
        if changes == 0 {
            return Ok(None);
        }
        Self::get_by_id(conn, &new_id)
    }

    pub fn update(
        conn: &Connection,
        crypto: &dyn CryptoProvider,
        id: &str,
        input: &UpdateAccountInput,
    ) -> Result<Option<Account>> {
        // Read the RAW row so the stored ciphertext can be preserved verbatim
        // when the caller doesn't supply a password. Decrypting and re-encrypting
        // on every update (the old behaviour) would overwrite the real ciphertext
        // with '' whenever a decrypt failed, destroying the password.
        let existing_row = match conn.query_row(
            "SELECT * FROM accounts WHERE id = ?1",
            params![id],
            AccountRow::from_row,
        ) {
            Ok(row) => row,
            Err(rusqlite::Error::QueryReturnedNoRows) => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let raw_password = existing_row.password.clone();
        let existing = existing_row.into_account()?;

        let now = utc_now_iso();
        let new_status = input.status.unwrap_or(existing.status);

        let archived_at: Option<String> = match &input.archived_at {
            Some(value) => value.clone(),
            None => {
                if new_status == AccountStatus::Archived
                    && existing.status != AccountStatus::Archived
                {
                    Some(now.clone())
                } else if new_status != AccountStatus::Archived
                    && existing.status == AccountStatus::Archived
                {
                    None
                } else {
                    existing.archived_at.clone()
                }
            }
        };

        let email = input
            .email
            .as_ref()
            .map(|e| e.trim().to_lowercase())
            .unwrap_or(existing.email);
        // Password tri-state: absent → keep the stored ciphertext untouched;
        // Some("") → clear; Some(value) → encrypt the new plaintext.
        let password = match &input.password {
            None => raw_password,
            Some(p) if p.is_empty() => String::new(),
            Some(p) => crypto.encrypt(p)?.unwrap_or_default(),
        };
        let provider = input.provider.clone().unwrap_or(existing.provider);
        let notes = input.notes.clone().unwrap_or(existing.notes);
        let tags_json = match &input.tags {
            Some(t) => serde_json::to_string(t)?,
            None => serde_json::to_string(&existing.tags)?,
        };
        let last_used_at = match &input.last_used_at {
            Some(value) => value.clone(),
            None => existing.last_used_at.clone(),
        };

        conn.execute(
            "UPDATE accounts SET email = ?1, password = ?2, provider = ?3, notes = ?4, tags = ?5, \
             status = ?6, updated_at = ?7, last_used_at = ?8, archived_at = ?9 WHERE id = ?10",
            params![
                email,
                password,
                provider,
                notes,
                tags_json,
                new_status.as_str(),
                now,
                last_used_at,
                archived_at,
                id,
            ],
        )?;

        Self::get_by_id(conn, id)
    }

    pub fn delete(conn: &Connection, id: &str) -> Result<bool> {
        let changes = conn.execute("DELETE FROM accounts WHERE id = ?1", params![id])?;
        Ok(changes > 0)
    }

    pub fn bulk_delete(conn: &Connection, ids: &[String]) -> Result<u32> {
        if ids.is_empty() {
            return Ok(0);
        }
        let mut total = 0u32;
        for chunk in chunked(ids, MAX_PARAMS_PER_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("DELETE FROM accounts WHERE id IN ({placeholders})");
            total += conn.execute(&sql, param_refs(&chunk).as_slice())? as u32;
        }
        Ok(total)
    }

    pub fn bulk_update_status(
        conn: &Connection,
        ids: &[String],
        status: AccountStatus,
    ) -> Result<u32> {
        if ids.is_empty() {
            return Ok(0);
        }
        let now = utc_now_iso();
        let mut total = 0u32;
        for chunk in chunked(ids, MAX_PARAMS_PER_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!(
                "UPDATE accounts SET status = ?1, updated_at = ?2 WHERE id IN ({placeholders})"
            );
            // First two params are fixed, the rest are the chunk ids.
            let mut args: Vec<String> = vec![status.as_str().to_string(), now.clone()];
            args.extend_from_slice(&chunk);
            total += conn.execute(&sql, param_refs(&args).as_slice())? as u32;
        }
        Ok(total)
    }

    /// Add or remove a tag from multiple accounts atomically.
    /// mode='add' — appends the tag if not already present;
    /// mode='remove' — removes the tag if present.
    pub fn bulk_update_tag(
        conn: &mut Connection,
        ids: &[String],
        tag: &str,
        mode: TagMode,
    ) -> Result<u32> {
        if ids.is_empty() {
            return Ok(0);
        }

        let tx = conn.transaction()?;
        let now = utc_now_iso();
        let mut count = 0u32;

        for chunk in chunked(ids, MAX_PARAMS_PER_CHUNK) {
            let placeholders = vec!["?"; chunk.len()].join(", ");
            let sql = format!("SELECT id, tags FROM accounts WHERE id IN ({placeholders})");
            let mut stmt = tx.prepare(&sql)?;
            let rows = stmt
                .query_map(param_refs(&chunk).as_slice(), |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;

            for (id, tags_json) in rows {
                let mut tags: Vec<String> = serde_json::from_str(&tags_json).unwrap_or_default();
                let original_len = tags.len();
                match mode {
                    TagMode::Add => {
                        if !tags.iter().any(|t| t == tag) {
                            tags.push(tag.to_string());
                        }
                    }
                    TagMode::Remove => tags.retain(|t| t != tag),
                }
                if tags.len() != original_len {
                    tx.execute(
                        "UPDATE accounts SET tags = ?1, updated_at = ?2 WHERE id = ?3",
                        params![serde_json::to_string(&tags)?, now, id],
                    )?;
                    count += 1;
                }
            }
        }

        tx.commit()?;
        Ok(count)
    }

    pub fn get_stats(conn: &Connection) -> Result<AccountStats> {
        let mut stats = AccountStats {
            total: 0,
            active: 0,
            exhausted: 0,
            waiting_reset: 0,
            dead: 0,
            archived: 0,
        };

        let mut stmt =
            conn.prepare("SELECT status, COUNT(*) as count FROM accounts GROUP BY status")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)?))
        })?;

        for row in rows {
            let (status, count) = row?;
            stats.total += count.max(0) as u32;
            match AccountStatus::parse(&status) {
                Some(AccountStatus::Active) => stats.active += count.max(0) as u32,
                Some(AccountStatus::Exhausted) => stats.exhausted += count.max(0) as u32,
                Some(AccountStatus::WaitingReset) => stats.waiting_reset += count.max(0) as u32,
                Some(AccountStatus::Dead) => stats.dead += count.max(0) as u32,
                Some(AccountStatus::Archived) => stats.archived += count.max(0) as u32,
                None => {}
            }
        }

        Ok(stats)
    }

    /// Returns both the tags list and tag counts in a single table scan.
    pub fn get_tags_and_counts(conn: &Connection) -> Result<TagsAndCounts> {
        let mut counts: std::collections::HashMap<String, u32> = Default::default();
        let mut stmt = conn.prepare("SELECT tags FROM accounts")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;

        for tags_json in rows {
            if let Ok(tags) = serde_json::from_str::<Vec<String>>(&tags_json?) {
                for tag in tags {
                    *counts.entry(tag).or_insert(0) += 1;
                }
            }
        }

        let mut all_tags: Vec<String> = counts.keys().cloned().collect();
        all_tags.sort();
        Ok(TagsAndCounts {
            all_tags,
            tag_counts: counts,
        })
    }

    pub fn export_all(
        conn: &Connection,
        crypto: &dyn CryptoProvider,
    ) -> Result<Vec<ExportAccount>> {
        let mut stmt = conn.prepare("SELECT * FROM accounts ORDER BY created_at DESC")?;
        let rows = stmt
            .query_map([], AccountRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|row| row.into_export(crypto))
            .collect()
    }

    pub fn export_csv(conn: &Connection, crypto: &dyn CryptoProvider) -> Result<(String, u32)> {
        let accounts = Self::export_all(conn, crypto)?;
        let headers = [
            "id",
            "email",
            "password",
            "provider",
            "status",
            "tags",
            "notes",
            "created_at",
            "updated_at",
            "last_used_at",
            "archived_at",
        ];
        let rows: Vec<String> = accounts
            .iter()
            .map(|a| {
                [
                    a.id.clone(),
                    a.email.clone(),
                    a.password.clone(),
                    a.provider.clone(),
                    a.status.as_str().to_string(),
                    a.tags.join(";"),
                    a.notes.clone(),
                    a.created_at.clone(),
                    a.updated_at.clone(),
                    a.last_used_at.clone().unwrap_or_default(),
                    a.archived_at.clone().unwrap_or_default(),
                ]
                .iter()
                .map(|v| csv_escape(v))
                .collect::<Vec<_>>()
                .join(",")
            })
            .collect();

        let mut csv = headers.join(",");
        csv.push('\n');
        csv.push_str(&rows.join("\n"));
        Ok((csv, accounts.len() as u32))
    }

    /// Import validated accounts in a single transaction. IDs are always
    /// regenerated — the import source is never trusted.
    pub fn import(
        conn: &mut Connection,
        crypto: &dyn CryptoProvider,
        accounts: &[CreateAccountInput],
    ) -> Result<u32> {
        let tx = conn.transaction()?;
        let now = utc_now_iso();

        {
            let mut stmt = tx.prepare(
                "INSERT OR REPLACE INTO accounts \
                 (id, email, password, provider, notes, tags, status, created_at, updated_at, last_used_at, archived_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, NULL, NULL)",
            )?;
            for account in accounts {
                let id = uuid::Uuid::new_v4().to_string();
                let password = crypto
                    .encrypt(account.password.as_deref().unwrap_or(""))?
                    .unwrap_or_default();
                let tags = serde_json::to_string(account.tags.as_deref().unwrap_or(&[]))?;
                stmt.execute(params![
                    id,
                    account.email.trim().to_lowercase(),
                    password,
                    account.provider.as_deref().unwrap_or("gmail"),
                    account.notes.as_deref().unwrap_or(""),
                    tags,
                    account.status.unwrap_or(AccountStatus::Active).as_str(),
                    now,
                    now,
                ])?;
            }
        }

        tx.commit()?;
        Ok(accounts.len() as u32)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TagMode {
    Add,
    Remove,
}

/// Build the WHERE fragments from validated filter values.
fn build_conditions(filters: &AccountFilters) -> Vec<&'static str> {
    let mut conditions = Vec::new();
    // Status/provider/group presence is checked by the caller-provided values;
    // empty strings are treated as "no filter" exactly like the TS version.
    if filters
        .status
        .as_deref()
        .is_some_and(|s| AccountStatus::parse(s).is_some())
    {
        conditions.push("a.status = ?");
    }
    if filters.provider.as_deref().is_some_and(|p| !p.is_empty()) {
        conditions.push("a.provider = ?");
    }
    if filters.group_id.as_deref().is_some_and(|g| !g.is_empty()) {
        conditions.push("a.id IN (SELECT account_id FROM account_groups WHERE group_id = ?)");
    }
    conditions
}

/// Bound values matching the order produced by `build_conditions`.
fn condition_params(conditions: &[&str], filters: &AccountFilters) -> Vec<String> {
    let mut params = Vec::new();
    for condition in conditions {
        if *condition == "a.status = ?" {
            if let Some(s) = filters.status.as_deref() {
                params.push(s.to_string());
            }
        } else if *condition == "a.provider = ?" {
            if let Some(p) = filters.provider.as_deref() {
                params.push(p.to_string());
            }
        } else if condition.contains("account_groups") {
            if let Some(g) = filters.group_id.as_deref() {
                params.push(g.to_string());
            }
        }
    }
    params
}

/// CSV cell escaping with formula-injection protection: values that a
/// spreadsheet would interpret as a formula (=, +, -, @, tab, CR) are quoted
/// and prefixed with a single quote.
fn csv_escape(value: &str) -> String {
    let needs_formula_guard = value
        .chars()
        .next()
        .is_some_and(|c| matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r'));
    let value = if needs_formula_guard {
        format!("'{value}")
    } else {
        value.to_string()
    };

    if value.contains(',') || value.contains('"') || value.contains('\n') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

/// Helper: adapt a slice of owned strings into the `&[&dyn ToSql]` shape
/// rusqlite expects for parameter binding.
fn param_refs(values: &[String]) -> Vec<&(dyn rusqlite::types::ToSql + '_)> {
    let mut out: Vec<&(dyn rusqlite::types::ToSql + '_)> = Vec::with_capacity(values.len());
    for value in values {
        out.push(value);
    }
    out
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use crate::crypto::CryptoStore;
    use crate::models::{AccountFilters, AccountStatus, CreateAccountInput, SortField, SortOrder};

    use super::{super::migrations, AccountRepository, TagMode};

    fn test_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        migrations::migrate(&mut conn).unwrap();
        conn
    }

    fn crypto() -> CryptoStore {
        CryptoStore::new_for_test([9u8; 32])
    }

    fn input(email: &str, password: Option<&str>, tags: &[&str]) -> CreateAccountInput {
        CreateAccountInput {
            email: email.to_string(),
            password: password.map(str::to_string),
            provider: None,
            notes: None,
            tags: Some(tags.iter().map(|t| t.to_string()).collect()),
            status: None,
        }
    }

    // ─── CRUD ──────────────────────────────────────────────────────────────

    #[test]
    fn create_persists_and_password_is_revealed_on_demand() {
        let conn = test_db();
        let account = AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", Some("hunter2"), &[]),
        )
        .unwrap();
        assert!(!account.id.is_empty());
        assert!(account.has_password);

        // The list/detail model exposes only has_password — never the secret.
        let loaded = AccountRepository::get_by_id(&conn, &account.id)
            .unwrap()
            .unwrap();
        assert!(loaded.has_password);
        assert_eq!(loaded.email, "a@example.com");

        // The plaintext is recoverable only through the explicit reveal path.
        let revealed = AccountRepository::reveal_password(&conn, &crypto(), &account.id).unwrap();
        assert_eq!(revealed.state, "value");
        assert_eq!(revealed.password.as_deref(), Some("hunter2"));
    }

    #[test]
    fn password_is_encrypted_at_rest() {
        let conn = test_db();
        AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", Some("hunter2"), &[]),
        )
        .unwrap();
        let stored: String = conn
            .query_row("SELECT password FROM accounts", [], |r| r.get(0))
            .unwrap();
        // iv:tag:ct wire format, never the plaintext.
        assert_eq!(stored.split(':').count(), 3);
        assert!(!stored.contains("hunter2"));
    }

    #[test]
    fn absent_password_stores_empty_string() {
        let conn = test_db();
        let account =
            AccountRepository::create(&conn, &crypto(), &input("a@example.com", None, &[]))
                .unwrap();
        let stored: String = conn
            .query_row("SELECT password FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, "");
        let loaded = AccountRepository::get_by_id(&conn, &account.id)
            .unwrap()
            .unwrap();
        assert!(!loaded.has_password);
        let revealed = AccountRepository::reveal_password(&conn, &crypto(), &account.id).unwrap();
        assert_eq!(revealed.state, "absent");
        assert_eq!(revealed.password, None);
    }

    #[test]
    fn email_is_trimmed_and_lowercased() {
        let conn = test_db();
        let account =
            AccountRepository::create(&conn, &crypto(), &input("  MIXED@Example.COM ", None, &[]))
                .unwrap();
        assert_eq!(account.email, "mixed@example.com");
    }

    #[test]
    fn update_overwrites_supplied_fields() {
        let conn = test_db();
        let account = AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", Some("pw"), &["x"]),
        )
        .unwrap();

        let updated = AccountRepository::update(
            &conn,
            &crypto(),
            &account.id,
            &crate::models::UpdateAccountInput {
                email: Some("new@example.com".to_string()),
                password: Some("newpw".to_string()),
                tags: Some(vec!["y".to_string()]),
                ..Default::default()
            },
        )
        .unwrap()
        .unwrap();

        assert_eq!(updated.email, "new@example.com");
        assert!(updated.has_password);
        assert_eq!(updated.tags, vec!["y".to_string()]);
        let revealed = AccountRepository::reveal_password(&conn, &crypto(), &account.id).unwrap();
        assert_eq!(revealed.password.as_deref(), Some("newpw"));
    }

    #[test]
    fn update_missing_returns_none() {
        let conn = test_db();
        let result =
            AccountRepository::update(&conn, &crypto(), "nope", &Default::default()).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn update_without_password_preserves_stored_ciphertext() {
        let conn = test_db();
        let account = AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", Some("secret"), &[]),
        )
        .unwrap();
        let before: String = conn
            .query_row("SELECT password FROM accounts", [], |r| r.get(0))
            .unwrap();

        // Update only the email — the password must not be re-encrypted or cleared.
        AccountRepository::update(
            &conn,
            &crypto(),
            &account.id,
            &crate::models::UpdateAccountInput {
                email: Some("b@example.com".to_string()),
                ..Default::default()
            },
        )
        .unwrap();

        let after: String = conn
            .query_row("SELECT password FROM accounts", [], |r| r.get(0))
            .unwrap();
        // Raw ciphertext is byte-identical — no data-loss window.
        assert_eq!(before, after);
        let revealed = AccountRepository::reveal_password(&conn, &crypto(), &account.id).unwrap();
        assert_eq!(revealed.password.as_deref(), Some("secret"));
    }

    #[test]
    fn update_with_empty_password_clears_it() {
        let conn = test_db();
        let account = AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", Some("secret"), &[]),
        )
        .unwrap();

        AccountRepository::update(
            &conn,
            &crypto(),
            &account.id,
            &crate::models::UpdateAccountInput {
                password: Some(String::new()),
                ..Default::default()
            },
        )
        .unwrap();

        let stored: String = conn
            .query_row("SELECT password FROM accounts", [], |r| r.get(0))
            .unwrap();
        assert_eq!(stored, "");
        let revealed = AccountRepository::reveal_password(&conn, &crypto(), &account.id).unwrap();
        assert_eq!(revealed.state, "absent");
    }

    #[test]
    fn duplicate_copies_account_preserving_ciphertext() {
        let conn = test_db();
        let account = AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", Some("secret"), &["vip"]),
        )
        .unwrap();
        let original_cipher: String = conn
            .query_row("SELECT password FROM accounts", [], |r| r.get(0))
            .unwrap();

        let copy = AccountRepository::duplicate(&conn, &account.id)
            .unwrap()
            .unwrap();
        assert_eq!(copy.email, "copy-a@example.com");
        assert!(copy.has_password);

        let copy_cipher: String = conn
            .query_row(
                "SELECT password FROM accounts WHERE id = ?1",
                [&copy.id],
                |r| r.get(0),
            )
            .unwrap();
        // Ciphertext copied verbatim (same IV/tag/ct), proving no re-encryption.
        assert_eq!(original_cipher, copy_cipher);

        let revealed = AccountRepository::reveal_password(&conn, &crypto(), &copy.id).unwrap();
        assert_eq!(revealed.password.as_deref(), Some("secret"));
    }

    #[test]
    fn delete_reports_whether_row_existed() {
        let conn = test_db();
        let account =
            AccountRepository::create(&conn, &crypto(), &input("a@example.com", None, &[]))
                .unwrap();
        assert!(AccountRepository::delete(&conn, &account.id).unwrap());
        assert!(!AccountRepository::delete(&conn, &account.id).unwrap());
    }

    // ─── Bulk operations ──────────────────────────────────────────────────────

    #[test]
    fn bulk_update_status_changes_only_listed_ids() {
        let conn = test_db();
        let a = AccountRepository::create(&conn, &crypto(), &input("a@example.com", None, &[]))
            .unwrap();
        let b = AccountRepository::create(&conn, &crypto(), &input("b@example.com", None, &[]))
            .unwrap();

        let changed = AccountRepository::bulk_update_status(
            &conn,
            std::slice::from_ref(&a.id),
            AccountStatus::Dead,
        )
        .unwrap();
        assert_eq!(changed, 1);
        let status_a: String = conn
            .query_row("SELECT status FROM accounts WHERE id = ?1", [&a.id], |r| {
                r.get(0)
            })
            .unwrap();
        let status_b: String = conn
            .query_row("SELECT status FROM accounts WHERE id = ?1", [&b.id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status_a, "dead");
        assert_eq!(status_b, "active");
    }

    #[test]
    fn bulk_update_tag_add_then_remove() {
        let mut conn = test_db();
        let a = AccountRepository::create(&conn, &crypto(), &input("a@example.com", None, &[]))
            .unwrap();

        let added = AccountRepository::bulk_update_tag(
            &mut conn,
            std::slice::from_ref(&a.id),
            "vip",
            TagMode::Add,
        )
        .unwrap();
        assert_eq!(added, 1);
        let tags: String = conn
            .query_row("SELECT tags FROM accounts WHERE id = ?1", [&a.id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(tags, r#"["vip"]"#);

        // Adding the same tag again is a no-op.
        let again = AccountRepository::bulk_update_tag(
            &mut conn,
            std::slice::from_ref(&a.id),
            "vip",
            TagMode::Add,
        )
        .unwrap();
        assert_eq!(again, 0);

        let removed = AccountRepository::bulk_update_tag(
            &mut conn,
            std::slice::from_ref(&a.id),
            "vip",
            TagMode::Remove,
        )
        .unwrap();
        assert_eq!(removed, 1);
        let tags: String = conn
            .query_row("SELECT tags FROM accounts WHERE id = ?1", [&a.id], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(tags, "[]");
    }

    // ─── Search / filters ────────────────────────────────────────────────────

    #[test]
    fn search_finds_account_by_email_token() {
        let conn = test_db();
        AccountRepository::create(&conn, &crypto(), &input("findme@example.com", None, &[]))
            .unwrap();
        AccountRepository::create(&conn, &crypto(), &input("other@example.com", None, &[]))
            .unwrap();

        let filters = AccountFilters {
            search: Some("findme".to_string()),
            ..Default::default()
        };
        let results = AccountRepository::get_all(&conn, &filters).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].email, "findme@example.com");
    }

    #[test]
    fn filter_by_status_narrows_results() {
        let conn = test_db();
        AccountRepository::create(&conn, &crypto(), &input("a@example.com", None, &[])).unwrap();
        let b = AccountRepository::create(&conn, &crypto(), &input("b@example.com", None, &[]))
            .unwrap();
        AccountRepository::bulk_update_status(&conn, &[b.id], AccountStatus::Dead).unwrap();

        let filters = AccountFilters {
            status: Some("dead".to_string()),
            ..Default::default()
        };
        let results = AccountRepository::get_all(&conn, &filters).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].email, "b@example.com");
    }

    #[test]
    fn sort_by_email_ascending() {
        let conn = test_db();
        AccountRepository::create(&conn, &crypto(), &input("z@example.com", None, &[])).unwrap();
        AccountRepository::create(&conn, &crypto(), &input("a@example.com", None, &[])).unwrap();

        let filters = AccountFilters {
            sort_by: Some(SortField::Email),
            sort_order: Some(SortOrder::Asc),
            ..Default::default()
        };
        let results = AccountRepository::get_all(&conn, &filters).unwrap();
        let emails: Vec<&str> = results.iter().map(|a| a.email.as_str()).collect();
        assert_eq!(emails, vec!["a@example.com", "z@example.com"]);
    }

    // ─── Stats / tags ─────────────────────────────────────────────────────────

    #[test]
    fn stats_counts_each_status() {
        let conn = test_db();
        AccountRepository::create(&conn, &crypto(), &input("a@example.com", None, &[])).unwrap();
        let b = AccountRepository::create(&conn, &crypto(), &input("b@example.com", None, &[]))
            .unwrap();
        AccountRepository::bulk_update_status(&conn, &[b.id], AccountStatus::Archived).unwrap();

        let stats = AccountRepository::get_stats(&conn).unwrap();
        assert_eq!(stats.total, 2);
        assert_eq!(stats.active, 1);
        assert_eq!(stats.archived, 1);
    }

    #[test]
    fn tags_and_counts_aggregates_tags() {
        let conn = test_db();
        AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", None, &["vip", "ops"]),
        )
        .unwrap();
        AccountRepository::create(&conn, &crypto(), &input("b@example.com", None, &["vip"]))
            .unwrap();

        let result = AccountRepository::get_tags_and_counts(&conn).unwrap();
        assert_eq!(result.all_tags, vec!["ops".to_string(), "vip".to_string()]);
        assert_eq!(result.tag_counts["vip"], 2);
        assert_eq!(result.tag_counts["ops"], 1);
    }

    // ─── Import / export ──────────────────────────────────────────────────────

    #[test]
    fn import_regenerates_ids_and_returns_count() {
        let mut conn = test_db();
        let accounts = vec![
            input("a@example.com", Some("pw"), &[]),
            input("b@example.com", Some("pw"), &[]),
        ];
        let count = AccountRepository::import(&mut conn, &crypto(), &accounts).unwrap();
        assert_eq!(count, 2);

        let all = AccountRepository::export_all(&conn, &crypto()).unwrap();
        assert_eq!(all.len(), 2);
        // Passwords survive the round trip.
        assert!(all.iter().all(|a| a.password == "pw"));
    }

    #[test]
    fn export_csv_includes_header_and_rows() {
        let conn = test_db();
        AccountRepository::create(
            &conn,
            &crypto(),
            &input("a@example.com", Some("pw"), &["vip"]),
        )
        .unwrap();
        let (csv, count) = AccountRepository::export_csv(&conn, &crypto()).unwrap();
        assert_eq!(count, 1);
        assert!(csv.starts_with("id,email,password,"));
        assert!(csv.contains("a@example.com"));
        assert!(csv.contains("vip"));
    }

    #[test]
    fn csv_escape_guards_formula_injection() {
        assert_eq!(super::csv_escape("=CMD()"), "'=CMD()");
        assert_eq!(super::csv_escape("+1"), "'+1");
        assert_eq!(super::csv_escape("@x"), "'@x");
        // Plain values are untouched; commas/quotes get quoted.
        assert_eq!(super::csv_escape("plain"), "plain");
        assert_eq!(super::csv_escape("a,b"), "\"a,b\"");
    }
}
