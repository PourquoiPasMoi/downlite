//! Tauri commands: the whole API the UI uses. Keep the UI on this surface
//! only, so it can be redesigned without touching the engine.

use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use crate::engine::model::{DownloadView, ProbeInfo, Settings};
use crate::engine::DownloadManager;

type Mgr<'a> = State<'a, Arc<DownloadManager>>;

#[tauri::command]
pub async fn probe_url(
    mgr: Mgr<'_>,
    url: String,
    headers: Option<Vec<(String, String)>>,
) -> Result<ProbeInfo, String> {
    mgr.probe_url(&url, &headers.unwrap_or_default()).await
}

#[tauri::command]
pub async fn add_download(
    mgr: Mgr<'_>,
    url: String,
    file_name: Option<String>,
    save_dir: Option<String>,
    start: Option<bool>,
    headers: Option<Vec<(String, String)>>,
) -> Result<DownloadView, String> {
    let mgr: Arc<DownloadManager> = mgr.inner().clone();
    mgr.add(url, file_name, save_dir, start.unwrap_or(true), headers.unwrap_or_default())
        .await
}

#[tauri::command]
pub fn list_downloads(mgr: Mgr<'_>) -> Vec<DownloadView> {
    mgr.list()
}

#[tauri::command]
pub fn start_download(mgr: Mgr<'_>, id: String) -> Result<(), String> {
    mgr.inner().start(&id)
}

#[tauri::command]
pub fn pause_download(mgr: Mgr<'_>, id: String) -> Result<(), String> {
    mgr.pause(&id)
}

#[tauri::command]
pub fn start_all(mgr: Mgr<'_>) {
    mgr.inner().start_all()
}

#[tauri::command]
pub fn pause_all(mgr: Mgr<'_>) {
    mgr.pause_all()
}

#[tauri::command]
pub fn remove_download(mgr: Mgr<'_>, id: String, delete_file: Option<bool>) -> Result<(), String> {
    mgr.inner().remove(&id, delete_file.unwrap_or(false))
}

#[tauri::command]
pub fn restart_download(mgr: Mgr<'_>, id: String) -> Result<(), String> {
    mgr.inner().restart(&id)
}

#[tauri::command]
pub fn remove_completed(mgr: Mgr<'_>) -> usize {
    mgr.remove_completed()
}

#[tauri::command]
pub async fn update_url(mgr: Mgr<'_>, id: String, url: String) -> Result<(), String> {
    mgr.update_url(&id, url).await
}

/// Custom title bar buttons. Returns whether the window is now maximized.
#[tauri::command]
pub fn window_action(window: tauri::WebviewWindow, action: String) -> Result<bool, String> {
    let res = match action.as_str() {
        "minimize" => window.minimize(),
        "maximize" => {
            if window.is_maximized().unwrap_or(false) {
                window.unmaximize()
            } else {
                window.maximize()
            }
        }
        // Goes through CloseRequested, so "keep running in the tray" still applies.
        "close" => window.close(),
        "state" => Ok(()),
        other => return Err(format!("unknown window action {other}")),
    };
    res.map_err(|e| e.to_string())?;
    Ok(window.is_maximized().unwrap_or(false))
}

#[tauri::command]
pub fn open_release_page(app: AppHandle, url: String) -> Result<(), String> {
    let allowed = format!("https://github.com/{}/", crate::updater::REPO);
    if !url.starts_with(&allowed) {
        return Err("Not a release page of this app".into());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn app_version() -> &'static str {
    crate::updater::VERSION
}

#[tauri::command]
pub async fn check_update() -> Result<crate::updater::UpdateInfo, String> {
    crate::updater::check().await
}

#[tauri::command]
pub async fn install_update(app: AppHandle) -> Result<(), String> {
    crate::updater::install(app).await
}

#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0)
}

#[tauri::command]
pub fn open_file(app: AppHandle, mgr: Mgr<'_>, id: String) -> Result<(), String> {
    let (file, _, completed) = mgr.paths(&id)?;
    if !completed {
        return Err("The download is not finished yet".into());
    }
    app.opener()
        .open_path(file.to_string_lossy(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_folder(app: AppHandle, mgr: Mgr<'_>, id: String) -> Result<(), String> {
    let (file, dir, completed) = mgr.paths(&id)?;
    if completed && file.exists() {
        app.opener().reveal_item_in_dir(file).map_err(|e| e.to_string())
    } else {
        app.opener()
            .open_path(dir.to_string_lossy(), None::<&str>)
            .map_err(|e| e.to_string())
    }
}

#[tauri::command]
pub fn get_settings(mgr: Mgr<'_>) -> Settings {
    mgr.settings()
}

#[tauri::command]
pub fn update_settings(app: AppHandle, mgr: Mgr<'_>, settings: Settings) -> Result<Settings, String> {
    let saved = mgr.inner().update_settings(settings)?;
    crate::sync_autostart(&app, saved.start_with_windows);
    Ok(saved)
}
