//! Hourly tag-rule scheduler — port of `electron/scheduler.ts`.
//!
//! Runs the rules immediately on startup, then every hour, emitting
//! `tagRules:applied` to the frontend whenever accounts were actually changed
//! (same event name and payload shape as the Electron version).

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tauri::{Emitter, Manager};

use crate::state::AppState;

const TICK: Duration = Duration::from_secs(1);
const INTERVAL: Duration = Duration::from_secs(60 * 60); // 1 hour

static SHUTDOWN: AtomicBool = AtomicBool::new(false);

/// Start the scheduler thread. Call once from app setup.
pub fn start(app: tauri::AppHandle) {
    std::thread::Builder::new()
        .name("mailshelf-scheduler".into())
        .spawn(move || loop {
            run_and_notify(&app);

            // Sleep in one-second increments so shutdown stays responsive.
            let mut waited = Duration::ZERO;
            while waited < INTERVAL {
                if SHUTDOWN.load(Ordering::Relaxed) {
                    return;
                }
                std::thread::sleep(TICK);
                waited += TICK;
            }
        })
        .ok();
}

/// Ask the scheduler thread to stop (called on app exit).
pub fn request_shutdown() {
    SHUTDOWN.store(true, Ordering::Relaxed);
}

fn run_and_notify(app: &tauri::AppHandle) {
    let Some(state) = app.try_state::<AppState>() else {
        return;
    };

    match state.with_db(|conn, _crypto| crate::database::tag_rules::TagRulesRepository::run(conn)) {
        Ok(results) => {
            let total: u32 = results.iter().map(|r| r.affected).sum();
            if total > 0 {
                log::info!("[Scheduler] Tag rules ran: {total} account(s) updated");
                let payload = crate::models::TagRulesAppliedPayload {
                    results,
                    total_affected: total,
                };
                if let Err(err) = app.emit("tagRules:applied", payload) {
                    log::error!("[Scheduler] Failed to emit tagRules:applied: {err}");
                }
            }
        }
        Err(err) => log::error!("[Scheduler] Tag rules error: {err}"),
    }
}
