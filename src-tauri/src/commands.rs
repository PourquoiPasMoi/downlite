//! Tauri commands: the whole API the UI uses. Keep the UI on this surface
//! only, so it can be redesigned without touching the engine.

use std::sync::Arc;
use tauri::{AppHandle, State};
use tauri_plugin_opener::OpenerExt;

use crate::engine::manager::{AddOptions, ChecksumState, StreamInfo, StreamRequest, YtRequest};
use crate::engine::model::{DownloadView, LoginInput, ProbeInfo, Settings};
use crate::engine::DownloadManager;
use crate::torrent::{TorrentHub, TorrentView};

type Mgr<'a> = State<'a, Arc<DownloadManager>>;
type Hub<'a> = State<'a, Arc<TorrentHub>>;

fn is_torrent(id: &str) -> bool {
    id.starts_with("t:") || id.starts_with("tp:")
}

#[tauri::command]
pub async fn probe_url(
    mgr: Mgr<'_>,
    url: String,
    headers: Option<Vec<(String, String)>>,
    login: Option<LoginInput>,
) -> Result<ProbeInfo, String> {
    mgr.probe_url(&url, &headers.unwrap_or_default(), login.as_ref()).await
}

/// The qualities of an HLS or DASH address, for the Add dialog.
#[tauri::command]
pub async fn inspect_stream(
    mgr: Mgr<'_>,
    url: String,
    headers: Option<Vec<(String, String)>>,
    login: Option<LoginInput>,
) -> Result<StreamInfo, String> {
    mgr.inspect_stream(&url, &headers.unwrap_or_default(), login.as_ref()).await
}

/// Download the chosen quality of a stream (and its separate audio, if wanted).
#[tauri::command]
pub async fn add_stream(mgr: Mgr<'_>, request: StreamRequest) -> Result<Vec<DownloadView>, String> {
    let mgr: Arc<DownloadManager> = mgr.inner().clone();
    mgr.add_stream(request).await
}

// ---------- yt-dlp (optional) ----------

#[tauri::command]
pub fn ytdlp_status(mgr: Mgr<'_>, path: Option<String>) -> crate::engine::ytdlp::YtStatus {
    mgr.ytdlp_status(path.as_deref())
}

/// Native Open dialog for yt-dlp.exe; null when cancelled.
#[tauri::command]
pub async fn ytdlp_pick(window: tauri::WebviewWindow) -> Result<Option<String>, String> {
    let owner = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
    let picked = tauri::async_runtime::spawn_blocking(move || crate::dialogs::pick_exe(owner, "Choose yt-dlp.exe"))
        .await
        .map_err(|e| e.to_string())??;
    Ok(picked.map(|p| p.to_string_lossy().to_string()))
}

/// Native "Select folder" dialog, opened at `start` when it exists; null
/// when cancelled.
#[tauri::command]
pub async fn pick_folder(window: tauri::WebviewWindow, title: Option<String>, start: Option<String>) -> Result<Option<String>, String> {
    let owner = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
    let title = title.unwrap_or_else(|| "Choose a folder".into());
    let start = start.unwrap_or_default();
    let picked = tauri::async_runtime::spawn_blocking(move || crate::dialogs::pick_folder(owner, &title, &start))
        .await
        .map_err(|e| e.to_string())??;
    Ok(picked.map(|p| p.to_string_lossy().to_string()))
}

/// The latest official release: version and size. Downloads nothing.
#[tauri::command]
pub async fn ytdlp_release(mgr: Mgr<'_>) -> Result<crate::engine::ytdlp::Release, String> {
    mgr.ytdlp_release().await
}

/// Download the official release into DownLite's data folder. The window
/// calls this only after showing the size and getting a second press.
#[tauri::command]
pub async fn ytdlp_install(app: AppHandle, mgr: Mgr<'_>) -> Result<String, String> {
    let mgr: Arc<DownloadManager> = mgr.inner().clone();
    let a = app.clone();
    mgr.ytdlp_install(move |done, total| {
        if crate::ui_visible(&a) {
            let _ = tauri::Emitter::emit(&a, "ytdlp:progress", serde_json::json!({ "done": done, "total": total }));
        }
    })
    .await
}

#[tauri::command]
pub async fn ytdlp_check(mgr: Mgr<'_>, path: Option<String>) -> Result<String, String> {
    mgr.ytdlp_check(path.as_deref()).await
}

