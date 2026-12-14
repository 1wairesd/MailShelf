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

#[cfg(test)]
mod tests {
    use crate::models::{
        AccountFilters, AccountStatus, CreateGroupInput, CreateTagRuleInput, TagRuleFilterType,
        TagRuleTrigger, UpdateGroupInput, UpdateTagRuleInput,
    };

    use super::*;

    // ─── Accounts ──────────────────────────────────────────────────────────────

    #[test]
    fn rejects_empty_and_overlong_email() {
        assert!(validate_create_account("  ", None).is_err());
        let long = "a".repeat(321);
        assert!(validate_create_account(&long, None).is_err());
        assert!(validate_create_account("ok@example.com", None).is_ok());
    }

    #[test]
    fn rejects_overlong_notes() {
        let notes = "x".repeat(10_001);
        assert!(validate_create_account("a@example.com", Some(&notes)).is_err());
        assert!(validate_update_account(Some(&notes)).is_err());
    }

    #[test]
    fn valid_ids_drops_blanks() {
        let ids = vec!["a".to_string(), "  ".to_string(), "b".to_string()];
        assert_eq!(valid_ids(ids), vec!["a".to_string(), "b".to_string()]);
    }

    #[test]
    fn normalize_filters_drops_invalid_status_and_truncates() {
        let filters = AccountFilters {
            search: Some("x".repeat(300)),
            status: Some("all".to_string()), // invalid -> dropped
            provider: Some("p".repeat(80)),
            tags: Some((0..30).map(|i| i.to_string()).collect()),
            group_id: Some("".to_string()), // empty -> dropped
            sort_by: None,
            sort_order: None,
        };
        let out = normalize_filters(filters);
        assert_eq!(out.search.unwrap().chars().count(), 200);
        assert_eq!(out.status, None);
        assert_eq!(out.provider.unwrap().chars().count(), 50);
        assert_eq!(out.tags.unwrap().len(), 20);
        assert_eq!(out.group_id, None);
    }

    #[test]
    fn normalize_filters_keeps_valid_status() {
        let filters = AccountFilters {
            status: Some("dead".to_string()),
            ..Default::default()
        };
        let out = normalize_filters(filters);
        assert_eq!(out.status, Some("dead".to_string()));
    }

    // ─── Groups ────────────────────────────────────────────────────────────────

    #[test]
    fn group_color_must_be_hex() {
        let bad = CreateGroupInput {
            name: "A".to_string(),
            color: Some("red".to_string()),
            position: None,
        };
        assert!(validate_create_group(&bad).is_err());
        let good = CreateGroupInput {
            name: "A".to_string(),
            color: Some("#abc123".to_string()),
            position: None,
        };
        assert!(validate_create_group(&good).is_ok());
    }

    #[test]
    fn group_name_required_and_length_capped() {
        let blank = CreateGroupInput {
            name: "   ".to_string(),
            color: None,
            position: None,
        };
        assert!(validate_create_group(&blank).is_err());
        let long = CreateGroupInput {
            name: "x".repeat(101),
            color: None,
            position: None,
        };
        assert!(validate_create_group(&long).is_err());
    }

    #[test]
    fn update_group_validates_color_when_present() {
        let bad = UpdateGroupInput {
            color: Some("#zzz".to_string()),
            ..Default::default()
        };
        assert!(validate_update_group(&bad).is_err());
        assert!(validate_update_group(&Default::default()).is_ok());
    }

    // ─── Tag rules ─────────────────────────────────────────────────────────────

    #[test]
    fn trigger_value_ranges_enforced() {
        assert!(validate_trigger_value(TagRuleTrigger::AfterDays, 0).is_err());
        assert!(validate_trigger_value(TagRuleTrigger::AfterDays, 3651).is_err());
        assert!(validate_trigger_value(TagRuleTrigger::AfterDays, 30).is_ok());
        assert!(validate_trigger_value(TagRuleTrigger::DayOfMonth, 29).is_err());
        assert!(validate_trigger_value(TagRuleTrigger::DayOfMonth, 28).is_ok());
        assert!(validate_trigger_value(TagRuleTrigger::DayOfWeek, 7).is_err());
        assert!(validate_trigger_value(TagRuleTrigger::DayOfWeek, 0).is_ok());
    }

    fn tag_rule(
        filter_type: TagRuleFilterType,
        tag: Option<&str>,
        group_id: Option<&str>,
    ) -> CreateTagRuleInput {
        CreateTagRuleInput {
            filter_type,
            tag: tag.map(str::to_string),
            group_id: group_id.map(str::to_string),
            from_status: AccountStatus::Active,
            to_status: AccountStatus::Exhausted,
            trigger: TagRuleTrigger::AfterDays,
            trigger_value: 30,
            enabled: Some(true),
        }
    }

    #[test]
    fn normalize_create_tag_requires_tag_for_tag_filter() {
        assert!(normalize_create_tag_rule(tag_rule(TagRuleFilterType::Tag, None, None)).is_err());
        let out = normalize_create_tag_rule(tag_rule(TagRuleFilterType::Tag, Some(" VIP "), None))
            .unwrap();
        assert_eq!(out.tag.as_deref(), Some("vip"));
        assert_eq!(out.group_id, None);
    }

    #[test]
    fn normalize_create_tag_requires_group_for_group_filter() {
        assert!(normalize_create_tag_rule(tag_rule(TagRuleFilterType::Group, None, None)).is_err());
        let out = normalize_create_tag_rule(tag_rule(TagRuleFilterType::Group, None, Some("g1")))
            .unwrap();
        assert_eq!(out.group_id.as_deref(), Some("g1"));
        assert_eq!(out.tag.as_deref(), Some(""));
    }

    #[test]
    fn normalize_update_tag_rule_lowercases_tag() {
        let out = normalize_update_tag_rule(UpdateTagRuleInput {
            tag: Some("  MIXED ".to_string()),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(out.tag.as_deref(), Some("mixed"));
    }

    #[test]
    fn normalize_update_tag_rule_rejects_blank_tag() {
        let out = normalize_update_tag_rule(UpdateTagRuleInput {
            tag: Some("   ".to_string()),
            ..Default::default()
        });
        assert!(out.is_err());
    }

    #[test]
    fn normalize_update_tag_rule_all_clears_tag_and_group() {
        let out = normalize_update_tag_rule(UpdateTagRuleInput {
            filter_type: Some(TagRuleFilterType::All),
            tag: Some("leftover".to_string()),
            group_id: Some(Some("g".to_string())),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(out.tag.as_deref(), Some(""));
        assert_eq!(out.group_id, Some(None));
    }
}
