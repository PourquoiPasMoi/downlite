//! What to do when downloads are done: exit the app, put the PC to sleep or
//! shut it down. Used by the scheduler and by the one-shot "when everything
//! finishes" choice in the toolbar.
//!
//! Sleep and shut down never happen at once. Shut down is handed to Windows
//! with a 60 second timer (`shutdown /s /t 60`, which `shutdown /a` cancels).
//! Sleep waits 20 seconds inside the app. The window shows a banner with a
//! Cancel button for both.
//!
//! Test builds (another app identifier) and any run with `DOWNLITE_POWER_LOG`
//! set never sleep or shut down: the command that would have run is appended to
//! a log file instead.

use std::io::Write;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio_util::sync::CancellationToken;

const SLEEP_GRACE: u64 = 20;
const SHUTDOWN_GRACE: u64 = 60;

struct Pending {
    action: &'static str,
    /// Unix milliseconds when it happens.
    at: u64,
    cancel: CancellationToken,
}

static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct PendingView {
    pub action: &'static str,
    pub at: u64,
}

pub fn pending() -> Option<PendingView> {
    PENDING.lock().unwrap().as_ref().map(|p| PendingView { action: p.action, at: p.at })
}

fn dry_run(app: &AppHandle) -> bool {
    std::env::var_os("DOWNLITE_POWER_LOG").is_some() || app.config().identifier != crate::REAL_IDENTIFIER
}

/// Run a system command, or only record it in a dry run.
fn exec(app: &AppHandle, program: &str, args: &[&str]) {
    if dry_run(app) {
        let path = std::env::var_os("DOWNLITE_POWER_LOG").map(PathBuf::from).unwrap_or_else(|| {
            app.path().app_data_dir().map(|d| d.join("power.log")).unwrap_or_else(|_| PathBuf::from("power.log"))
        });
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(path) {
            let _ = writeln!(f, "{program} {}", args.join(" "));
        }
        return;
    }
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // no console window
    }
    let _ = cmd.spawn();
}

fn announce(app: &AppHandle) {
    // A hidden window cannot show the banner; it asks again when it comes back.
    if crate::ui_visible(app) {
        let _ = app.emit("power:changed", pending());
    }
}

/// Carry out `action` ("exit", "sleep" or "shutdown"; anything else does nothing).
pub fn run(app: &AppHandle, action: &str, reason: &str) {
    match action {
        "exit" => app.exit(0),
        "sleep" => {
            let cancel = CancellationToken::new();
            let at = crate::engine::util::now_ms() + SLEEP_GRACE * 1000;
            if let Some(old) = PENDING.lock().unwrap().replace(Pending { action: "sleep", at, cancel: cancel.clone() }) {
                old.cancel.cancel();
            }
            announce(app);
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(SLEEP_GRACE)) => {
                        *PENDING.lock().unwrap() = None;
                        announce(&app);
                        exec(&app, "rundll32.exe", &["powrprof.dll,SetSuspendState", "0,1,0"]);
                    }
                    _ = cancel.cancelled() => {}
                }
            });
        }
        "shutdown" => {
            let at = crate::engine::util::now_ms() + SHUTDOWN_GRACE * 1000;
            let timer = SHUTDOWN_GRACE.to_string();
            exec(app, "shutdown", &["/s", "/t", &timer, "/c", reason]);
            let cancel = CancellationToken::new();
            if let Some(old) = PENDING.lock().unwrap().replace(Pending { action: "shutdown", at, cancel: cancel.clone() }) {
                old.cancel.cancel();
            }
            announce(app);
            // The banner goes away once the time is up (Windows is on its way down, or this was a dry run).
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                tokio::select! {
                    _ = tokio::time::sleep(Duration::from_secs(SHUTDOWN_GRACE + 2)) => {
                        *PENDING.lock().unwrap() = None;
                        announce(&app);
                    }
                    _ = cancel.cancelled() => {}
                }
            });
        }
        _ => {}
    }
}

/// Stop a sleep or shut down that is counting down. True when there was one.
pub fn cancel(app: &AppHandle) -> bool {
    let Some(p) = PENDING.lock().unwrap().take() else { return false };
    p.cancel.cancel();
    if p.action == "shutdown" {
        exec(app, "shutdown", &["/a"]);
    }
    announce(app);
    true
}
