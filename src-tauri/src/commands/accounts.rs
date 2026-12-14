//! Account commands — replaces `electron/ipc/accounts.ts` handlers.

use std::collections::HashMap;

use tauri::AppHandle;

use super::db_async;
use super::validators::{
    normalize_filters, valid_id, valid_ids, validate_create_account, validate_update_account,
};
use crate::database::accounts::{AccountRepository, TagMode};
use crate::error::Result;
use crate::models::{
    Account, AccountFilters, AccountStats, AccountStatus, CreateAccountInput, RevealPasswordResult,
    TagsAndCounts, UpdateAccountInput,
};

#[tauri::command]
pub async fn accounts_get_all(app: AppHandle, filters: AccountFilters) -> Result<Vec<Account>> {
    let filters = normalize_filters(filters);
    db_async(&app, move |conn, _crypto| {
        AccountRepository::get_all(conn, &filters)
    })
    .await
}

#[tauri::command]
pub async fn accounts_get_by_id(app: AppHandle, id: String) -> Result<Option<Account>> {
    valid_id(&id, "id")?;
    db_async(&app, move |conn, _crypto| {
        AccountRepository::get_by_id(conn, &id)
    })
    .await
}

/// Reveal a single account's password on explicit user request (copy / eye
/// toggle). The only command that returns a plaintext password; list/detail
/// payloads carry `has_password` instead.
#[tauri::command]
pub async fn accounts_reveal_password(app: AppHandle, id: String) -> Result<RevealPasswordResult> {
    valid_id(&id, "id")?;
    db_async(&app, move |conn, crypto| {
        AccountRepository::reveal_password(conn, crypto, &id)
    })
    .await
}

/// Duplicate an account server-side, copying the stored ciphertext verbatim so
/// the renderer never handles the plaintext password during duplication.
#[tauri::command]
pub async fn accounts_duplicate(app: AppHandle, id: String) -> Result<Option<Account>> {
    valid_id(&id, "id")?;
    db_async(&app, move |conn, _crypto| {
        AccountRepository::duplicate(conn, &id)
    })
    .await
}

#[tauri::command]
pub async fn accounts_create(app: AppHandle, input: CreateAccountInput) -> Result<Account> {
    validate_create_account(&input.email, input.notes.as_deref())?;
    db_async(&app, move |conn, crypto| {
        AccountRepository::create(conn, crypto, &input)
    })
    .await
}

#[tauri::command]
pub async fn accounts_update(
    app: AppHandle,
    id: String,
    input: UpdateAccountInput,
) -> Result<Option<Account>> {
    valid_id(&id, "id")?;
    validate_update_account(input.notes.as_deref())?;
    db_async(&app, move |conn, crypto| {
        AccountRepository::update(conn, crypto, &id, &input)
    })
    .await
}

#[tauri::command]
pub async fn accounts_delete(app: AppHandle, id: String) -> Result<bool> {
    valid_id(&id, "id")?;
    db_async(&app, move |conn, _crypto| {
        AccountRepository::delete(conn, &id)
    })
    .await
}

#[tauri::command]
pub async fn accounts_bulk_delete(app: AppHandle, ids: Vec<String>) -> Result<u32> {
    let ids = valid_ids(ids);
    db_async(&app, move |conn, _crypto| {
        AccountRepository::bulk_delete(conn, &ids)
    })
    .await
}

#[tauri::command]
pub async fn accounts_bulk_update_status(
    app: AppHandle,
    ids: Vec<String>,
    status: AccountStatus,
) -> Result<u32> {
    let ids = valid_ids(ids);
    db_async(&app, move |conn, _crypto| {
        AccountRepository::bulk_update_status(conn, &ids, status)
    })
    .await
}

#[tauri::command]
pub async fn accounts_bulk_update_tag(
    app: AppHandle,
    ids: Vec<String>,
    tag: String,
    mode: String,
) -> Result<u32> {
    let tag = tag.trim();
    if tag.is_empty() {
        return Err(crate::error::AppError::validation("Invalid tag"));
    }
    let mode = match mode.as_str() {
        "add" => TagMode::Add,
        "remove" => TagMode::Remove,
        _ => return Err(crate::error::AppError::validation("Invalid mode")),
    };
    let ids = valid_ids(ids);
    let tag = tag.to_lowercase();
    let tag = tag.chars().take(100).collect::<String>();
    db_async(&app, move |conn, _crypto| {
        AccountRepository::bulk_update_tag(conn, &ids, &tag, mode)
    })
    .await
}

#[tauri::command]
pub async fn accounts_get_stats(app: AppHandle) -> Result<AccountStats> {
    db_async(&app, |conn, _crypto| AccountRepository::get_stats(conn)).await
}

#[tauri::command]
pub async fn accounts_get_tags(app: AppHandle) -> Result<Vec<String>> {
    db_async(&app, |conn, _crypto| {
        Ok(AccountRepository::get_tags_and_counts(conn)?.all_tags)
    })
    .await
}

#[tauri::command]
pub async fn accounts_get_tag_counts(app: AppHandle) -> Result<HashMap<String, u32>> {
    db_async(&app, |conn, _crypto| {
        Ok(AccountRepository::get_tags_and_counts(conn)?.tag_counts)
    })
    .await
}

#[tauri::command]
pub async fn accounts_get_tags_and_counts(app: AppHandle) -> Result<TagsAndCounts> {
    db_async(&app, |conn, _crypto| {
        AccountRepository::get_tags_and_counts(conn)
    })
    .await
}
