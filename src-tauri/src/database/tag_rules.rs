//! Tag rules repository — port of `electron/database/tagRules.ts`.
//!
//! All date arithmetic is done in UTC, matching how timestamps are stored.

use chrono::{DateTime, Datelike, TimeDelta, TimeZone, Utc};
use rusqlite::{params, Connection};

use crate::error::Result;
use crate::models::{
    AccountStatus, CreateTagRuleInput, TagRule, TagRuleFilterType, TagRuleRunResult,
    TagRuleTrigger, UpdateTagRuleInput,
};

use super::accounts::AccountRepository;

// ─── Scheduling helpers ───────────────────────────────────────────────────────

/// Parse a date string from the database.
///
/// SQLite `datetime('now')` returns "2025-01-01 07:00:00" (no T, no Z) which
/// must be treated as UTC — timestamps are stored in UTC everywhere. Strings
/// that already carry a timezone suffix are parsed as-is.
pub fn parse_db_date(s: &str) -> DateTime<Utc> {
    let normalized = if s.ends_with('Z') || has_tz_offset(s) {
        s.to_string()
    } else {
        format!("{}Z", s.replace(' ', "T"))
    };

    DateTime::parse_from_rfc3339(&normalized)
        .map(|dt| dt.with_timezone(&Utc))
        // Values in the DB are written by this app only; a parse failure here
        // is treated as "epoch old" so calendar rules fire conservatively.
        .unwrap_or_else(|_| DateTime::from_timestamp(0, 0).expect("epoch is valid"))
}

fn has_tz_offset(s: &str) -> bool {
    // Matches /[+-]\d{2}:\d{2}$/ — in "...+02:00" the sign sits 6 chars from
    // the end and the colon 3 chars from the end.
    let bytes = s.as_bytes();
    bytes.len() >= 6
        && (bytes[bytes.len() - 6] == b'+' || bytes[bytes.len() - 6] == b'-')
        && bytes[bytes.len() - 5].is_ascii_digit()
        && bytes[bytes.len() - 4].is_ascii_digit()
        && bytes[bytes.len() - 3] == b':'
        && bytes[bytes.len() - 2].is_ascii_digit()
        && bytes[bytes.len() - 1].is_ascii_digit()
}

/// Most recent past UTC midnight (≤ now) where UTC day-of-month === target_day.
/// If today IS target_day in UTC, returns today at UTC 00:00:00.
///
/// Example: now=2025-05-15 UTC, target=1 → 2025-05-01T00:00:00Z
///          now=2025-05-01 UTC, target=20 → 2025-04-20T00:00:00Z
pub fn last_occurrence_day_of_month(now: DateTime<Utc>, target_day: u32) -> DateTime<Utc> {
    let today = now.date_naive();
    let target_day = target_day.max(1);

    if today.day() >= target_day {
        // day() >= target_day guarantees the day exists in this month.
        midnight(today.with_day(target_day).expect("day within month"))
    } else {
        // Day 0 of the current month is the last day of the previous month
        // (same trick as TS `new Date(Date.UTC(y, m, 0))`).
        let prev_month_last = today.with_day(1).expect("day 1 always exists") - TimeDelta::days(1);
        let last_day = prev_month_last.day();
        midnight(
            prev_month_last
                .with_day(target_day.min(last_day))
                .expect("day within previous month"),
        )
    }
}

/// Most recent past UTC midnight (≤ now) where UTC weekday === target_dow
/// (0=Sun…6=Sat). If today IS target_dow in UTC, returns today at 00:00:00.
pub fn last_occurrence_day_of_week(now: DateTime<Utc>, target_dow: u32) -> DateTime<Utc> {
    let dow = now.weekday().num_days_from_sunday();
    let target_dow = target_dow % 7;
    let days_back = (dow + 7 - target_dow) % 7;
    midnight(now.date_naive() - TimeDelta::days(days_back as i64))
}