#[tauri::command]
pub async fn ytdlp_formats(mgr: Mgr<'_>, url: String, headers: Option<Vec<(String, String)>>) -> Result<crate::engine::ytdlp::YtInfo, String> {
    mgr.ytdlp_formats(&url, &headers.unwrap_or_default()).await
}

#[tauri::command]
pub async fn add_ytdlp(mgr: Mgr<'_>, request: YtRequest) -> Result<DownloadView, String> {
    let mgr: Arc<DownloadManager> = mgr.inner().clone();
    mgr.add_ytdlp(request).await
}

#[tauri::command]
pub async fn add_download(
    mgr: Mgr<'_>,
    url: String,
    file_name: Option<String>,
    save_dir: Option<String>,
    start: Option<bool>,
    headers: Option<Vec<(String, String)>>,
    expected_hash: Option<String>,
    login: Option<LoginInput>,
) -> Result<DownloadView, String> {
    let mgr: Arc<DownloadManager> = mgr.inner().clone();
    let opts = AddOptions { expected_hash, login };
    mgr.add_with(url, file_name, save_dir, start.unwrap_or(true), headers.unwrap_or_default(), opts)
        .await
}

#[tauri::command]
pub fn list_downloads(mgr: Mgr<'_>) -> Vec<DownloadView> {
    mgr.list()
}

#[tauri::command]
pub async fn start_download(mgr: Mgr<'_>, hub: Hub<'_>, id: String) -> Result<(), String> {
    if is_torrent(&id) {
        return hub.start(&id).await;
    }
    mgr.inner().start(&id)
}

#[tauri::command]
pub async fn pause_download(mgr: Mgr<'_>, hub: Hub<'_>, id: String) -> Result<(), String> {
    if is_torrent(&id) {
        return hub.pause(&id).await;
    }
    mgr.pause(&id)
}

#[tauri::command]
pub async fn start_all(mgr: Mgr<'_>, hub: Hub<'_>) -> Result<(), String> {
    mgr.inner().start_all();
    hub.start_all().await;
    Ok(())
}

#[tauri::command]
pub async fn pause_all(mgr: Mgr<'_>, hub: Hub<'_>) -> Result<(), String> {
    mgr.pause_all();
    hub.pause_all().await;
    Ok(())
}

#[tauri::command]
pub async fn remove_download(
    mgr: Mgr<'_>,
    hub: Hub<'_>,
    id: String,
    delete_file: Option<bool>,
) -> Result<(), String> {
    if is_torrent(&id) {
        return hub.remove(&id, delete_file.unwrap_or(false)).await;
    }
    mgr.inner().remove(&id, delete_file.unwrap_or(false))
}

/// Start calculating SHA-256, SHA-1 and MD5 of a finished download. Progress
/// arrives as "checksum:update" events.
#[tauri::command]
pub fn verify_checksum(mgr: Mgr<'_>, id: String) -> Result<(), String> {
    if is_torrent(&id) {
        return Err("Checksums are for single downloads, not torrents".into());
    }
    mgr.inner().start_checksum(&id)
}

/// A download's own speed limit in KiB/s (0 = none).
#[tauri::command]
pub fn set_download_limit(mgr: Mgr<'_>, id: String, kbps: u64) -> Result<(), String> {
    if is_torrent(&id) {
        return Err("Torrents follow the global speed limit".into());
    }
    mgr.set_download_limit(&id, kbps)
}

/// Give a download the login its server asked for, and start it again.
#[tauri::command]
pub fn set_download_login(mgr: Mgr<'_>, id: String, login: LoginInput) -> Result<(), String> {
    if is_torrent(&id) {
        return Err("Torrents do not log in to a server".into());
    }
    mgr.inner().set_download_login(&id, &login)
}

#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedLogin {
    pub host: String,
    pub user: String,
}

/// Servers whose login is remembered (no passwords).
#[tauri::command]
pub fn list_logins(mgr: Mgr<'_>) -> Vec<SavedLogin> {
    mgr.saved_logins().into_iter().map(|(host, user)| SavedLogin { host, user }).collect()
}

#[tauri::command]
pub fn forget_login(mgr: Mgr<'_>, host: String) {
    mgr.forget_login(&host);
}

