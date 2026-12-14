//! Input validation — ports of `electron/ipc/validators.ts` and the
//! per-module validators in `electron/ipc/*.ts`.
//!
//! Serde already rejects wrong-shaped payloads at the IPC boundary; these
//! checks add the length/range/whitelist rules the Electron version enforced.

use crate::error::{AppError, Result};
use crate::models::{
    AccountFilters, AccountStatus, CreateGroupInput, CreateTagRuleInput, TagRuleFilterType,
    TagRuleTrigger, UpdateGroupInput, UpdateTagRuleInput,
};

// ─── Shared ───────────────────────────────────────────────────────────────────

/// Validate a single string ID (non-empty after trim).
pub fn valid_id(id: &str, name: &str) -> Result<()> {
    if id.trim().is_empty() {
        return Err(AppError::validation(format!("Invalid {name}")));
    }
    Ok(())
}

/// Filter out blank IDs, mirroring `validIds` (non-strings are rejected by
/// serde before we ever see them).
pub fn valid_ids(ids: Vec<String>) -> Vec<String> {
    ids.into_iter().filter(|id| !id.trim().is_empty()).collect()
}

// ─── Accounts ─────────────────────────────────────────────────────────────────

pub fn validate_create_account(email: &str, notes: Option<&str>) -> Result<()> {
    let email = email.trim();
    if email.is_empty() {
        return Err(AppError::validation("Invalid email"));
    }
    if email.chars().count() > 320 {
        return Err(AppError::validation("Email too long"));
    }
    if notes.is_some_and(|n| n.chars().count() > 10_000) {
        return Err(AppError::validation("Notes too long"));
    }
    Ok(())
}

pub fn validate_update_account(notes: Option<&str>) -> Result<()> {
    if notes.is_some_and(|n| n.chars().count() > 10_000) {
        return Err(AppError::validation("Notes too long"));
    }
    Ok(())
}

/// Normalise a filter payload exactly like `validateFilters`: truncate
/// search/provider/tags, drop invalid statuses, apply sort defaults.
pub fn normalize_filters(filters: AccountFilters) -> AccountFilters {
    AccountFilters {
        search: filters.search.map(|s| s.chars().take(200).collect()),
        status: filters.status.filter(|s| AccountStatus::parse(s).is_some()),
        provider: filters.provider.map(|p| p.chars().take(50).collect()),
        tags: filters.tags.map(|t| t.into_iter().take(20).collect()),
        group_id: filters.group_id.filter(|g| !g.is_empty()),
        sort_by: filters.sort_by,
        sort_order: filters.sort_order,
    }
}

// ─── Groups ───────────────────────────────────────────────────────────────────

/// `^#[0-9a-fA-F]{3,8}$` without a regex dependency.
fn is_group_color(value: &str) -> bool {
    let hex = value.strip_prefix('#').unwrap_or("");
    (3..=8).contains(&hex.len()) && hex.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn validate_create_group(input: &CreateGroupInput) -> Result<()> {
    if input.name.trim().is_empty() {
        return Err(AppError::validation("Name is required"));
    }
    if input.name.chars().count() > 100 {
        return Err(AppError::validation("Name too long"));
    }
    if let Some(color) = &input.color {
        if !is_group_color(color) {
            return Err(AppError::validation("Invalid color"));
        }
    }
    Ok(())
}

pub fn validate_update_group(input: &UpdateGroupInput) -> Result<()> {
    if let Some(name) = &input.name {
        if name.trim().is_empty() {
            return Err(AppError::validation("Invalid name"));
        }
        if name.chars().count() > 100 {
            return Err(AppError::validation("Name too long"));
        }
    }
    if let Some(color) = &input.color {
        if !is_group_color(color) {
            return Err(AppError::validation("Invalid color"));
        }
    }
    Ok(())
}

// ─── Tag rules ────────────────────────────────────────────────────────────────

pub fn validate_trigger_value(trigger: TagRuleTrigger, value: i32) -> Result<()> {
    match trigger {
        TagRuleTrigger::AfterDays if !(1..=3650).contains(&value) => {
            Err(AppError::validation("after_days must be 1–3650"))
        }
        TagRuleTrigger::DayOfMonth if !(1..=28).contains(&value) => {
            Err(AppError::validation("day_of_month must be 1–28"))
        }
        TagRuleTrigger::DayOfWeek if !(0..=6).contains(&value) => {
            Err(AppError::validation("day_of_week must be 0–6"))
        }
        _ => Ok(()),
    }
}

/// Validate and normalise a create payload: tag is trimmed/lower-cased for
/// the 'tag' filter type and cleared otherwise; group_id only for 'group'.
pub fn normalize_create_tag_rule(input: CreateTagRuleInput) -> Result<CreateTagRuleInput> {
    validate_trigger_value(input.trigger, input.trigger_value)?;

    let tag = match input.filter_type {
        TagRuleFilterType::Tag => {
            let t = input
                .tag
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .ok_or_else(|| {
                    AppError::validation("tag is required when filter_type is \"tag\"")
                })?;
            if t.chars().count() > 100 {
                return Err(AppError::validation("Tag too long"));
            }
            Some(t.to_lowercase())
        }
        _ => Some(String::new()),
    };

    let group_id = match input.filter_type {
        TagRuleFilterType::Group => {
            let g = input
                .group_id
                .filter(|g| !g.trim().is_empty())
                .ok_or_else(|| {
                    AppError::validation("group_id is required when filter_type is \"group\"")
                })?;
            Some(g)
        }
        _ => None,
    };

    Ok(CreateTagRuleInput {
        tag,
        group_id,
        ..input
    })
}

/// Validate and normalise an update payload. Mirrors the TS logic: when
/// filter_type changes, tag/group_id are re-derived from it; otherwise they
/// are validated independently.
pub fn normalize_update_tag_rule(input: UpdateTagRuleInput) -> Result<UpdateTagRuleInput> {
    let mut out = input;

    if let Some(filter_type) = out.filter_type {
        match filter_type {
            TagRuleFilterType::Tag => {
                let t = out
                    .tag
                    .as_deref()
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| {
                        AppError::validation("tag is required when filter_type is \"tag\"")
                    })?;
                if t.chars().count() > 100 {
                    return Err(AppError::validation("Tag too long"));
                }
                out.tag = Some(t.to_lowercase());
                out.group_id = Some(None);
            }
            TagRuleFilterType::Group => {
                let g = out
                    .group_id
                    .as_ref()
                    .and_then(|g| g.as_ref())
                    .filter(|g| !g.trim().is_empty())
                    .ok_or_else(|| {
                        AppError::validation("group_id is required when filter_type is \"group\"")
                    })?;
                out.tag = Some(String::new());
                out.group_id = Some(Some(g.clone()));
            }
            TagRuleFilterType::All => {
                out.tag = Some(String::new());
                out.group_id = Some(None);
            }
        }
    } else if let Some(tag) = &out.tag {
        let t = tag.trim();
        if t.is_empty() {
            return Err(AppError::validation("Invalid tag"));
        }
        if t.chars().count() > 100 {
            return Err(AppError::validation("Tag too long"));
        }
        out.tag = Some(t.to_lowercase());
    }

    if let (Some(trigger), Some(value)) = (out.trigger, out.trigger_value) {
        validate_trigger_value(trigger, value)?;
    }

    Ok(out)
}