fn midnight(date: chrono::NaiveDate) -> DateTime<Utc> {
    date.and_hms_opt(0, 0, 0)
        .map(|dt| Utc.from_utc_datetime(&dt))
        .expect("midnight is always a valid UTC time")
}

// ─── Row mapping ──────────────────────────────────────────────────────────────

fn row_to_tag_rule(row: &rusqlite::Row) -> rusqlite::Result<TagRule> {
    let filter_type = match row.get::<_, String>("filter_type")?.as_str() {
        "group" => TagRuleFilterType::Group,
        "all" => TagRuleFilterType::All,
        // Guard for rows created before the filter_type column existed.
        _ => TagRuleFilterType::Tag,
    };
    let trigger_str: String = row.get("trigger")?;
    let trigger = match trigger_str.as_str() {
        "day_of_month" => TagRuleTrigger::DayOfMonth,
        "day_of_week" => TagRuleTrigger::DayOfWeek,
        _ => TagRuleTrigger::AfterDays,
    };
    // CHECK constraints cover trigger; statuses were validated on input.
    let from_status = AccountStatus::parse(&row.get::<_, String>("from_status")?)
        .unwrap_or(AccountStatus::Active);
    let to_status =
        AccountStatus::parse(&row.get::<_, String>("to_status")?).unwrap_or(AccountStatus::Active);

    Ok(TagRule {
        id: row.get("id")?,
        filter_type,
        tag: row.get("tag")?,
        group_id: row.get("group_id")?,
        from_status,
        to_status,
        trigger,
        trigger_value: row.get("trigger_value")?,
        enabled: row.get::<_, i32>("enabled")? == 1,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
        last_run_at: row.get("last_run_at")?,
    })
}

// ─── Repository ───────────────────────────────────────────────────────────────

pub struct TagRulesRepository;

impl TagRulesRepository {
    pub fn get_all(conn: &Connection) -> Result<Vec<TagRule>> {
        let mut stmt = conn.prepare("SELECT * FROM tag_rules ORDER BY created_at ASC")?;
        let rows = stmt
            .query_map([], row_to_tag_rule)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_by_id(conn: &Connection, id: &str) -> Result<Option<TagRule>> {
        let row = conn
            .query_row(
                "SELECT * FROM tag_rules WHERE id = ?1",
                params![id],
                row_to_tag_rule,
            )
            .ok();
        Ok(row)
    }

    pub fn create(conn: &Connection, input: &CreateTagRuleInput) -> Result<TagRule> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = super::utc_now_iso();

        let tag = if input.filter_type == TagRuleFilterType::Tag {
            input.tag.clone().unwrap_or_default()
        } else {
            String::new()
        };
        let group_id = if input.filter_type == TagRuleFilterType::Group {
            input.group_id.clone()
        } else {
            None
        };

        conn.execute(
            "INSERT INTO tag_rules \
             (id, filter_type, tag, group_id, from_status, to_status, trigger, trigger_value, enabled, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                id,
                input.filter_type.as_str(),
                tag,
                group_id,
                input.from_status.as_str(),
                input.to_status.as_str(),
                input.trigger.as_str(),
                input.trigger_value,
                if input.enabled.unwrap_or(true) { 1 } else { 0 },
                now,
                now,
            ],
        )?;