#[tauri::command]
pub fn cancel_checksum(mgr: Mgr<'_>, id: String) {
    mgr.cancel_checksum(&id);
}

/// What happens when everything has finished: none | exit | sleep | shutdown.
#[tauri::command]
pub fn get_finish_action(mgr: Mgr<'_>) -> String {
    mgr.finish_action()
}

#[tauri::command]
pub fn set_finish_action(mgr: Mgr<'_>, action: String) -> Result<(), String> {
    mgr.set_finish_action(&action)
}

/// A sleep or shut down that is counting down, if any.
#[tauri::command]
pub fn power_pending() -> Option<crate::power::PendingView> {
    crate::power::pending()
}

#[tauri::command]
pub fn cancel_power_action(app: AppHandle) -> bool {
    crate::power::cancel(&app)
}

#[tauri::command]
pub fn checksum_state(mgr: Mgr<'_>, id: String) -> ChecksumState {
    mgr.checksum_state(&id)
}

#[tauri::command]
pub fn restart_download(mgr: Mgr<'_>, id: String) -> Result<(), String> {
    if is_torrent(&id) {
        return Err("Torrents check their pieces and continue on their own".into());
    }
    mgr.inner().restart(&id)
}

#[tauri::command]
pub async fn remove_completed(mgr: Mgr<'_>, hub: Hub<'_>) -> Result<usize, String> {
    Ok(mgr.remove_completed() + hub.remove_completed().await)
}

// ---------- torrents ----------

#[tauri::command]
pub fn list_torrents(hub: Hub<'_>) -> Vec<TorrentView> {
    hub.list()
}

/// Magnet link, http(s) address of a .torrent file, or a local .torrent path.
#[tauri::command]
pub async fn add_torrent(hub: Hub<'_>, source: String, start: Option<bool>) -> Result<String, String> {
    hub.inner().add_source(source, start.unwrap_or(true)).await
}

/// A .torrent file picked or dropped in the window.
#[tauri::command]
pub async fn add_torrent_file(hub: Hub<'_>, bytes: Vec<u8>, start: Option<bool>) -> Result<String, String> {
    hub.inner().add_bytes(bytes, start.unwrap_or(true)).await
}

#[tauri::command]
pub fn torrent_peers(hub: Hub<'_>, id: String) -> Result<Vec<crate::torrent::PeerRow>, String> {
    hub.peers(&id)
}

#[tauri::command]
pub async fn refresh_torrent_peers(hub: Hub<'_>, id: String) -> Result<(), String> {
    hub.refresh_peers(&id).await
}

#[tauri::command]
pub async fn torrent_files(hub: Hub<'_>, id: String) -> Result<Vec<crate::torrent::FileRow>, String> {
    hub.files(&id).await
}

#[tauri::command]
pub async fn set_torrent_files(hub: Hub<'_>, id: String, files: Vec<usize>, start: Option<bool>) -> Result<String, String> {
    hub.inner().set_files(&id, files, start.unwrap_or(false)).await
}

#[tauri::command]
pub async fn play_torrent_file(hub: Hub<'_>, id: String, file: usize) -> Result<(), String> {
    hub.inner().play(&id, file).await
}

#[tauri::command]
pub fn magnet_handler_status() -> crate::assoc::HandlerStatus {
    crate::assoc::status()
}

#[tauri::command]
pub fn open_default_apps() -> Result<(), String> {
    crate::assoc::open_default_apps()
}

#[tauri::command]
pub fn startup_sources() -> Vec<String> {
    crate::take_startup_sources()
}

// ---------- browser extension ----------

#[tauri::command]
pub fn extension_info(app: AppHandle) -> crate::extension::ExtensionInfo {
    crate::extension::info(&app)
}

/// Write the extension files and show the folder.
#[tauri::command]
pub fn save_extension(app: AppHandle) -> Result<String, String> {
    let dir = crate::extension::save(&app)?;
    Ok(dir.to_string_lossy().to_string())
}

