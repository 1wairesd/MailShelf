//! MailShelf updater — the official Tauri signed updater.
//!
//! Uses `tauri-plugin-updater`, which downloads a static JSON update manifest,
//! fetches the platform artifact, and verifies its minisign signature against
//! the public key embedded in `tauri.conf.json` (`plugins.updater.pubkey`)
//! BEFORE anything is installed. Signature verification cannot be turned off
//! from application code: there is no `dangerous_insecure_*` flag set here and
//! the transport is always `https`.
//!
//! Release channels map to different GitHub Releases manifest URLs:
//! - stable → `releases/latest/download/latest.json`
//!   (GitHub resolves `latest` to the newest non-prerelease automatically)
//! - beta   → `releases/download/beta/beta.json`
//!   (a rolling `beta` tag that the release workflow force-moves to the newest
//!   prerelease, so a fixed URL always points at the newest beta manifest)
//!
//! Platform behaviour on install:
//! - Windows: `install()` launches the signed NSIS/MSI installer, which replaces
//!   the app and relaunches it (updater `installMode = "passive"`).
//! - macOS / Linux: the bundle is replaced in place and the user relaunches to
//!   run the new version. That is a UX limitation, never a way to skip the
//!   signature check (the bytes are already verified before this point).

use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Updater, UpdaterExt};
use url::Url;

use crate::error::{AppError, Result};
use crate::models::{Channel, UpdateAvailablePayload, UpdateCheckResult, UpdaterErrorPayload};
use crate::state::AppState;

/// GitHub owner/repo — mirrors the `repository` field in package.json.
const OWNER_REPO: &str = "1wairesd/MailShelf";
const RELEASES_PAGE: &str = "https://github.com/1wairesd/MailShelf/releases/latest";

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// The static update-manifest endpoint for a release channel.
pub fn endpoint_for(channel: Channel) -> Url {
    let raw = match channel {
        Channel::Stable => {
            format!("https://github.com/{OWNER_REPO}/releases/latest/download/latest.json")
        }
        Channel::Beta => {
            format!("https://github.com/{OWNER_REPO}/releases/download/beta/beta.json")
        }
    };
    // Both URLs are static literals known at compile time; parsing can never fail.
    Url::parse(&raw).expect("static updater endpoint must parse")
}

fn current_channel(app: &AppHandle) -> Channel {
    app.try_state::<AppState>()
        .map(|state| crate::settings::get(&state.data_dir).updates.channel)
        .unwrap_or(Channel::Stable)
}

fn updater_for(app: &AppHandle, channel: Channel) -> Result<Updater> {
    app.updater_builder()
        .endpoints(vec![endpoint_for(channel)])
        .map_err(|e| AppError::Http(e.to_string()))?
        .build()
        .map_err(|e| AppError::Http(e.to_string()))
}

fn version_tag(v: &str) -> String {
    if v.starts_with('v') {
        v.to_string()
    } else {
        format!("v{v}")
    }
}

fn error_result(current: &str, message: &str) -> UpdateCheckResult {
    UpdateCheckResult {
        has_update: false,
        current_version: version_tag(current),
        latest_version: None,
        release_url: None,
        error: Some(message.to_string()),
    }
}

fn emit_error(app: &AppHandle, message: &str) {
    let _ = app.emit(
        "updater:error",
        UpdaterErrorPayload {
            message: message.to_string(),
        },
    );
}

/// One signed update check for the Settings page. Network / manifest / signature
/// errors are returned through the `error` field (Electron parity), never panics.
pub async fn check(app: &AppHandle) -> UpdateCheckResult {
    let channel = current_channel(app);
    let current = app.package_info().version.to_string();
    let updater = match updater_for(app, channel) {
        Ok(u) => u,
        Err(e) => return error_result(&current, &e.to_string()),
    };
    match updater.check().await {
        Ok(Some(update)) => UpdateCheckResult {
            has_update: true,
            current_version: version_tag(&current),
            latest_version: Some(version_tag(&update.version)),
            release_url: Some(RELEASES_PAGE.to_string()),
            error: None,
        },
        Ok(None) => UpdateCheckResult {
            has_update: false,
            current_version: version_tag(&current),
            latest_version: None,
            release_url: Some(RELEASES_PAGE.to_string()),
            error: None,
        },
        Err(e) => error_result(&current, &e.to_string()),
    }
}

