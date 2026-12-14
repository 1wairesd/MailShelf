//! Update checking against the GitHub Releases API.
//!
//! The Electron version used electron-updater with `latest*.yml` feeds. Those
//! assets are incompatible with Tauri and the signing keys are not in the
//! repository, so this implementation:
//! - queries the GitHub API directly (stable → `/releases/latest`,
//!   beta → first entry of `/releases`),
//! - emits the SAME renderer events the frontend already listens to
//!   (`updater:update-available`, `updater:update-not-available`,
//!   `updater:error`),
//! - never installs silently — `updater_install` opens the release page.
//!   This is a documented limitation, not a disabled security check.

use std::cmp::Ordering;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use tauri::{Emitter, Manager};

use crate::error::{AppError, Result};
use crate::models::{Channel, UpdateAvailablePayload, UpdateCheckResult, UpdaterErrorPayload};
use crate::state::AppState;

/// GitHub owner/repo — mirrors the `repository` field in package.json.
const OWNER_REPO: &str = "1wairesd/MailShelf";
const USER_AGENT: &str = "MailShelf-UpdateCheck";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const RELEASES_BASE: &str = "https://api.github.com/repos";

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Port of `compareVersions` from `electron/ipc/app.ts`.
pub fn compare_versions(a: &str, b: &str) -> Ordering {
    let parse = |v: &str| -> Vec<u64> {
        v.split('.')
            .filter_map(|part| part.trim().parse::<u64>().ok())
            .collect()
    };
    let pa = parse(a);
    let pb = parse(b);

    for i in 0..pa.len().max(pb.len()) {
        let da = pa.get(i).copied().unwrap_or(0);
        let db = pb.get(i).copied().unwrap_or(0);
        if da != db {
            return if da > db {
                Ordering::Greater
            } else {
                Ordering::Less
            };
        }
    }
    Ordering::Equal
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout(REQUEST_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
}

fn fetch_latest_release(channel: Channel) -> Result<serde_json::Value> {
    let url = match channel {
        Channel::Stable => format!("{RELEASES_BASE}/{OWNER_REPO}/releases/latest"),
        // Beta: first entry of the releases list, which includes pre-releases.
        Channel::Beta => format!("{RELEASES_BASE}/{OWNER_REPO}/releases?per_page=1"),
    };

    let response = agent()
        .get(&url)
        .call()
        .map_err(|e| AppError::Http(e.to_string()))?;
    let body = response
        .into_string()
        .map_err(|e| AppError::Http(e.to_string()))?;
    let json: serde_json::Value =
        serde_json::from_str(&body).map_err(|e| AppError::Http(e.to_string()))?;
    Ok(json)
}

/// Perform one update check and return the result the frontend displays.
/// Network/parse failures are reported through the `error` field (Electron
/// parity) rather than as IPC rejections.
pub fn check(app: &tauri::AppHandle, current_version: &str) -> UpdateCheckResult {
    let channel = app
        .try_state::<AppState>()
        .map(|state| crate::settings::get(&state.data_dir).updates.channel)
        .unwrap_or(Channel::Stable);

    let current = current_version.trim_start_matches('v');

    match fetch_latest_release(channel) {
        Ok(release) => {
            let tag = release
                .get("tag_name")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if tag.is_empty() {
                let message = release
                    .get("message")
                    .and_then(|v| v.as_str())
                    .unwrap_or("No tag_name in response");
                return error_result(current_version, message);
            }

            let latest = tag.trim_start_matches('v');
            let has_update =
                latest != current && compare_versions(latest, current) == Ordering::Greater;

            UpdateCheckResult {
                has_update,
                current_version: format!("v{current}"),
                latest_version: Some(format!("v{latest}")),
                release_url: release
                    .get("html_url")
                    .and_then(|v| v.as_str())
                    .map(String::from)
                    .or_else(|| Some(format!("https://github.com/{OWNER_REPO}/releases/latest"))),
                error: None,
            }
        }
        Err(err) => error_result(current_version, &err.to_string()),
    }
}

fn error_result(current_version: &str, message: &str) -> UpdateCheckResult {
    UpdateCheckResult {
        has_update: false,
        current_version: format!("v{}", current_version.trim_start_matches('v')),
        latest_version: None,
        release_url: None,
        error: Some(message.to_string()),
    }
}

/// Check and emit the renderer events the frontend listens for.
/// Returns the check result so callers can forward it to the UI.
pub fn check_and_emit(app: &tauri::AppHandle) -> UpdateCheckResult {
    let version = app.package_info().version.to_string();
    let result = check(app, &version);

    match &result.error {
        Some(message) => {
            log::error!("[Updater] Error: {message}");
            let _ = app.emit(
                "updater:error",
                UpdaterErrorPayload {
                    message: message.clone(),
                },
            );
        }
        None => {
            if result.has_update {
                if let Some(latest) = &result.latest_version {
                    let _ = app.emit(
                        "updater:update-available",
                        UpdateAvailablePayload {
                            version: latest.trim_start_matches('v').to_string(),
                            release_notes: None,
                        },
                    );
                }
            } else {
                let _ = app.emit("updater:update-not-available", ());
            }
        }
    }

    result
}

/// Start the periodic update-check thread (production builds only, matching
/// the Electron behaviour of skipping the auto-updater in dev).
pub fn start_periodic(app: tauri::AppHandle) {
    if cfg!(debug_assertions) {
        return;
    }

    std::thread::Builder::new()
        .name("mailshelf-updater".into())
        .spawn(move || {
            // Startup check, honouring the user's setting.
            if let Some(state) = app.try_state::<AppState>() {
                if crate::settings::get(&state.data_dir)
                    .updates
                    .check_on_startup
                {
                    check_and_emit(&app);
                }
            }

            let mut deadline: Option<Instant> = None;
            let mut last_interval_hours: Option<u32> = None;

            loop {
                // Sleep up to a minute, watching for shutdown.
                let mut waited = Duration::ZERO;
                while waited < Duration::from_secs(60) {
                    if SHUTDOWN.load(AtomicOrdering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                    waited += Duration::from_secs(1);
                }

                let hours = app
                    .try_state::<AppState>()
                    .map(|state| {
                        crate::settings::get(&state.data_dir)
                            .updates
                            .check_interval_hours
                    })
                    .unwrap_or(4);

                if hours == 0 {
                    // Manual-only mode.
                    deadline = None;
                    last_interval_hours = Some(0);
                    continue;
                }

                // Re-arm when the interval setting changed.
                if last_interval_hours != Some(hours) {
                    deadline = Some(Instant::now() + Duration::from_secs(hours as u64 * 3600));
                    last_interval_hours = Some(hours);
                }

                if let Some(at) = deadline {
                    if Instant::now() >= at {
                        check_and_emit(&app);
                        deadline = Some(Instant::now() + Duration::from_secs(hours as u64 * 3600));
                    }
                }
            }
        })
        .ok();
}

/// Ask the updater thread to stop (called on app exit).
pub fn request_shutdown() {
    SHUTDOWN.store(true, AtomicOrdering::Relaxed);
}

/// "Install" — open the latest release page in the default browser.
/// Silent binary replacement is intentionally not implemented (see module docs).
pub fn install() -> Result<()> {
    let url = format!("https://github.com/{OWNER_REPO}/releases/latest");
    open::that(&url).map_err(|e| AppError::Http(e.to_string()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cmp::Ordering;

    use super::compare_versions;

    #[test]
    fn detects_newer_and_older() {
        assert_eq!(compare_versions("1.0.1", "1.0.0"), Ordering::Greater);
        assert_eq!(compare_versions("1.0.0", "1.0.1"), Ordering::Less);
        assert_eq!(compare_versions("2.0.0", "1.9.9"), Ordering::Greater);
    }

    #[test]
    fn equal_versions_compare_equal() {
        assert_eq!(compare_versions("1.2.3", "1.2.3"), Ordering::Equal);
    }

    #[test]
    fn missing_segments_treated_as_zero() {
        assert_eq!(compare_versions("1.2", "1.2.0"), Ordering::Equal);
        assert_eq!(compare_versions("1", "1.0.1"), Ordering::Less);
    }

    #[test]
    fn leading_v_and_whitespace_are_ignored_by_callers() {
        // compare_versions itself trims each numeric segment.
        assert_eq!(compare_versions("1.0.0", "1.0.0"), Ordering::Equal);
        assert_eq!(compare_versions(" 1.0.0 ", "1.0.0"), Ordering::Equal);
    }

    #[test]
    fn non_numeric_segments_are_skipped() {
        // "0-beta" fails to parse and is dropped, so [1,0,0-beta] ~ [1,0].
        assert_eq!(compare_versions("1.0.0-beta", "1.0.0"), Ordering::Equal);
    }
}
