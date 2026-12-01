//! The small panel a left click on the tray icon opens: total speed, the
//! running downloads and Resume all / Stop all / Open app.
//!
//! It is a second, borderless window (`ui/tray.html`) that is built the
//! first time it is needed and then only shown and hidden. It gets progress
//! only while it is on screen: a task started on show pushes a compact
//! snapshot twice a second and stops as soon as the panel hides.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Serialize;
use tauri::{
    AppHandle, Emitter, LogicalSize, Manager, PhysicalPosition, PhysicalSize, Position, Size, WebviewUrl,
    WebviewWindow, WebviewWindowBuilder,
};

use crate::engine::DownloadManager;
use crate::torrent::TorrentHub;

pub const LABEL: &str = "tray";
const WIDTH: f64 = 380.0;
const START_HEIGHT: f64 = 220.0;
const MAX_ITEMS: usize = 20;
/// After a blur hid the panel, a click on the tray icon is the same click
/// that stole the focus: it closes the panel, it does not reopen it.
const REOPEN_GUARD_MS: u64 = 350;
/// Ignore focus changes right after showing (the window is still activating).
const SHOW_GRACE_MS: u64 = 200;

/// Where the tray icon is (physical pixels): x, y, width, height.
type Anchor = (f64, f64, f64, f64);

static ANCHOR: Mutex<Option<Anchor>> = Mutex::new(None);
/// Bumped on every show and hide; the snapshot task ends when it changes.
static GENERATION: AtomicU64 = AtomicU64::new(0);
static SHOWN_AT: AtomicU64 = AtomicU64::new(0);
static BLUR_HID_AT: AtomicU64 = AtomicU64::new(0);
/// The window is being built; a second click must not build another.
static BUILDING: Mutex<bool> = Mutex::new(false);

fn now() -> u64 {
    crate::engine::util::now_ms()
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Item {
    id: String,
    name: String,
    /// 0..1, or null when the size is not known yet.
    progress: Option<f64>,
    speed: u64,
    up_speed: u64,
    seeding: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    down: u64,
    up: u64,
    /// Downloads that are connecting or transferring.
    active: usize,
    queued: usize,
    can_resume: bool,
    can_stop: bool,
    items: Vec<Item>,
    /// Running ones that did not fit in `items`.
    more: usize,
}

fn snapshot(app: &AppHandle) -> Option<Snapshot> {
    let mgr = app.try_state::<Arc<DownloadManager>>()?;
    let hub = app.try_state::<Arc<TorrentHub>>()?;
    let mut snap = Snapshot {
        down: 0,
        up: 0,
        active: 0,
        queued: 0,
        can_resume: false,
        can_stop: false,
        items: Vec::new(),
        more: 0,
    };
    let mut running: Vec<Item> = Vec::new();
    for d in mgr.list() {
        snap.down += d.speed;
        use crate::engine::model::Status;
        match d.status {
            Status::Connecting | Status::Downloading => {
                snap.active += 1;
                snap.can_stop = true;
                running.push(Item {
                    id: d.id,
                    name: d.file_name,
                    progress: d.total_size.filter(|t| *t > 0).map(|t| (d.downloaded as f64 / t as f64).min(1.0)),
                    speed: d.speed,
                    up_speed: 0,
                    seeding: false,
                });
            }
            Status::Queued | Status::Waiting => {
                snap.queued += 1;
                snap.can_stop = true;
            }
            Status::Paused | Status::Error => snap.can_resume = true,
            Status::Completed => {}
        }
    }
    for t in hub.list() {
        snap.down += t.speed;
        snap.up += t.upload_speed;
        if t.seeding {
            snap.can_stop = true;
            running.push(Item {
                id: t.id,
                name: t.file_name,
                progress: None,
                speed: 0,
                up_speed: t.upload_speed,
                seeding: true,
            });
            continue;
        }
        match t.status {
            "downloading" | "connecting" => {
                snap.active += 1;
                snap.can_stop = true;
                running.push(Item {
                    id: t.id,
                    name: t.file_name,
                    progress: t.total_size.filter(|n| *n > 0).map(|n| (t.downloaded as f64 / n as f64).min(1.0)),
                    speed: t.speed,
                    up_speed: t.upload_speed,
                    seeding: false,
                });
            }
            "paused" | "error" => snap.can_resume = true,
            _ => {}
        }
    }
    snap.more = running.len().saturating_sub(MAX_ITEMS);
    running.truncate(MAX_ITEMS);
    snap.items = running;
    Some(snap)
}

fn window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(LABEL)
}

fn is_visible(app: &AppHandle) -> bool {
    window(app).is_some_and(|w| w.is_visible().unwrap_or(false))
}

/// Left click on the tray icon: open the panel, or close it when it is open.
pub fn toggle(app: &AppHandle, anchor: Option<Anchor>) {
    if is_visible(app) {
        hide(app);
        return;
    }
    if now().saturating_sub(BLUR_HID_AT.load(Ordering::Relaxed)) < REOPEN_GUARD_MS {
        return;
    }
    show(app, anchor);
}

