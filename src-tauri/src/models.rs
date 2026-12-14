//! Serde mirrors of `shared/types.ts`.
//!
//! Field names and serialised representations match the TypeScript models
//! exactly so the existing React frontend needs no changes. Rust-side
//! validation happens in `commands/` before anything reaches the database.

use serde::{Deserialize, Serialize};
use std::str::FromStr;

// ─── Enums ────────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AccountStatus {
    Active,
    Exhausted,
    WaitingReset,
    Dead,
    Archived,
}

impl AccountStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            AccountStatus::Active => "active",
            AccountStatus::Exhausted => "exhausted",
            AccountStatus::WaitingReset => "waiting-reset",
            AccountStatus::Dead => "dead",
            AccountStatus::Archived => "archived",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "active" => Some(AccountStatus::Active),
            "exhausted" => Some(AccountStatus::Exhausted),
            "waiting-reset" => Some(AccountStatus::WaitingReset),
            "dead" => Some(AccountStatus::Dead),
            "archived" => Some(AccountStatus::Archived),
            _ => None,
        }
    }
}

impl FromStr for AccountStatus {
    type Err = ();
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortField {
    CreatedAt,
    UpdatedAt,
    Status,
    Email,
    LastUsedAt,
}

impl SortField {
    /// Column name — identical to the TS VALID_SORT_FIELDS whitelist.
    pub fn column(self) -> &'static str {
        match self {
            SortField::CreatedAt => "created_at",
            SortField::UpdatedAt => "updated_at",
            SortField::Status => "status",
            SortField::Email => "email",
            SortField::LastUsedAt => "last_used_at",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SortOrder {
    Asc,
    Desc,
}

impl SortOrder {
    pub fn as_sql(self) -> &'static str {
        match self {
            SortOrder::Asc => "ASC",
            SortOrder::Desc => "DESC",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TagRuleTrigger {
    AfterDays,
    DayOfMonth,
    DayOfWeek,
}

impl TagRuleTrigger {
    pub fn as_str(self) -> &'static str {
        match self {
            TagRuleTrigger::AfterDays => "after_days",
            TagRuleTrigger::DayOfMonth => "day_of_month",
            TagRuleTrigger::DayOfWeek => "day_of_week",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagRuleFilterType {
    Tag,
    Group,
    All,
}

impl TagRuleFilterType {
    pub fn as_str(self) -> &'static str {
        match self {
            TagRuleFilterType::Tag => "tag",
            TagRuleFilterType::Group => "group",
            TagRuleFilterType::All => "all",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    Dark,
    Light,
    System,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Channel {
    Stable,
    Beta,
}

// ─── Accounts ─────────────────────────────────────────────────────────────────

/// Account as exposed to the frontend over Tauri commands.
///
/// Deliberately carries `has_password` instead of the secret: decrypted
/// passwords are NEVER sent with list/detail payloads (that would keep every
/// plaintext password resident in renderer memory and the Zustand store). The
/// single password is fetched on demand via `accounts_reveal_password`.
#[derive(Debug, Clone, Serialize)]
pub struct Account {
    pub id: String,
    pub email: String,
    pub has_password: bool,
    pub provider: String,
    pub notes: String,
    pub tags: Vec<String>,
    pub status: AccountStatus,
    pub created_at: String,
    pub updated_at: String,
    pub last_used_at: Option<String>,
    pub archived_at: Option<String>,
}

/// Account shape used only for the explicit export action, which legitimately
/// includes decrypted passwords in the backup file. Never returned to the UI
/// list/detail commands.
#[derive(Debug, Clone, Serialize)]
pub struct ExportAccount {
    pub id: String,
    pub email: String,
    pub password: String,
    pub provider: String,
    pub notes: String,
    pub tags: Vec<String>,
    pub status: AccountStatus,
    pub created_at: String,
    pub updated_at: String,
    pub last_used_at: Option<String>,
    pub archived_at: Option<String>,
}

/// Result of an on-demand password reveal.
///
/// `state` distinguishes a recovered value (`"value"`) from "no password set"
/// (`"absent"`) and "stored but not decryptable" (`"unreadable"`), so the UI
/// never mistakes a crypto failure for a missing password.
#[derive(Debug, Clone, Serialize)]
pub struct RevealPasswordResult {
    pub state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateAccountInput {
    pub email: String,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub status: Option<AccountStatus>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateAccountInput {
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(default)]
    pub status: Option<AccountStatus>,
    /// Tri-state: absent = keep, null = clear, value = set (matches TS semantics).
    #[serde(default)]
    pub last_used_at: Option<Option<String>>,
    #[serde(default)]
    pub archived_at: Option<Option<String>>,
}

/// Frontend filter payload. Mirrors `AccountFilters` in shared/types.ts —
/// note the camelCase fields the store actually sends.
#[derive(Debug, Default, Deserialize)]
pub struct AccountFilters {
    #[serde(default)]
    pub search: Option<String>,
    /// Lenient on purpose: the TS validator downgrades anything invalid
    /// (including "all") to "no status filter".
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
    #[serde(rename = "groupId", default)]
    pub group_id: Option<String>,
    #[serde(rename = "sortBy", default, deserialize_with = "deserialize_lenient")]
    pub sort_by: Option<SortField>,
    #[serde(
        rename = "sortOrder",
        default,
        deserialize_with = "deserialize_lenient"
    )]
    pub sort_order: Option<SortOrder>,
}

/// Lenient enum deserialization: an invalid value (typo, "all", …) becomes
/// `None` so the repository applies its default — matching the TS
/// validator's downgrade behaviour instead of rejecting the whole request.
fn deserialize_lenient<'de, D, T>(deserializer: D) -> std::result::Result<Option<T>, D::Error>
where
    T: serde::Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(T::deserialize(deserializer).ok())
}

#[derive(Debug, Serialize)]
pub struct AccountStats {
    pub total: u32,
    pub active: u32,
    pub exhausted: u32,
    #[serde(rename = "waiting-reset")]
    pub waiting_reset: u32,
    pub dead: u32,
    pub archived: u32,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TagsAndCounts {
    pub all_tags: Vec<String>,
    pub tag_counts: std::collections::HashMap<String, u32>,
}

// ─── Tag rules ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct TagRule {
    pub id: String,
    pub filter_type: TagRuleFilterType,
    pub tag: String,
    pub group_id: Option<String>,
    pub from_status: AccountStatus,
    pub to_status: AccountStatus,
    pub trigger: TagRuleTrigger,
    pub trigger_value: i32,
    pub enabled: bool,
    pub created_at: String,
    pub updated_at: String,
    pub last_run_at: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct CreateTagRuleInput {
    pub filter_type: TagRuleFilterType,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub group_id: Option<String>,
    pub from_status: AccountStatus,
    pub to_status: AccountStatus,
    pub trigger: TagRuleTrigger,
    pub trigger_value: i32,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct UpdateTagRuleInput {
    #[serde(default)]
    pub filter_type: Option<TagRuleFilterType>,
    #[serde(default)]
    pub tag: Option<String>,
    /// Tri-state: absent = keep, null = clear, value = set.
    #[serde(default)]
    pub group_id: Option<Option<String>>,
    #[serde(default)]
    pub from_status: Option<AccountStatus>,
    #[serde(default)]
    pub to_status: Option<AccountStatus>,
    #[serde(default)]
    pub trigger: Option<TagRuleTrigger>,
    #[serde(default)]
    pub trigger_value: Option<i32>,
    #[serde(default)]
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagRuleRunResult {
    #[serde(rename = "ruleId")]
    pub rule_id: String,
    pub affected: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TagRulesAppliedPayload {
    pub results: Vec<TagRuleRunResult>,
    #[serde(rename = "totalAffected")]
    pub total_affected: u32,
}

// ─── Groups ───────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub color: String,
    pub position: i32,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Deserialize)]
pub struct CreateGroupInput {
    pub name: String,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub position: Option<i32>,
}

#[derive(Debug, Default, Deserialize)]
pub struct UpdateGroupInput {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub position: Option<i32>,
}

// ─── Settings ─────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(Default)]
pub struct AppSettings {
    #[serde(default)]
    pub updates: UpdatesSettings,
    #[serde(default)]
    pub appearance: AppearanceSettings,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatesSettings {
    pub check_on_startup: bool,
    pub auto_download: bool,
    pub check_interval_hours: u32,
    pub channel: Channel,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppearanceSettings {
    pub theme: Theme,
}

impl Default for UpdatesSettings {
    fn default() -> Self {
        UpdatesSettings {
            check_on_startup: true,
            auto_download: true,
            check_interval_hours: 4,
            channel: Channel::Stable,
        }
    }
}

impl Default for AppearanceSettings {
    fn default() -> Self {
        AppearanceSettings {
            theme: Theme::System,
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdatesPatch {
    #[serde(default)]
    pub check_on_startup: Option<bool>,
    #[serde(default)]
    pub auto_download: Option<bool>,
    #[serde(default)]
    pub check_interval_hours: Option<u32>,
    #[serde(default)]
    pub channel: Option<Channel>,
}

#[derive(Debug, Deserialize)]
pub struct AppearancePatch {
    #[serde(default)]
    pub theme: Option<Theme>,
}

// ─── Import / export / updater payloads ───────────────────────────────────────

#[derive(Debug, Serialize)]
pub struct ImportExportResult {
    pub success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateCheckResult {
    pub has_update: bool,
    pub current_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateAvailablePayload {
    pub version: String,
    #[serde(rename = "releaseNotes", skip_serializing_if = "Option::is_none")]
    pub release_notes: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdaterErrorPayload {
    pub message: String,
}
