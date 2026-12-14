//! Import/export commands — replaces `electron/ipc/data.ts` handlers.
//!
//! Same JSON/CSV formats, same limits (50 MB file, 100 000 accounts),
//! validate-before-write, single-transaction import.

use std::fs;

use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

use super::validators::validate_create_account;
use super::{db, file_path_to_buf};
use crate::database::accounts::AccountRepository;
use crate::error::{AppError, Result};
use crate::models::{CreateAccountInput, ImportExportResult};

const MAX_IMPORT_FILE_SIZE: u64 = 50 * 1024 * 1024; // 50 MB
const MAX_IMPORT_ACCOUNTS: usize = 100_000;

fn today_string() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

fn cancelled() -> ImportExportResult {
    ImportExportResult {
        success: false,
        count: None,
        error: None,
    }
}

fn failed(message: &str) -> ImportExportResult {
    ImportExportResult {
        success: false,
        count: None,
        error: Some(message.to_string()),
    }
}

#[tauri::command]
pub async fn data_export(app: AppHandle) -> Result<ImportExportResult> {
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<ImportExportResult> {
        let Some(file) = app2
            .dialog()
            .file()
            .set_title("Export Accounts")
            .set_file_name(format!("mailshelf-export-{}.json", today_string()))
            .add_filter("JSON", &["json"])
            .blocking_save_file()
        else {
            return Ok(cancelled());
        };
        let path = file_path_to_buf(file);

        let accounts = db(&app2, |conn, crypto| {
            AccountRepository::export_all(conn, crypto)
        })?;
        let payload = serde_json::json!({ "version": 1, "accounts": accounts });
        fs::write(&path, serde_json::to_string_pretty(&payload)?)?;

        Ok(ImportExportResult {
            success: true,
            count: Some(accounts.len() as u32),
            error: None,
        })
    })
    .await
    .map_err(|e| AppError::Task(e.to_string()))?
}

#[tauri::command]
pub async fn data_export_csv(app: AppHandle) -> Result<ImportExportResult> {
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<ImportExportResult> {
        let Some(file) = app2
            .dialog()
            .file()
            .set_title("Export Accounts as CSV")
            .set_file_name(format!("mailshelf-export-{}.csv", today_string()))
            .add_filter("CSV", &["csv"])
            .blocking_save_file()
        else {
            return Ok(cancelled());
        };
        let path = file_path_to_buf(file);

        // Warn-free by design: CSV export contains decrypted passwords, the
        // frontend confirms before calling this (parity with Electron).
        let (csv, count) = db(&app2, |conn, crypto| {
            AccountRepository::export_csv(conn, crypto)
        })?;
        fs::write(&path, csv)?;

        Ok(ImportExportResult {
            success: true,
            count: Some(count),
            error: None,
        })
    })
    .await
    .map_err(|e| AppError::Task(e.to_string()))?
}

#[tauri::command]
pub async fn data_import(app: AppHandle) -> Result<ImportExportResult> {
    let app2 = app.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<ImportExportResult> {
        let Some(file) = app2
            .dialog()
            .file()
            .set_title("Import Accounts")
            .add_filter("JSON", &["json"])
            .blocking_pick_file()
        else {
            return Ok(cancelled());
        };
        let path = file_path_to_buf(file);

        let validated = match parse_import_file(&path) {
            Ok(v) => v,
            Err(e) => return Ok(failed(&e.to_string())),
        };

        match db(&app2, |conn, crypto| {
            AccountRepository::import(conn, crypto, &validated)
        }) {
            Ok(count) => Ok(ImportExportResult {
                success: true,
                count: Some(count),
                error: None,
            }),
            Err(e) => Ok(failed(&e.to_string())),
        }
    })
    .await
    .map_err(|e| AppError::Task(e.to_string()))?
}

/// Parses and validates a raw JSON import payload.
/// Accepts `{ version, accounts: [...] }` or a bare array.
pub(crate) fn parse_import_file(path: &std::path::Path) -> Result<Vec<CreateAccountInput>> {
    let metadata = fs::metadata(path)?;
    if metadata.len() > MAX_IMPORT_FILE_SIZE {
        return Err(AppError::validation("File too large (max 50MB)"));
    }

    let contents = fs::read_to_string(path)?;
    let data: serde_json::Value =
        serde_json::from_str(&contents).map_err(|_| AppError::validation("Invalid JSON file"))?;

    let raw_accounts = data
        .get("accounts")
        .and_then(|v| v.as_array())
        .or_else(|| data.as_array())
        .ok_or_else(|| AppError::validation("Invalid format"))?;

    if raw_accounts.len() > MAX_IMPORT_ACCOUNTS {
        return Err(AppError::validation("Too many accounts (max 100,000)"));
    }

    // Validate every account before touching the DB — reject the whole file.
    let mut accounts = Vec::with_capacity(raw_accounts.len());
    for (index, item) in raw_accounts.iter().enumerate() {
        let input: CreateAccountInput = serde_json::from_value(item.clone())
            .map_err(|_| AppError::validation(format!("Account #{}: Invalid input", index + 1)))?;
        if let Err(e) = validate_create_account(&input.email, input.notes.as_deref()) {
            return Err(AppError::validation(format!("Account #{}: {e}", index + 1)));
        }
        accounts.push(input);
    }
    Ok(accounts)
}