pub fn show(app: &AppHandle, anchor: Option<Anchor>) {
    if anchor.is_some() {
        *ANCHOR.lock().unwrap() = anchor;
    }
    if let Some(w) = window(app) {
        reveal(app, &w);
        return;
    }
    // First use: build the window hidden. The page tells us when it has
    // drawn (`ready`), so it never flashes empty.
    {
        let mut building = BUILDING.lock().unwrap();
        if *building {
            return;
        }
        *building = true;
    }
    let app = app.clone();
    // Not on the event-loop thread: window creation can deadlock there.
    std::thread::spawn(move || {
        let built = WebviewWindowBuilder::new(&app, LABEL, WebviewUrl::App("tray.html".into()))
            .title("DownLite")
            .inner_size(WIDTH, START_HEIGHT)
            .decorations(false)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            .always_on_top(true)
            .skip_taskbar(true)
            .shadow(true)
            .visible(false)
            .build();
        if let Err(e) = built {
            eprintln!("tray panel: {e}");
        }
        *BUILDING.lock().unwrap() = false;
    });
}

/// The page is drawn and sized: show it.
pub fn ready(app: &AppHandle) {
    if let Some(w) = window(app) {
        reveal(app, &w);
    }
}

fn reveal(app: &AppHandle, w: &WebviewWindow) {
    place(app, w);
    SHOWN_AT.store(now(), Ordering::Relaxed);
    let _ = w.show();
    let _ = w.set_focus();
    // The page re-reads the theme and starts drawing.
    let _ = w.emit("tray:show", ());
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(500));
        loop {
            tick.tick().await;
            if GENERATION.load(Ordering::SeqCst) != generation || !is_visible(&app) {
                break;
            }
            if let Some(snap) = snapshot(&app) {
                let _ = app.emit_to(LABEL, "tray:update", snap);
            }
        }
    });
}

pub fn hide(app: &AppHandle) {
    GENERATION.fetch_add(1, Ordering::SeqCst);
    if let Some(w) = window(app) {
        let _ = w.hide();
    }
}

/// The panel lost the focus: close it.
pub fn on_blur(app: &AppHandle) {
    if !is_visible(app) || now().saturating_sub(SHOWN_AT.load(Ordering::Relaxed)) < SHOW_GRACE_MS {
        return;
    }
    BLUR_HID_AT.store(now(), Ordering::Relaxed);
    hide(app);
}

/// The page measured its content: resize, keeping the edge next to the
/// taskbar where it is.
pub fn resize(app: &AppHandle, height: f64) {
    let Some(w) = window(app) else { return };
    let h = height.clamp(120.0, 560.0);
    let _ = w.set_size(Size::Logical(LogicalSize::new(WIDTH, h)));
    if w.is_visible().unwrap_or(false) {
        place(app, &w);
    }
}

/// Put the panel next to the tray icon, inside the work area of its monitor.
fn place(app: &AppHandle, w: &WebviewWindow) {
    let Ok(size) = w.outer_size() else { return };
    let anchor = *ANCHOR.lock().unwrap();
    let monitor = anchor
        .and_then(|(x, y, aw, ah)| app.monitor_from_point(x + aw / 2.0, y + ah / 2.0).ok().flatten())
        .or_else(|| app.primary_monitor().ok().flatten());
    let Some(monitor) = monitor else { return };
    let scale = monitor.scale_factor();
    let work = monitor.work_area();
    let (left, top) = (work.position.x as f64, work.position.y as f64);
    let (right, bottom) = (left + work.size.width as f64, top + work.size.height as f64);
    let (pw, ph) = (size.width as f64, size.height as f64);
    let gap = 8.0 * scale;

    let (mut x, mut y) = match anchor {
        Some((ax, ay, aw, ah)) => {
            let x = ax + aw / 2.0 - pw / 2.0;
            // Icon in the lower half of the screen (taskbar at the bottom):
            // open upwards. Otherwise open downwards.
            let y = if ay + ah / 2.0 > top + (bottom - top) / 2.0 { ay - ph - gap } else { ay + ah + gap };
            (x, y)
        }
        None => (right - pw - gap, bottom - ph - gap),
    };
    x = x.clamp(left + gap, (right - pw - gap).max(left + gap));
    y = y.clamp(top + gap, (bottom - ph - gap).max(top + gap));
    let _ = w.set_position(Position::Physical(PhysicalPosition::new(x.round() as i32, y.round() as i32)));
}

/// Anchor from a tray event rect (physical position and size).
pub fn anchor_from(rect: &tauri::Rect, scale: f64) -> Anchor {
    let p: PhysicalPosition<f64> = rect.position.to_physical(scale);
    let s: PhysicalSize<f64> = rect.size.to_physical(scale);
    (p.x, p.y, s.width, s.height)
}
