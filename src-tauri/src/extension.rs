//! The browser extension ships inside the exe. Settings → Browser extension
//! writes it to a folder the user can pick in "Load unpacked", opens the
//! browser's extensions page, and shows whether the extension has talked to
//! the app yet.

use serde::Serialize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Manager};

const FILES: &[(&str, &[u8])] = &[
    ("manifest.json", include_bytes!("../../extension/manifest.json")),
    ("background.js", include_bytes!("../../extension/background.js")),
    ("detect.js", include_bytes!("../../extension/detect.js")),
    ("overlay.js", include_bytes!("../../extension/overlay.js")),
    ("popup.html", include_bytes!("../../extension/popup.html")),
    ("popup.js", include_bytes!("../../extension/popup.js")),
    ("icons/32.png", include_bytes!("../../extension/icons/32.png")),
    ("icons/128.png", include_bytes!("../../extension/icons/128.png")),
];

/// Last time (ms) the extension called the local bridge, 0 = never this run.
static LAST_SEEN: AtomicU64 = AtomicU64::new(0);

pub fn mark_seen() {
    LAST_SEEN.store(crate::engine::util::now_ms(), Ordering::Relaxed);
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtensionInfo {
    pub folder: String,
    pub saved: bool,
    pub saved_version: Option<String>,
    pub bundled_version: String,
    pub last_seen: u64,
    pub browsers: Vec<&'static str>,
}

fn version_of(manifest: &[u8]) -> Option<String> {
    let v: serde_json::Value = serde_json::from_slice(manifest).ok()?;
    v.get("version")?.as_str().map(str::to_string)
}

/// Documents\DownLite Extension: easy to find again in the folder picker,
/// and it has to stay put because the browser loads it from there.
pub fn folder(app: &AppHandle) -> PathBuf {
    app.path()
        .document_dir()
        .or_else(|_| app.path().home_dir())
        .unwrap_or_else(|_| PathBuf::from("."))
        .join("DownLite Extension")
}

pub fn info(app: &AppHandle) -> ExtensionInfo {
    let dir = folder(app);
    let saved_version = std::fs::read(dir.join("manifest.json")).ok().and_then(|b| version_of(&b));
    ExtensionInfo {
        folder: dir.to_string_lossy().to_string(),
        saved: saved_version.is_some(),
        saved_version,
        bundled_version: version_of(FILES[0].1).unwrap_or_default(),
        last_seen: LAST_SEEN.load(Ordering::Relaxed),
        browsers: ["chrome", "edge", "brave"].into_iter().filter(|b| installed(b)).collect(),
    }
}

pub fn bundled_version() -> String {
    version_of(FILES[0].1).unwrap_or_default()
}

/// The extension was saved before and this app carries a newer one: write
/// the new files. The extension notices on its next start and reloads.
pub fn refresh_saved(app: &AppHandle) {
    let dir = folder(app);
    let saved = std::fs::read(dir.join("manifest.json")).ok().and_then(|b| version_of(&b));
    if saved.is_some_and(|v| v != bundled_version()) {
        let _ = save(app);
    }
}

/// Write (or refresh) the extension files. Returns the folder.
pub fn save(app: &AppHandle) -> Result<PathBuf, String> {
    let dir = folder(app);
    for (name, bytes) in FILES {
        let path = dir.join(name);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create {}: {e}", parent.display()))?;
        }
        std::fs::write(&path, bytes).map_err(|e| format!("Cannot write {}: {e}", path.display()))?;
    }
    Ok(dir)
}

fn exe_name(browser: &str) -> Option<&'static str> {
    match browser {
        "chrome" => Some("chrome.exe"),
        "edge" => Some("msedge.exe"),
        "brave" => Some("brave.exe"),
        _ => None,
    }
}

/// Registered under "App Paths", which is also what `start <name>` uses.
#[cfg(windows)]
fn app_path(browser: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let exe = exe_name(browser)?;
    for hive in ["HKCU", "HKLM"] {
        let key = format!(r"{hive}\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\{exe}");
        let out = std::process::Command::new("reg")
            .args(["query", &key, "/ve"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .ok()?;
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(line) = text.lines().find(|l| l.contains("REG_SZ")) {
            let path = line.split("REG_SZ").nth(1)?.trim().trim_matches('"').to_string();
            if !path.is_empty() && std::path::Path::new(&path).exists() {
                return Some(path);
            }
        }
    }
    None
}

#[cfg(not(windows))]
fn app_path(_browser: &str) -> Option<String> {
    None
}

fn installed(browser: &str) -> bool {
    app_path(browser).is_some()
}

/// Open chrome://extensions (or the Edge / Brave equivalent).
pub fn open_browser(browser: &str) -> Result<(), String> {
    let path = app_path(browser).ok_or("That browser is not installed")?;
    let page = match browser {
        "edge" => "edge://extensions",
        "brave" => "brave://extensions",
        _ => "chrome://extensions",
    };
    std::process::Command::new(path)
        .arg(page)
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Could not open the browser: {e}"))
}
