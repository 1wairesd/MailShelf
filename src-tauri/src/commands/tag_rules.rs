//! Tag rule commands — replaces `electron/ipc/tagRules.ts` handlers.

use tauri::AppHandle;

use super::db_async;
use super::validators::{normalize_create_tag_rule, normalize_update_tag_rule, valid_id};
use crate::database::tag_rules::TagRulesRepository;
use crate::error::Result;
use crate::models::{CreateTagRuleInput, TagRule, TagRuleRunResult, UpdateTagRuleInput};

#[tauri::command]
pub async fn tag_rules_get_all(app: AppHandle) -> Result<Vec<TagRule>> {
    db_async(&app, |conn, _crypto| TagRulesRepository::get_all(conn)).await
}

#[tauri::command]
pub async fn tag_rules_create(app: AppHandle, input: CreateTagRuleInput) -> Result<TagRule> {
    let input = normalize_create_tag_rule(input)?;
    db_async(&app, move |conn, _crypto| {
        TagRulesRepository::create(conn, &input)
    })
    .await
}

#[tauri::command]
pub async fn tag_rules_update(
    app: AppHandle,
    id: String,
    input: UpdateTagRuleInput,
) -> Result<Option<TagRule>> {
    valid_id(&id, "id")?;
    let input = normalize_update_tag_rule(input)?;
    db_async(&app, move |conn, _crypto| {
        TagRulesRepository::update(conn, &id, &input)
    })
    .await
}

#[tauri::command]
pub async fn tag_rules_delete(app: AppHandle, id: String) -> Result<bool> {
    valid_id(&id, "id")?;
    db_async(&app, move |conn, _crypto| {
        TagRulesRepository::delete(conn, &id)
    })
    .await
}

#[tauri::command]
pub async fn tag_rules_run(app: AppHandle) -> Result<Vec<TagRuleRunResult>> {
    db_async(&app, |conn, _crypto| TagRulesRepository::run(conn)).await
}

#[tauri::command]
pub async fn tag_rules_run_forced(app: AppHandle) -> Result<Vec<TagRuleRunResult>> {
    db_async(&app, |conn, _crypto| TagRulesRepository::run_forced(conn)).await
}