        Ok(Self::get_by_id(conn, &id)?.expect("just-created rule"))
    }

    pub fn update(
        conn: &Connection,
        id: &str,
        input: &UpdateTagRuleInput,
    ) -> Result<Option<TagRule>> {
        let existing = match Self::get_by_id(conn, id)? {
            Some(rule) => rule,
            None => return Ok(None),
        };

        let next_filter_type = input.filter_type.unwrap_or(existing.filter_type);

        // Tri-state field resolution, mirroring the TS logic exactly:
        // explicit value wins; otherwise inherit from the current filter type;
        // otherwise clear.
        let next_tag = match &input.tag {
            Some(t) => t.clone(),
            None if next_filter_type == TagRuleFilterType::Tag => existing.tag.clone(),
            None => String::new(),
        };
        let next_group_id = match &input.group_id {
            Some(inner) => inner.clone(), // Some(Some(v)) = set, Some(None) = clear
            None if next_filter_type == TagRuleFilterType::Group => existing.group_id.clone(),
            None => None,
        };

        conn.execute(
            "UPDATE tag_rules SET \
             filter_type = ?1, tag = ?2, group_id = ?3, from_status = ?4, to_status = ?5, \
             trigger = ?6, trigger_value = ?7, enabled = ?8, updated_at = ?9 \
             WHERE id = ?10",
            params![
                next_filter_type.as_str(),
                next_tag,
                next_group_id,
                input.from_status.unwrap_or(existing.from_status).as_str(),
                input.to_status.unwrap_or(existing.to_status).as_str(),
                input.trigger.unwrap_or(existing.trigger).as_str(),
                input.trigger_value.unwrap_or(existing.trigger_value),
                if input.enabled.unwrap_or(existing.enabled) {
                    1
                } else {
                    0
                },
                super::utc_now_iso(),
                id,
            ],
        )?;

        Self::get_by_id(conn, id)
    }

    pub fn delete(conn: &Connection, id: &str) -> Result<bool> {
        let changes = conn.execute("DELETE FROM tag_rules WHERE id = ?1", params![id])?;
        Ok(changes > 0)
    }

    /// Same as `run` but ignores the period guard — resets `last_run_at` for
    /// all enabled calendar rules before evaluating, so manual "Run now"
    /// always fires.
    pub fn run_forced(conn: &Connection) -> Result<Vec<TagRuleRunResult>> {
        conn.execute(
            "UPDATE tag_rules SET last_run_at = NULL \
             WHERE enabled = 1 AND trigger IN ('day_of_month', 'day_of_week')",
            [],
        )?;
        Self::run(conn)
    }

    /// Evaluate all enabled tag rules and apply status transitions.
    ///
    /// Catch-up logic: if the app was offline and missed scheduled firings,
    /// the rule fires on the next startup. `last_run_at` is only stamped when
    /// the rule was genuinely evaluated for the current period — an
    /// out-of-window call leaves it untouched so the opportunity survives to
    /// the next hourly tick.
    pub fn run(conn: &Connection) -> Result<Vec<TagRuleRunResult>> {
        let rules: Vec<TagRule> = Self::get_all(conn)?
            .into_iter()
            .filter(|r| r.enabled)
            .collect();
        let now = Utc::now();
        let now_iso = super::utc_now_iso();
        let mut results: Vec<TagRuleRunResult> = Vec::new();

        for rule in &rules {
            let last_run_at = rule.last_run_at.as_deref().map(parse_db_date);

            // For calendar triggers, compute the most recent occurrence and
            // check whether this period was already evaluated.
            let last_occurrence = match rule.trigger {
                TagRuleTrigger::DayOfMonth => Some(last_occurrence_day_of_month(
                    now,
                    target_u32(rule.trigger_value),
                )),
                TagRuleTrigger::DayOfWeek => Some(last_occurrence_day_of_week(
                    now,
                    target_u32(rule.trigger_value),
                )),
                TagRuleTrigger::AfterDays => None,
            };

            if let Some(occurrence) = last_occurrence {
                let not_yet_run = last_run_at.map(|lr| lr < occurrence).unwrap_or(true);
                if !not_yet_run {
                    // Already evaluated this period — don't touch last_run_at.
                    results.push(TagRuleRunResult {
                        rule_id: rule.id.clone(),
                        affected: 0,
                    });
                    continue;
                }
            }

            let candidates = Self::get_candidates(conn, &rule.from_status, rule)?;
            let to_update =
                Self::select_accounts_to_update(&candidates, rule, now, last_occurrence);

            let mut affected = 0u32;
            if !to_update.is_empty() {
                affected = AccountRepository::bulk_update_status(conn, &to_update, rule.to_status)?;
            }

            // Stamp last_run_at only after a genuine evaluation pass.
            conn.execute(
                "UPDATE tag_rules SET last_run_at = ?1 WHERE id = ?2",
                params![now_iso, rule.id],
            )?;

            results.push(TagRuleRunResult {
                rule_id: rule.id.clone(),
                affected,
            });
        }

        Ok(results)
    }

    fn get_candidates(
        conn: &Connection,
        from_status: &AccountStatus,
        rule: &TagRule,
    ) -> Result<Vec<(String, String)>> {
        // (account id, updated_at)
        if rule.filter_type == TagRuleFilterType::Tag {
            // Post-filter in Rust — tags are stored as a JSON array.
            let mut stmt =
                conn.prepare("SELECT id, tags, updated_at FROM accounts WHERE status = ?1")?;
            let rows = stmt
                .query_map(params![from_status.as_str()], |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows
                .into_iter()
                .filter(|(_, tags, _)| {
                    serde_json::from_str::<Vec<String>>(tags)
                        .map(|tags| tags.iter().any(|t| t == &rule.tag))
                        .unwrap_or(false)
                })
                .map(|(id, _, updated_at)| (id, updated_at))
                .collect())
        } else if rule.filter_type == TagRuleFilterType::Group {
            if let Some(group_id) = &rule.group_id {
                let mut stmt = conn.prepare(
                    "SELECT id, updated_at FROM accounts \
                     WHERE status = ?1 \
                       AND id IN (SELECT account_id FROM account_groups WHERE group_id = ?2)",
                )?;
                let rows = stmt
                    .query_map(params![from_status.as_str(), group_id], |row| {
                        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                    })?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(rows)
            } else {
                Ok(Vec::new())
            }
        } else {
            // filter_type === 'all'
            let mut stmt = conn.prepare("SELECT id, updated_at FROM accounts WHERE status = ?1")?;
            let rows = stmt
                .query_map(params![from_status.as_str()], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(rows)
        }
    }

    fn select_accounts_to_update(
        candidates: &[(String, String)],
        rule: &TagRule,
        now: DateTime<Utc>,
        last_occurrence: Option<DateTime<Utc>>,
    ) -> Vec<String> {
        let mut to_update = Vec::new();

        for (id, updated_at) in candidates {
            let updated = parse_db_date(updated_at);

            if rule.trigger == TagRuleTrigger::AfterDays {
                let diff_days = (now - updated).num_seconds() as f64 / 86_400.0;
                if diff_days >= rule.trigger_value as f64 {
                    to_update.push(id.clone());
                }
            } else if let Some(occurrence) = last_occurrence {
                // Fire only if the account was already in from_status when the
                // trigger day arrived.
                if updated < occurrence {
                    to_update.push(id.clone());
                }
            }
        }

        to_update
    }
}

