//! Group repository — port of `electron/database/groups.ts`.

use std::collections::HashMap;

use rusqlite::{params, Connection};

use crate::error::Result;
use crate::models::{CreateGroupInput, Group, UpdateGroupInput};

use super::chunked;

pub struct GroupsRepository;

impl GroupsRepository {
    pub fn get_all(conn: &Connection) -> Result<Vec<Group>> {
        let mut stmt =
            conn.prepare("SELECT * FROM groups ORDER BY position ASC, created_at ASC")?;
        let rows = stmt
            .query_map([], |row| {
                Ok(Group {
                    id: row.get("id")?,
                    name: row.get("name")?,
                    color: row.get("color")?,
                    position: row.get("position")?,
                    created_at: row.get("created_at")?,
                    updated_at: row.get("updated_at")?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn get_by_id(conn: &Connection, id: &str) -> Result<Option<Group>> {
        let row = conn
            .query_row("SELECT * FROM groups WHERE id = ?1", params![id], |row| {
                Ok(Group {
                    id: row.get("id")?,
                    name: row.get("name")?,
                    color: row.get("color")?,
                    position: row.get("position")?,
                    created_at: row.get("created_at")?,
                    updated_at: row.get("updated_at")?,
                })
            })
            .ok();
        Ok(row)
    }

    pub fn create(conn: &Connection, input: &CreateGroupInput) -> Result<Group> {
        let id = uuid::Uuid::new_v4().to_string();
        let now = super::utc_now_iso();
        let max_pos: i32 = conn.query_row(
            "SELECT COALESCE(MAX(position), -1) FROM groups",
            [],
            |row| row.get(0),
        )?;
        let position = input.position.unwrap_or(max_pos + 1);
        let color = input.color.clone().unwrap_or_else(|| "#6366f1".to_string());

        conn.execute(
            "INSERT INTO groups (id, name, color, position, created_at, updated_at) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, input.name, color, position, now, now],
        )?;

        Ok(Self::get_by_id(conn, &id)?.expect("just-created group"))
    }

    pub fn update(conn: &Connection, id: &str, input: &UpdateGroupInput) -> Result<Option<Group>> {
        let existing = match Self::get_by_id(conn, id)? {
            Some(group) => group,
            None => return Ok(None),
        };

        conn.execute(
            "UPDATE groups SET name = ?1, color = ?2, position = ?3, updated_at = ?4 WHERE id = ?5",
            params![
                input.name.clone().unwrap_or(existing.name),
                input.color.clone().unwrap_or(existing.color),
                input.position.unwrap_or(existing.position),
                super::utc_now_iso(),
                id,
            ],
        )?;

        Self::get_by_id(conn, id)
    }

    pub fn delete(conn: &Connection, id: &str) -> Result<bool> {
        let changes = conn.execute("DELETE FROM groups WHERE id = ?1", params![id])?;
        Ok(changes > 0)
    }

    /// Group membership counts, keyed by group id.
    pub fn get_counts(conn: &Connection) -> Result<HashMap<String, u32>> {
        let mut stmt = conn
            .prepare("SELECT group_id, COUNT(*) as count FROM account_groups GROUP BY group_id")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i32>(1)?))
        })?;

        let mut counts = HashMap::new();
        for row in rows {
            let (group_id, count) = row?;
            counts.insert(group_id, count.max(0) as u32);
        }
        Ok(counts)
    }

    /// Group IDs the account belongs to.
    pub fn get_account_groups(conn: &Connection, account_id: &str) -> Result<Vec<String>> {
        let mut stmt = conn.prepare("SELECT group_id FROM account_groups WHERE account_id = ?1")?;
        let rows = stmt
            .query_map(params![account_id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(rows)
    }

    pub fn add_accounts(
        conn: &mut Connection,
        group_id: &str,
        account_ids: &[String],
    ) -> Result<u32> {
        if account_ids.is_empty() {
            return Ok(0);
        }
        let tx = conn.transaction()?;
        let mut count = 0u32;
        // Per-row INSERT OR IGNORE: ignored duplicates report 0 changes, which
        // is exactly what the TS version's stmt.run().changes sum produced.
        for chunk in chunked(account_ids, super::MAX_PARAMS_PER_CHUNK) {
            for id in &chunk {
                count += tx.execute(
                    "INSERT OR IGNORE INTO account_groups (account_id, group_id) VALUES (?1, ?2)",
                    params![id, group_id],
                )? as u32;
            }
        }
        tx.commit()?;
        Ok(count)
    }

    pub fn remove_accounts(
        conn: &mut Connection,
        group_id: &str,
        account_ids: &[String],
    ) -> Result<u32> {
        if account_ids.is_empty() {
            return Ok(0);
        }
        let tx = conn.transaction()?;
        let mut count = 0u32;
        for id in account_ids {
            count += tx.execute(
                "DELETE FROM account_groups WHERE account_id = ?1 AND group_id = ?2",
                params![id, group_id],
            )? as u32;
        }
        tx.commit()?;
        Ok(count)
    }

    /// Move accounts: remove from all groups, then add to the target group
    /// (or ungroup when `group_id` is None).
    pub fn move_accounts(
        conn: &mut Connection,
        group_id: Option<&str>,
        account_ids: &[String],
    ) -> Result<u32> {
        if account_ids.is_empty() {
            return Ok(0);
        }
        let tx = conn.transaction()?;
        for id in account_ids {
            tx.execute(
                "DELETE FROM account_groups WHERE account_id = ?1",
                params![id],
            )?;
        }

        let mut count = 0u32;
        if let Some(gid) = group_id {
            for id in account_ids {
                count += tx.execute(
                    "INSERT OR IGNORE INTO account_groups (account_id, group_id) VALUES (?1, ?2)",
                    params![id, gid],
                )? as u32;
            }
        } else {
            count = account_ids.len() as u32;
        }
        tx.commit()?;
        Ok(count)
    }
}

#[cfg(test)]
mod tests {
    use rusqlite::Connection;

    use crate::crypto::CryptoStore;
    use crate::database::accounts::AccountRepository;
    use crate::models::{CreateAccountInput, CreateGroupInput, UpdateGroupInput};

    use super::{super::migrations, GroupsRepository};

    fn test_db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        migrations::migrate(&mut conn).unwrap();
        conn
    }

    fn crypto() -> CryptoStore {
        CryptoStore::new_for_test([3u8; 32])
    }

    fn make_account(conn: &Connection, email: &str) -> String {
        AccountRepository::create(
            conn,
            &crypto(),
            &CreateAccountInput {
                email: email.to_string(),
                password: None,
                provider: None,
                notes: None,
                tags: None,
                status: None,
            },
        )
        .unwrap()
        .id
    }

    fn group(name: &str) -> CreateGroupInput {
        CreateGroupInput {
            name: name.to_string(),
            color: None,
            position: None,
        }
    }

    #[test]
    fn create_assigns_default_color_and_incrementing_position() {
        let conn = test_db();
        let g1 = GroupsRepository::create(&conn, &group("Team A")).unwrap();
        let g2 = GroupsRepository::create(&conn, &group("Team B")).unwrap();
        assert_eq!(g1.color, "#6366f1");
        assert_eq!(g1.position, 0);
        assert_eq!(g2.position, 1);
    }

    #[test]
    fn get_all_orders_by_position() {
        let conn = test_db();
        GroupsRepository::create(&conn, &group("A")).unwrap();
        GroupsRepository::create(&conn, &group("B")).unwrap();
        let all = GroupsRepository::get_all(&conn).unwrap();
        let names: Vec<&str> = all.iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, vec!["A", "B"]);
    }

    #[test]
    fn update_changes_name_and_color() {
        let conn = test_db();
        let g = GroupsRepository::create(&conn, &group("A")).unwrap();
        let updated = GroupsRepository::update(
            &conn,
            &g.id,
            &UpdateGroupInput {
                name: Some("Renamed".to_string()),
                color: Some("#ff0000".to_string()),
                position: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(updated.name, "Renamed");
        assert_eq!(updated.color, "#ff0000");
    }

    #[test]
    fn update_missing_returns_none() {
        let conn = test_db();
        let result = GroupsRepository::update(&conn, "nope", &Default::default()).unwrap();
        assert!(result.is_none());
    }

    #[test]
    fn add_remove_and_count_memberships() {
        let mut conn = test_db();
        let g = GroupsRepository::create(&conn, &group("A")).unwrap();
        let a1 = make_account(&conn, "a1@example.com");
        let a2 = make_account(&conn, "a2@example.com");

        let added =
            GroupsRepository::add_accounts(&mut conn, &g.id, &[a1.clone(), a2.clone()]).unwrap();
        assert_eq!(added, 2);
        // Re-adding the same memberships is ignored.
        let dup =
            GroupsRepository::add_accounts(&mut conn, &g.id, std::slice::from_ref(&a1)).unwrap();
        assert_eq!(dup, 0);

        let counts = GroupsRepository::get_counts(&conn).unwrap();
        assert_eq!(counts[&g.id], 2);

        let removed =
            GroupsRepository::remove_accounts(&mut conn, &g.id, std::slice::from_ref(&a1)).unwrap();
        assert_eq!(removed, 1);
        let groups_of_a1 = GroupsRepository::get_account_groups(&conn, &a1).unwrap();
        assert!(groups_of_a1.is_empty());
    }

    #[test]
    fn move_accounts_replaces_membership() {
        let mut conn = test_db();
        let g1 = GroupsRepository::create(&conn, &group("A")).unwrap();
        let g2 = GroupsRepository::create(&conn, &group("B")).unwrap();
        let a = make_account(&conn, "a@example.com");

        GroupsRepository::add_accounts(&mut conn, &g1.id, std::slice::from_ref(&a)).unwrap();
        GroupsRepository::move_accounts(&mut conn, Some(&g2.id), std::slice::from_ref(&a)).unwrap();

        let groups_of_a = GroupsRepository::get_account_groups(&conn, &a).unwrap();
        assert_eq!(groups_of_a, vec![g2.id.clone()]);
    }

    #[test]
    fn move_to_none_ungroups() {
        let mut conn = test_db();
        let g = GroupsRepository::create(&conn, &group("A")).unwrap();
        let a = make_account(&conn, "a@example.com");
        GroupsRepository::add_accounts(&mut conn, &g.id, std::slice::from_ref(&a)).unwrap();

        GroupsRepository::move_accounts(&mut conn, None, std::slice::from_ref(&a)).unwrap();
        let groups_of_a = GroupsRepository::get_account_groups(&conn, &a).unwrap();
        assert!(groups_of_a.is_empty());
    }
}
