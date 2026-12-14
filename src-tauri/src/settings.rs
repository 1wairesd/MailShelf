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

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use crate::models::{AppearancePatch, Channel, Theme, UpdatesPatch};

    use super::*;

    /// A unique, empty temp dir per call so tests never share state.
    fn temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("mailshelf-settings-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn missing_file_returns_defaults() {
        let dir = temp_dir();
        let settings = get(&dir);
        assert!(settings.updates.check_on_startup);
        assert!(settings.updates.auto_download);
        assert_eq!(settings.updates.check_interval_hours, 4);
        assert_eq!(settings.updates.channel, Channel::Stable);
        assert_eq!(settings.appearance.theme, Theme::System);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn corrupt_file_returns_defaults() {
        let dir = temp_dir();
        fs::write(settings_path(&dir), b"not json at all").unwrap();
        let settings = get(&dir);
        assert_eq!(settings.updates.check_interval_hours, 4);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn update_updates_persists_and_merges() {
        let dir = temp_dir();
        let patched = update_updates(
            &dir,
            &UpdatesPatch {
                check_on_startup: Some(false),
                auto_download: None,
                check_interval_hours: Some(12),
                channel: None,
            },
        )
        .unwrap();
        assert!(!patched.updates.check_on_startup);
        assert_eq!(patched.updates.check_interval_hours, 12);
        // auto_download untouched -> still default true.
        assert!(patched.updates.auto_download);

        // Reload from disk to confirm persistence.
        let reloaded = get(&dir);
        assert_eq!(reloaded.updates.check_interval_hours, 12);
        assert!(!reloaded.updates.check_on_startup);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn update_appearance_switches_theme() {
        let dir = temp_dir();
        let patched = update_appearance(
            &dir,
            &AppearancePatch {
                theme: Some(Theme::Light),
            },
        )
        .unwrap();
        assert_eq!(patched.appearance.theme, Theme::Light);
        assert_eq!(get(&dir).appearance.theme, Theme::Light);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn unknown_keys_in_file_are_ignored() {
        let dir = temp_dir();
        fs::write(
            settings_path(&dir),
            br#"{"totallyUnknown": 42, "appearance": {"theme": "dark"}}"#,
        )
        .unwrap();
        let settings = get(&dir);
        assert_eq!(settings.appearance.theme, Theme::Dark);
        // Unknown top-level key didn't break parsing; updates stay default.
        assert_eq!(settings.updates.check_interval_hours, 4);
        fs::remove_dir_all(&dir).ok();
    }
}