/// trigger_value is validated on input (1..=28 for day_of_month, 0..=6 for
/// day_of_week); clamp defensively for hand-edited databases.
fn target_u32(value: i32) -> u32 {
    value.max(0) as u32
}

#[cfg(test)]
mod tests {
    use chrono::SecondsFormat;

    use super::*;
    use crate::models::AccountStatus;

    fn iso(dt: DateTime<Utc>) -> String {
        dt.to_rfc3339_opts(SecondsFormat::Millis, true)
    }

    fn utc(y: i32, m: u32, d: u32, h: u32, min: u32, s: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(y, m, d, h, min, s).unwrap()
    }

    // ─── parse_db_date ────────────────────────────────────────────────────────

    #[test]
    fn parses_sqlite_datetime_as_utc() {
        assert_eq!(
            iso(parse_db_date("2025-01-01 07:00:00")),
            "2025-01-01T07:00:00.000Z"
        );
    }

    #[test]
    fn parses_iso_with_z_as_is() {
        assert_eq!(
            iso(parse_db_date("2025-06-15T12:34:56.000Z")),
            "2025-06-15T12:34:56.000Z"
        );
    }

    #[test]
    fn parses_iso_with_offset_as_is() {
        assert_eq!(
            iso(parse_db_date("2025-06-15T12:00:00+02:00")),
            "2025-06-15T10:00:00.000Z"
        );
    }