/// Check and emit the renderer events the frontend listens for
/// (`updater:update-available` / `updater:update-not-available` / `updater:error`).
pub async fn check_and_emit(app: &AppHandle) -> UpdateCheckResult {
    let channel = current_channel(app);
    let current = app.package_info().version.to_string();
    let updater = match updater_for(app, channel) {
        Ok(u) => u,
        Err(e) => {
            let result = error_result(&current, &e.to_string());
            if let Some(msg) = &result.error {
                emit_error(app, msg);
            }
            return result;
        }
    };
    match updater.check().await {
        Ok(Some(update)) => {
            let _ = app.emit(
                "updater:update-available",
                UpdateAvailablePayload {
                    version: update.version.clone(),
                    release_notes: update.body.clone(),
                },
            );
            UpdateCheckResult {
                has_update: true,
                current_version: version_tag(&current),
                latest_version: Some(version_tag(&update.version)),
                release_url: Some(RELEASES_PAGE.to_string()),
                error: None,
            }
        }
        Ok(None) => {
            let _ = app.emit("updater:update-not-available", ());
            UpdateCheckResult {
                has_update: false,
                current_version: version_tag(&current),
                latest_version: None,
                release_url: Some(RELEASES_PAGE.to_string()),
                error: None,
            }
        }
        Err(e) => {
            let msg = e.to_string();
            emit_error(app, &msg);
            error_result(&current, &msg)
        }
    }
}

/// Download the update, VERIFY its minisign signature against the embedded public
/// key, then install it. On failure the frontend receives `updater:error`.
pub async fn install(app: &AppHandle) -> Result<()> {
    let channel = current_channel(app);
    let updater = updater_for(app, channel)?;
    let update = updater
        .check()
        .await
        .map_err(|e| AppError::Http(e.to_string()))?
        .ok_or_else(|| AppError::Validation("No update available on this channel".into()))?;

    let progress_app = app.clone();
    let mut downloaded: u64 = 0;
    // `download` finishes with `verify()` — a bad signature is a hard error here
    // and nothing is installed.
    let bytes = update
        .download(
            move |chunk, total| {
                downloaded += chunk as u64;
                if let Some(total) = total {
                    let percent = if total > 0 {
                        ((downloaded as f64 / total as f64) * 100.0).round() as u32
                    } else {
                        100
                    };
                    let _ = progress_app.emit(
                        "updater:download-progress",
                        serde_json::json!({ "percent": percent }),
                    );
                }
            },
            || {},
        )
        .await
        .map_err(|e| {
            let msg = format!("download/verify failed: {e}");
            emit_error(app, &msg);
            AppError::Http(msg)
        })?;

    // Reaching this line means the artifact's signature matched the embedded
    // public key, so the payload is authentic.
    let _ = app.emit(
        "updater:update-downloaded",
        serde_json::json!({ "version": update.version.clone() }),
    );

    update.install(bytes).map_err(|e| {
        let msg = format!("install failed: {e}");
        emit_error(app, &msg);
        AppError::Http(msg)
    })?;

    #[cfg(not(windows))]
    log::info!(
        "[Updater] Installed v{}; relaunch MailShelf to finish.",
        update.version
    );
    Ok(())
}

/// Start the periodic update-check thread (production builds only, matching the
/// Electron behaviour of skipping the auto-updater in dev).
pub fn start_periodic(app: AppHandle) {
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
                    let handle = app.clone();
                    let _ = tauri::async_runtime::block_on(check_and_emit(&handle));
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
                        let handle = app.clone();
                        let _ = tauri::async_runtime::block_on(check_and_emit(&handle));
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

#[cfg(test)]
mod tests {
    use super::endpoint_for;
    use crate::models::Channel;

    #[test]
    fn stable_endpoint_tracks_the_latest_non_prerelease() {
        assert_eq!(
            endpoint_for(Channel::Stable).as_str(),
            "https://github.com/1wairesd/MailShelf/releases/latest/download/latest.json"
        );
    }

    #[test]
    fn beta_endpoint_uses_the_rolling_beta_tag() {
        assert_eq!(
            endpoint_for(Channel::Beta).as_str(),
            "https://github.com/1wairesd/MailShelf/releases/download/beta/beta.json"
        );
    }

    #[test]
    fn endpoints_use_https() {
        // The updater refuses non-https transport unless explicitly opted in, and
        // we never opt in. Both channels must be https.
        assert_eq!(endpoint_for(Channel::Stable).scheme(), "https");
        assert_eq!(endpoint_for(Channel::Beta).scheme(), "https");
    }
}
