//! Account repository — port of `electron/database/accounts.ts`.

use rusqlite::{params, Connection};

use crate::crypto::CryptoProvider;
use crate::error::{AppError, Result};
use crate::models::{
    Account, AccountFilters, AccountStats, AccountStatus, CreateAccountInput, SortField, SortOrder,
    TagsAndCounts, UpdateAccountInput,
};

use super::{chunked, utc_now_iso, MAX_PARAMS_PER_CHUNK};

// ─── Row mapping ──────────────────────────────────────────────────────────────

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

    fn into_account(self, crypto: &dyn CryptoProvider) -> Result<Account> {
        let tags: Vec<String> = serde_json::from_str(&self.tags).unwrap_or_default();
        let status = AccountStatus::parse(&self.status).ok_or_else(|| {
            AppError::validation(format!("Unknown status in DB: {}", self.status))
        })?;
        Ok(Account {
            id: self.id,
            email: self.email,
            // Decryption failure yields None -> empty string, mirroring the
            // Electron behaviour (never surfaces raw crypto errors as blanks
            // caused by crashes).
            password: crypto.decrypt(Some(&self.password))?.unwrap_or_default(),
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
    pub fn get_all(
        conn: &Connection,
        crypto: &dyn CryptoProvider,
        filters: &AccountFilters,
    ) -> Result<Vec<Account>> {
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

        rows.into_iter()
            .map(|row| row.into_account(crypto))
            .collect()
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

    pub fn get_by_id(
        conn: &Connection,
        crypto: &dyn CryptoProvider,
        id: &str,
    ) -> Result<Option<Account>> {
        let row = conn
            .query_row(
                "SELECT * FROM accounts WHERE id = ?1",
                params![id],
                AccountRow::from_row,
            )
            .ok();
        match row {
            Some(row) => Ok(Some(row.into_account(crypto)?)),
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

        Ok(Self::get_by_id(conn, crypto, &id)?.expect("just-created account"))
    }

    pub fn update(
        conn: &Connection,
        crypto: &dyn CryptoProvider,
        id: &str,
        input: &UpdateAccountInput,
    ) -> Result<Option<Account>> {
        let existing = match Self::get_by_id(conn, crypto, id)? {
            Some(account) => account,
            None => return Ok(None),
        };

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
        // Mirrors the Electron version: the stored password is always
        // re-encrypted (existing value when the caller didn't supply one).
        let password = crypto
            .encrypt(input.password.as_deref().unwrap_or(&existing.password))?
            .unwrap_or_default();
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

        Self::get_by_id(conn, crypto, id)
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

    pub fn export_all(conn: &Connection, crypto: &dyn CryptoProvider) -> Result<Vec<Account>> {
        let mut stmt = conn.prepare("SELECT * FROM accounts ORDER BY created_at DESC")?;
        let rows = stmt
            .query_map([], AccountRow::from_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.into_iter()
            .map(|row| row.into_account(crypto))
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