    #[test]
    fn round_trips_rfc3339_millis() {
        let value = "2025-03-10T08:09:10.123Z";
        assert_eq!(iso(parse_db_date(value)), value);
    }

    #[test]
    fn garbage_falls_back_to_epoch() {
        assert_eq!(iso(parse_db_date("not-a-date")), "1970-01-01T00:00:00.000Z");
    }

    // ─── last_occurrence_day_of_month ─────────────────────────────────────────

    #[test]
    fn day_of_month_today_is_target() {
        let now = utc(2025, 5, 15, 18, 0, 0);
        assert_eq!(
            iso(last_occurrence_day_of_month(now, 15)),
            "2025-05-15T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_month_target_passed() {
        let now = utc(2025, 5, 15, 18, 0, 0);
        assert_eq!(
            iso(last_occurrence_day_of_month(now, 1)),
            "2025-05-01T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_month_target_ahead_reaches_previous_month() {
        let now = utc(2025, 5, 1, 6, 0, 0);
        assert_eq!(
            iso(last_occurrence_day_of_month(now, 20)),
            "2025-04-20T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_month_wraps_january_to_december() {
        let now = utc(2025, 1, 5, 0, 0, 0);
        assert_eq!(
            iso(last_occurrence_day_of_month(now, 28)),
            "2024-12-28T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_month_clamps_to_previous_month_length() {
        // Target 31, previous month (Feb 2025) has 28 days.
        let now = utc(2025, 3, 10, 0, 0, 0);
        assert_eq!(
            iso(last_occurrence_day_of_month(now, 31)),
            "2025-02-28T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_month_always_lands_on_midnight() {
        let now = utc(2025, 7, 9, 23, 59, 59);
        let result = last_occurrence_day_of_month(now, 9);
        assert_eq!(result.format("%H:%M:%S").to_string(), "00:00:00");
    }

    // ─── last_occurrence_day_of_week ──────────────────────────────────────────

    // 2025-05-15 is a Thursday (UTC day-of-week = 4, Sunday = 0).

    #[test]
    fn day_of_week_today_is_target() {
        let now = utc(2025, 5, 15, 18, 0, 0);
        assert_eq!(
            iso(last_occurrence_day_of_week(now, 4)),
            "2025-05-15T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_week_earlier_this_week() {
        let now = utc(2025, 5, 15, 18, 0, 0);
        // Monday = 1, three days back.
        assert_eq!(
            iso(last_occurrence_day_of_week(now, 1)),
            "2025-05-12T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_week_ahead_reaches_previous_week() {
        let now = utc(2025, 5, 15, 18, 0, 0);
        // Saturday = 6, ahead this week -> last Saturday.
        assert_eq!(
            iso(last_occurrence_day_of_week(now, 6)),
            "2025-05-10T00:00:00.000Z"
        );
    }

    #[test]
    fn day_of_week_sunday_target() {
        let now = utc(2025, 5, 15, 18, 0, 0);
        assert_eq!(
            iso(last_occurrence_day_of_week(now, 0)),
            "2025-05-11T00:00:00.000Z"
        );
    }

    // ─── run() firing guard (port of tag-rule-firing.test.ts) ─────────────────

    fn test_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        super::super::migrations::migrate(&mut conn).unwrap();
        conn
    }

    fn insert_account(conn: &Connection, id: &str, status: &str, tags: &str, updated_at: &str) {
        conn.execute(
            "INSERT INTO accounts (id, email, password, provider, notes, tags, status, created_at, updated_at) \
             VALUES (?1, ?2, '', 'gmail', '', ?3, ?4, ?5, ?5)",
            params![id, format!("{id}@example.com"), tags, status, updated_at],
        )
        .unwrap();
    }

    fn days_ago(n: i64) -> String {
        iso(Utc::now() - TimeDelta::days(n))
    }

    #[test]
    fn after_days_fires_for_old_accounts_only() {
        let conn = test_db();
        insert_account(&conn, "a-old", "active", "[]", &days_ago(40));
        insert_account(&conn, "a-new", "active", "[]", &days_ago(5));

        let rule = TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::All,
                tag: None,
                group_id: None,
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::AfterDays,
                trigger_value: 30,
                enabled: Some(true),
            },
        )
        .unwrap();

        let results = TagRulesRepository::run(&conn).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].rule_id, rule.id);
        assert_eq!(results[0].affected, 1);

        let old_status: String = conn
            .query_row("SELECT status FROM accounts WHERE id = 'a-old'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let new_status: String = conn
            .query_row("SELECT status FROM accounts WHERE id = 'a-new'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(old_status, "exhausted");
        assert_eq!(new_status, "active");
    }

    #[test]
    fn disabled_rules_are_ignored_and_never_stamped() {
        let conn = test_db();
        insert_account(&conn, "a", "active", "[]", &days_ago(100));
        let rule = TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::All,
                tag: None,
                group_id: None,
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::AfterDays,
                trigger_value: 1,
                enabled: Some(false),
            },
        )
        .unwrap();

        let results = TagRulesRepository::run(&conn).unwrap();
        assert!(results.is_empty());

        let last_run: Option<String> = conn
            .query_row(
                "SELECT last_run_at FROM tag_rules WHERE id = ?1",
                params![rule.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(last_run.is_none());
    }

    #[test]
    fn tag_filter_fires_only_for_tagged_accounts_and_tolerates_bad_json() {
        let conn = test_db();
        insert_account(&conn, "a-vip", "active", r#"["vip","work"]"#, &days_ago(10));
        insert_account(&conn, "a-plain", "active", r#"["work"]"#, &days_ago(10));
        insert_account(&conn, "a-bad", "active", "not-json", &days_ago(10));

        TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::Tag,
                tag: Some("vip".to_string()),
                group_id: None,
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::AfterDays,
                trigger_value: 1,
                enabled: Some(true),
            },
        )
        .unwrap();

        let results = TagRulesRepository::run(&conn).unwrap();
        assert_eq!(results[0].affected, 1);

        let vip: String = conn
            .query_row("SELECT status FROM accounts WHERE id = 'a-vip'", [], |r| {
                r.get(0)
            })
            .unwrap();
        let plain: String = conn
            .query_row(
                "SELECT status FROM accounts WHERE id = 'a-plain'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(vip, "exhausted");
        assert_eq!(plain, "active");
    }

    #[test]
    fn calendar_rule_does_not_double_fire_within_the_period() {
        let conn = test_db();
        insert_account(&conn, "a", "active", "[]", &days_ago(90));
        let rule = TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::All,
                tag: None,
                group_id: None,
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::DayOfMonth,
                trigger_value: 1,
                enabled: Some(true),
            },
        )
        .unwrap();

        // Simulate "already ran this period": stamp last_run_at with now.
        let stamp = iso(Utc::now());
        conn.execute(
            "UPDATE tag_rules SET last_run_at = ?1 WHERE id = ?2",
            params![stamp, rule.id],
        )
        .unwrap();

        let results = TagRulesRepository::run(&conn).unwrap();
        assert_eq!(results[0].affected, 0);

        // The guard must NOT re-stamp when it skips the period.
        let stored: String = conn
            .query_row(
                "SELECT last_run_at FROM tag_rules WHERE id = ?1",
                params![rule.id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(stored, stamp);

        let status: String = conn
            .query_row("SELECT status FROM accounts WHERE id = 'a'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "active");
    }

    #[test]
    fn calendar_rule_fires_once_and_stamps() {
        let conn = test_db();
        insert_account(&conn, "a", "active", "[]", &days_ago(30));
        let today_dow = Utc::now().weekday().num_days_from_sunday() as i32;
        let rule = TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::All,
                tag: None,
                group_id: None,
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::DayOfWeek,
                trigger_value: today_dow,
                enabled: Some(true),
            },
        )
        .unwrap();

        let results = TagRulesRepository::run(&conn).unwrap();
        assert_eq!(results[0].affected, 1);

        let last_run: Option<String> = conn
            .query_row(
                "SELECT last_run_at FROM tag_rules WHERE id = ?1",
                params![rule.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(
            last_run.is_some(),
            "genuine evaluation must stamp last_run_at"
        );
    }

    #[test]
    fn account_updated_after_occurrence_is_skipped_but_period_is_stamped() {
        let conn = test_db();
        // Touched "now" — after today's UTC midnight occurrence.
        insert_account(&conn, "a-fresh", "active", "[]", &iso(Utc::now()));
        let today_dow = Utc::now().weekday().num_days_from_sunday() as i32;
        let rule = TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::All,
                tag: None,
                group_id: None,
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::DayOfWeek,
                trigger_value: today_dow,
                enabled: Some(true),
            },
        )
        .unwrap();

        let results = TagRulesRepository::run(&conn).unwrap();
        assert_eq!(results[0].affected, 0);

        let last_run: Option<String> = conn
            .query_row(
                "SELECT last_run_at FROM tag_rules WHERE id = ?1",
                params![rule.id],
                |r| r.get(0),
            )
            .unwrap();
        assert!(last_run.is_some(), "evaluated period must be stamped");
    }

    #[test]
    fn run_forced_clears_the_guard_and_fires() {
        let conn = test_db();
        insert_account(&conn, "a", "active", "[]", &days_ago(90));
        let rule = TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::All,
                tag: None,
                group_id: None,
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::DayOfMonth,
                trigger_value: 1,
                enabled: Some(true),
            },
        )
        .unwrap();
        // Would normally block this period.
        conn.execute(
            "UPDATE tag_rules SET last_run_at = ?1 WHERE id = ?2",
            params![iso(Utc::now()), rule.id],
        )
        .unwrap();

        let results = TagRulesRepository::run_forced(&conn).unwrap();
        assert_eq!(results[0].affected, 1);

        let status: String = conn
            .query_row("SELECT status FROM accounts WHERE id = 'a'", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(status, "exhausted");
    }

    #[test]
    fn group_filter_uses_membership() {
        let conn = test_db();
        conn.execute("INSERT INTO groups (id, name, color, position, created_at, updated_at) VALUES ('g1', 'Team', '#6366f1', 0, '2025-01-01T00:00:00.000Z', '2025-01-01T00:00:00.000Z')", []).unwrap();
        insert_account(&conn, "a-member", "active", "[]", &days_ago(10));
        insert_account(&conn, "a-outsider", "active", "[]", &days_ago(10));
        conn.execute(
            "INSERT INTO account_groups (account_id, group_id) VALUES ('a-member', 'g1')",
            [],
        )
        .unwrap();

        TagRulesRepository::create(
            &conn,
            &CreateTagRuleInput {
                filter_type: TagRuleFilterType::Group,
                tag: None,
                group_id: Some("g1".to_string()),
                from_status: AccountStatus::Active,
                to_status: AccountStatus::Exhausted,
                trigger: TagRuleTrigger::AfterDays,
                trigger_value: 1,
                enabled: Some(true),
            },
        )
        .unwrap();

        let results = TagRulesRepository::run(&conn).unwrap();
        assert_eq!(results[0].affected, 1);
        let outsider: String = conn
            .query_row(
                "SELECT status FROM accounts WHERE id = 'a-outsider'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(outsider, "active");
    }
}