#[tauri::command]
pub fn open_extension_folder(app: AppHandle) -> Result<(), String> {
    let dir = crate::extension::folder(&app);
    if !dir.exists() {
        crate::extension::save(&app)?;
    }
    app.opener().open_path(dir.to_string_lossy(), None::<&str>).map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_browser_extensions(browser: String) -> Result<(), String> {
    crate::extension::open_browser(&browser)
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
pub async fn check_update(mgr: Mgr<'_>) -> Result<crate::updater::UpdateInfo, String> {
    let client = mgr.updater_client(crate::updater::USER_AGENT, crate::updater::CONNECT_TIMEOUT)?;
    crate::updater::check(&client).await
}

#[tauri::command]
pub async fn install_update(app: AppHandle, mgr: Mgr<'_>) -> Result<(), String> {
    let client = mgr.updater_client(crate::updater::USER_AGENT, crate::updater::CONNECT_TIMEOUT)?;
    crate::updater::install(app, client).await
}

#[tauri::command]
pub fn quit_app(app: AppHandle) {
    app.exit(0)
}

fn paths(mgr: &DownloadManager, hub: &TorrentHub, id: &str) -> Result<(std::path::PathBuf, std::path::PathBuf, bool), String> {
    if is_torrent(id) { hub.paths(id) } else { mgr.paths(id) }
}

#[tauri::command]
pub fn open_file(app: AppHandle, mgr: Mgr<'_>, hub: Hub<'_>, id: String) -> Result<(), String> {
    let (file, _, completed) = paths(&mgr, &hub, &id)?;
    if !completed {
        return Err("The download is not finished yet".into());
    }
    app.opener()
        .open_path(file.to_string_lossy(), None::<&str>)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn open_folder(app: AppHandle, mgr: Mgr<'_>, hub: Hub<'_>, id: String) -> Result<(), String> {
    let (file, dir, completed) = paths(&mgr, &hub, &id)?;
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

/// The categories of a fresh install, for "Restore defaults".
#[tauri::command]
pub fn default_categories() -> Vec<crate::engine::model::Category> {
    crate::engine::model::default_categories()
}

#[tauri::command]
pub fn update_settings(app: AppHandle, mgr: Mgr<'_>, hub: Hub<'_>, settings: Settings) -> Result<Settings, String> {
    crate::apply_settings(&app, mgr.inner(), hub.inner(), settings)
}

// ---------- export / import ----------

/// Native Open / Save as dialog for a backup file. Returns the chosen path,
/// or null when the person cancelled.
#[tauri::command]
pub async fn pick_backup_path(window: tauri::WebviewWindow, save: bool) -> Result<Option<String>, String> {
    let owner = window.hwnd().map(|h| h.0 as isize).unwrap_or(0);
    let stamp = chrono::Local::now().format("%Y-%m-%d").to_string();
    let (title, name) = if save {
        ("Export settings and downloads", format!("DownLite backup {stamp}.json"))
    } else {
        ("Import settings and downloads", String::new())
    };
    let picked = tauri::async_runtime::spawn_blocking(move || crate::dialogs::pick_file(owner, save, title, &name))
        .await
        .map_err(|e| e.to_string())??;
    Ok(picked.map(|p| p.to_string_lossy().to_string()))
}

#[tauri::command]
pub fn export_data(mgr: Mgr<'_>, hub: Hub<'_>, path: String) -> Result<String, String> {
    crate::backup::export(std::path::Path::new(&path), mgr.inner(), hub.inner())
}

#[tauri::command]
pub async fn import_data(
    app: AppHandle,
    mgr: Mgr<'_>,
    hub: Hub<'_>,
    path: String,
) -> Result<crate::backup::ImportReport, String> {
    let (mgr, hub) = (mgr.inner().clone(), hub.inner().clone());
    crate::backup::import(&app, std::path::Path::new(&path), &mgr, &hub).await
}

// ---------- tray panel ----------

/// Open the tray panel at its default place (bottom right of the screen). A
/// click on the tray icon opens it next to the icon instead.
#[tauri::command]
pub fn show_tray_panel(app: AppHandle) {
    crate::tray_panel::show(&app, None);
}

/// The panel page has drawn: show the window.
#[tauri::command]
pub fn tray_panel_ready(app: AppHandle) {
    crate::tray_panel::ready(&app);
}

#[tauri::command]
pub fn tray_panel_resize(app: AppHandle, height: f64) {
    crate::tray_panel::resize(&app, height);
}

#[tauri::command]
pub fn tray_panel_hide(app: AppHandle) {
    crate::tray_panel::hide(&app);
}

#[tauri::command]
pub fn tray_panel_open_app(app: AppHandle) {
    crate::tray_panel::hide(&app);
    crate::show_main(&app);
}
