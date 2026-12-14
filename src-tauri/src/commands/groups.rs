//! Group commands — replaces `electron/ipc/groups.ts` handlers.

use std::collections::HashMap;

use tauri::AppHandle;

use super::db_async;
use super::validators::{valid_id, valid_ids, validate_create_group, validate_update_group};
use crate::database::groups::GroupsRepository;
use crate::error::Result;
use crate::models::{CreateGroupInput, Group, UpdateGroupInput};

#[tauri::command]
pub async fn groups_get_all(app: AppHandle) -> Result<Vec<Group>> {
    db_async(&app, |conn, _crypto| GroupsRepository::get_all(conn)).await
}

#[tauri::command]
pub async fn groups_get_counts(app: AppHandle) -> Result<HashMap<String, u32>> {
    db_async(&app, |conn, _crypto| GroupsRepository::get_counts(conn)).await
}

#[tauri::command]
pub async fn groups_create(app: AppHandle, input: CreateGroupInput) -> Result<Group> {
    validate_create_group(&input)?;
    let input = CreateGroupInput {
        name: input.name.trim().to_string(),
        ..input
    };
    db_async(&app, move |conn, _crypto| {
        GroupsRepository::create(conn, &input)
    })
    .await
}

#[tauri::command]
pub async fn groups_update(
    app: AppHandle,
    id: String,
    input: UpdateGroupInput,
) -> Result<Option<Group>> {
    valid_id(&id, "id")?;
    validate_update_group(&input)?;
    let input = UpdateGroupInput {
        name: input.name.map(|n| n.trim().to_string()),
        ..input
    };
    db_async(&app, move |conn, _crypto| {
        GroupsRepository::update(conn, &id, &input)
    })
    .await
}

#[tauri::command]
pub async fn groups_delete(app: AppHandle, id: String) -> Result<bool> {
    valid_id(&id, "id")?;
    db_async(&app, move |conn, _crypto| {
        GroupsRepository::delete(conn, &id)
    })
    .await
}

#[tauri::command]
pub async fn groups_add_accounts(
    app: AppHandle,
    group_id: String,
    account_ids: Vec<String>,
) -> Result<u32> {
    valid_id(&group_id, "groupId")?;
    let account_ids = valid_ids(account_ids);
    db_async(&app, move |conn, _crypto| {
        GroupsRepository::add_accounts(conn, &group_id, &account_ids)
    })
    .await
}

#[tauri::command]
pub async fn groups_remove_accounts(
    app: AppHandle,
    group_id: String,
    account_ids: Vec<String>,
) -> Result<u32> {
    valid_id(&group_id, "groupId")?;
    let account_ids = valid_ids(account_ids);
    db_async(&app, move |conn, _crypto| {
        GroupsRepository::remove_accounts(conn, &group_id, &account_ids)
    })
    .await
}

#[tauri::command]
pub async fn groups_move_accounts(
    app: AppHandle,
    group_id: Option<String>,
    account_ids: Vec<String>,
) -> Result<u32> {
    if let Some(gid) = &group_id {
        valid_id(gid, "groupId")?;
    }
    let account_ids = valid_ids(account_ids);
    db_async(&app, move |conn, _crypto| {
        GroupsRepository::move_accounts(conn, group_id.as_deref(), &account_ids)
    })
    .await
}

#[tauri::command]
pub async fn groups_get_account_groups(app: AppHandle, account_id: String) -> Result<Vec<String>> {
    valid_id(&account_id, "accountId")?;
    db_async(&app, move |conn, _crypto| {
        GroupsRepository::get_account_groups(conn, &account_id)
    })
    .await
}
