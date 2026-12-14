//! Settings persistence — port of `electron/settings.ts`.
//!
//! `settings.json` lives in the app data directory. Missing files or keys
//! fall back to the same defaults the Electron version used; unknown keys in
//! the file are ignored.

use std::fs;
use std::path::Path;

use crate::error::Result;
use crate::models::{AppSettings, AppearancePatch, UpdatesPatch};

const SETTINGS_FILE: &str = "settings.json";

fn settings_path(data_dir: &Path) -> std::path::PathBuf {
    data_dir.join(SETTINGS_FILE)
}

/// Load settings, deep-merging whatever is on disk over the defaults.
/// Any read/parse problem yields the defaults — settings must never block start.
pub fn get(data_dir: &Path) -> AppSettings {
    fs::read_to_string(settings_path(data_dir))
        .ok()
        .and_then(|raw| serde_json::from_str::<AppSettings>(&raw).ok())
        .unwrap_or_default()
}

/// Apply an updates patch and persist. Returns the merged settings.
pub fn update_updates(data_dir: &Path, patch: &UpdatesPatch) -> Result<AppSettings> {
    let mut next = get(data_dir);
    if let Some(v) = patch.check_on_startup {
        next.updates.check_on_startup = v;
    }
    if let Some(v) = patch.auto_download {
        next.updates.auto_download = v;
    }
    if let Some(v) = patch.check_interval_hours {
        next.updates.check_interval_hours = v;
    }
    if let Some(v) = patch.channel {
        next.updates.channel = v;
    }
    save(data_dir, &next)?;
    Ok(next)
}

/// Apply an appearance patch and persist. Returns the merged settings.
pub fn update_appearance(data_dir: &Path, patch: &AppearancePatch) -> Result<AppSettings> {
    let mut next = get(data_dir);
    if let Some(v) = patch.theme {
        next.appearance.theme = v;
    }
    save(data_dir, &next)?;
    Ok(next)
}

fn save(data_dir: &Path, settings: &AppSettings) -> Result<()> {
    fs::create_dir_all(data_dir)?;
    let json = serde_json::to_string_pretty(settings)?;
    fs::write(settings_path(data_dir), json)?;
    Ok(())
}
