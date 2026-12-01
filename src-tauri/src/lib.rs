mod assoc;
mod backup;
mod bridge;
mod clipboard;
mod commands;
mod dialogs;
pub mod engine;
mod extension;
mod power;
mod stream;
mod torrent;
mod tray_panel;
mod updater;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent};
use tauri_plugin_autostart::ManagerExt as _;
use tauri_plugin_notification::NotificationExt;

use engine::manager::{ChecksumState, EngineEvents};
use engine::model::DownloadView;
use engine::DownloadManager;
use torrent::TorrentHub;

const TRAY_ID: &str = "main";
/// The identifier of the released app; any other one is a test build.
pub(crate) const REAL_IDENTIFIER: &str = "com.downlite.app";

/// Magnet links / .torrent files passed on the command line at launch; the
/// window asks for them once it is ready.
static STARTUP_SOURCES: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn torrent_args<I: IntoIterator<Item = String>>(args: I) -> Vec<String> {
    args.into_iter().skip(1).filter(|a| torrent::is_torrent_source(a)).collect()
}

pub(crate) fn take_startup_sources() -> Vec<String> {
    std::mem::take(&mut *STARTUP_SOURCES.lock().unwrap())
}

/// Progress lists were skipped while the window was hidden or minimised.
static UI_BEHIND: AtomicBool = AtomicBool::new(false);

/// Is the main window on screen? Progress events are only worth sending
/// (serialising, crossing into the webview, re-rendering) when it is.
pub(crate) fn ui_visible(app: &AppHandle) -> bool {
    app.get_webview_window("main").is_some_and(|w| {
        w.is_visible().unwrap_or(true) && !w.is_minimized().unwrap_or(false)
    })
}

pub(crate) fn mark_ui_behind() {
    UI_BEHIND.store(true, Ordering::Relaxed);
}

/// The window is back: send the current lists once.
fn catch_up_ui(app: &AppHandle) {
    if !UI_BEHIND.swap(false, Ordering::Relaxed) {
        return;
    }
    if let Some(mgr) = app.try_state::<Arc<DownloadManager>>() {
        let _ = app.emit("downloads:update", mgr.list());
    }
    if let Some(hub) = app.try_state::<Arc<TorrentHub>>() {
        hub.emit();
    }
}

/// Windows notification, when turned on in settings.
pub(crate) fn notify(app: &AppHandle, title: &str, body: &str) {
    let on = app.try_state::<Arc<DownloadManager>>().is_some_and(|m| m.settings().notify);
    if on {
        let _ = app.notification().builder().title(title).body(body).show();
    }
}

/// Bridges engine events to the window, tray and Windows notifications.
struct HostEvents {
    app: AppHandle,
}

impl HostEvents {
    fn settings(&self) -> Option<engine::model::Settings> {
        self.app.try_state::<Arc<DownloadManager>>().map(|m| m.settings())
    }
    fn notify(&self, title: &str, body: &str) {
        if self.settings().is_some_and(|s| s.notify) {
            let _ = self.app.notification().builder().title(title).body(body).show();
        }
    }
}

impl EngineEvents for HostEvents {
    fn updated(&self, list: Vec<DownloadView>) {
        if let Some(tray) = self.app.tray_by_id(TRAY_ID) {
            let active: Vec<&DownloadView> = list.iter().filter(|d| d.status.is_active()).collect();
            let tip = if active.is_empty() {
                "DownLite".to_string()
            } else {
                let speed: u64 = active.iter().map(|d| d.speed).sum();
                format!("DownLite: {} downloading, {}/s", active.len(), human(speed))
            };
            let _ = tray.set_tooltip(Some(tip));
        }
        if ui_visible(&self.app) {
            let _ = self.app.emit("downloads:update", list);
        } else {
            mark_ui_behind();
        }
    }

    fn finished(&self, d: &DownloadView) {
        self.notify("Download complete", &d.file_name);
    }

    fn failed(&self, d: &DownloadView) {
        let why = d.error.clone().unwrap_or_default();
        self.notify("Download failed", &format!("{}\n{why}", d.file_name));
    }

    fn checksum(&self, _id: &str, state: &ChecksumState) {
        // Progress is only worth sending while the window can show it; the
        // panel asks for the state again when it comes back.
        if ui_visible(&self.app) {
            let _ = self.app.emit("checksum:update", state);
        } else {
            mark_ui_behind();
        }
    }

    fn hash_mismatch(&self, d: &DownloadView) {
        self.notify("Checksum does not match", &format!("{}\nThe file may be damaged or not the one you expected", d.file_name));
    }

    fn schedule_done(&self, action: &str) {
        self.notify("Scheduled downloads finished", &format!("Action: {action}"));
        power::run(&self.app, action, "DownLite: scheduled downloads finished");
    }

    fn others_busy(&self) -> bool {
        // A seeding torrent is finished; one that is still getting its files is not.
        self.app.try_state::<Arc<TorrentHub>>().is_some_and(|hub| {
            hub.list().iter().any(|t| !t.seeding && matches!(t.status, "downloading" | "connecting"))
        })
    }

    fn finish_action(&self, action: &str) {
        let what = match action {
            "exit" => "DownLite closes",
            "sleep" => "The computer goes to sleep in 20 seconds",
            "shutdown" => "The computer shuts down in 60 seconds",
            _ => return,
        };
        self.notify("All downloads finished", what);
        power::run(&self.app, action, "DownLite: all downloads finished");
    }

    fn speed_limit_changed(&self, kbps: u64) {
        if let (Some(hub), Some(s)) = (self.app.try_state::<Arc<TorrentHub>>(), self.settings()) {
            hub.set_limits(kbps, s.upload_limit_kbps);
        }
    }

    fn finish_action_changed(&self, action: &str) {
        // Hidden window: it asks again when it comes back.
        if ui_visible(&self.app) {
            let _ = self.app.emit("finish:changed", action);
        }
    }
}

fn human(b: u64) -> String {
    let units = ["B", "KB", "MB", "GB"];
    let mut v = b as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    format!("{v:.1} {}", units[i])
}

pub(crate) fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Validate and save new settings, and apply what they change at once (speed
/// limits, the magnet handler, starting with Windows). Used by the settings
/// screen and by an import.
pub(crate) fn apply_settings(
    app: &AppHandle,
    mgr: &Arc<DownloadManager>,
    hub: &Arc<TorrentHub>,
    settings: engine::model::Settings,
) -> Result<engine::model::Settings, String> {
    let before = mgr.settings().handle_magnets;
    let saved = mgr.update_settings(settings)?;
    hub.set_limits(mgr.effective_speed_limit_kbps(), saved.upload_limit_kbps);
    if app.config().identifier == REAL_IDENTIFIER {
        if saved.handle_magnets && !before {
            assoc::register()?;
        } else if !saved.handle_magnets && before {
            assoc::unregister();
        }
    }
    // Test builds run under another identifier: they must never write the
    // magnet / .torrent registration or the Run entry of a real install.
    if app.config().identifier == REAL_IDENTIFIER {
        sync_autostart(app, saved.start_with_windows);
    }
    Ok(saved)
}

/// A file address copied to the clipboard: always ask first.
pub(crate) fn on_clipboard_link(app: &AppHandle, dl: bridge::ExternalDownload) {
    show_main(app);
    let _ = app.emit("external:add", &dl);
}

/// 1.1.0 renamed the app from "IDM Light" (data in `com.idmlight.app`) to
/// DownLite. On the first start after the rename, copy the old settings and
/// download list over and remove the old sign-in entry, so Windows does not
/// start the app under both names.
fn migrate_from_old_name(app: &AppHandle) {
    // Test builds run under another identifier and must not touch a real install.
    if app.config().identifier != REAL_IDENTIFIER {
        return;
    }
    let Ok(new_dir) = app.path().app_data_dir() else { return };
    let Some(old_dir) = new_dir.parent().map(|p| p.join("com.idmlight.app")) else { return };
    if !old_dir.is_dir() || new_dir.join("settings.json").exists() || new_dir.join("downloads.json").exists() {
        return;
    }
    if std::fs::create_dir_all(&new_dir).is_err() {
        return;
    }
    if let Ok(entries) = std::fs::read_dir(&old_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_file() {
                let _ = std::fs::copy(&path, new_dir.join(entry.file_name()));
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("reg")
            .args(["delete", r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run", "/v", "IDM Light", "/f"])
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

/// Keep the Windows "Run" entry in line with the setting.
pub(crate) fn sync_autostart(app: &AppHandle, enabled: bool) {
    let launcher = app.autolaunch();
    let current = launcher.is_enabled().unwrap_or(false);
    let res = match (enabled, current) {
        (true, false) => launcher.enable(),
        (false, true) => launcher.disable(),
        _ => Ok(()),
    };
    if let Err(e) = res {
        eprintln!("autostart: {e}");
    }
}

/// A download handed over by the browser extension.
pub(crate) fn on_external_download(app: &AppHandle, dl: bridge::ExternalDownload) {
    let Some(mgr) = app.try_state::<Arc<DownloadManager>>() else { return };
    let mgr = mgr.inner().clone();
    if !mgr.settings().confirm_browser_downloads && torrent::is_torrent_source(&dl.url) {
        if let Some(hub) = app.try_state::<Arc<TorrentHub>>() {
            let hub = hub.inner().clone();
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(e) = hub.add_source(dl.url.clone(), true).await {
                    notify(&app, "Could not add torrent", &e);
                }
            });
        }
        return;
    }
    let is_stream = matches!(dl.kind.as_deref(), Some("hls") | Some("dash"));
    if is_stream && !mgr.settings().confirm_browser_downloads {
        // nobody is asked: take the best quality, and its sound too
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let req = engine::manager::StreamRequest {
                url: dl.url.clone(),
                headers: dl.headers(),
                choice: 0,
                with_audio: true,
                file_name: dl.title.clone().or(dl.file_name.clone()),
                save_dir: None,
                start: true,
                login: None,
            };
            if let Err(e) = mgr.add_stream(req).await {
                let why = e.split(engine::manager::LOGIN_MARK).next().unwrap_or(&e).to_string();
                notify(&app, "Could not add video", &format!("{}
{why}", dl.url));
            }
        });
    } else if mgr.settings().confirm_browser_downloads || is_stream || dl.kind.as_deref() == Some("page") {
        // a page address (a video on YouTube and the like) is never saved as
        // it is: the window asks yt-dlp for the video
        show_main(app);
        let _ = app.emit("external:add", &dl);
    } else {
        let app = app.clone();
        tauri::async_runtime::spawn(async move {
            let headers = dl.headers();
            if let Err(e) = mgr.add(dl.url.clone(), dl.file_name.clone(), None, true, headers).await {
                // an error that asks for a login carries extra parts after this mark
                let why = e.split(engine::manager::LOGIN_MARK).next().unwrap_or(&e).to_string();
                let _ = app
                    .notification()
                    .builder()
                    .title("Could not add download")
                    .body(format!("{}\n{why}", dl.url))
                    .show();
            }
        });
    }
}

fn build_tray(app: &tauri::App) -> tauri::Result<()> {
    let show = MenuItem::with_id(app, "show", "Show DownLite", true, None::<&str>)?;
    let resume = MenuItem::with_id(app, "resume_all", "Resume all", true, None::<&str>)?;
    let stop = MenuItem::with_id(app, "stop_all", "Stop all", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Exit", true, None::<&str>)?;
    let sep = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&show, &resume, &stop, &sep, &quit])?;

    TrayIconBuilder::with_id(TRAY_ID)
        .icon(app.default_window_icon().cloned().expect("window icon"))
        .tooltip("DownLite")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| {
            let mgr = app.state::<Arc<DownloadManager>>();
            let hub = app.state::<Arc<TorrentHub>>().inner().clone();
            match event.id.as_ref() {
                "show" => show_main(app),
                "resume_all" => {
                    mgr.inner().start_all();
                    tauri::async_runtime::spawn(async move { hub.start_all().await });
                }
                "stop_all" => {
                    mgr.pause_all();
                    tauri::async_runtime::spawn(async move { hub.pause_all().await });
                }
                "quit" => app.exit(0),
                _ => {}
            }
        })
        .on_tray_icon_event(|tray, event| match event {
            // Left click: the small panel. Right click keeps the menu.
            TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, rect, .. } => {
                tray_panel::toggle(tray.app_handle(), Some(tray_panel::anchor_from(&rect, 1.0)));
            }
            TrayIconEvent::DoubleClick { button: MouseButton::Left, .. } => {
                tray_panel::hide(tray.app_handle());
                show_main(tray.app_handle());
            }
            _ => {}
        })
        .build(app)?;
    Ok(())
}

pub fn run() {
    let app = tauri::Builder::default()
        // Must be first: a second launch just focuses the running window.
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            show_main(app);
            // A magnet link or .torrent opened while the app is running.
            for source in torrent_args(args) {
                let _ = app.emit("external:add", bridge::ExternalDownload {
                    url: source,
                    referrer: None,
                    cookies: None,
                    user_agent: None,
                    file_name: None,
                    kind: None,
                    title: None,
                });
            }
        }))
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            Some(vec!["--minimized"]),
        ))
        .setup(|app| {
            updater::cleanup();
            migrate_from_old_name(app.handle());
            let data_dir = app.path().app_data_dir()?;
            let downloads = app
                .path()
                .download_dir()
                .or_else(|_| app.path().home_dir().map(|h| h.join("Downloads")))?;
            let events = Box::new(HostEvents { app: app.handle().clone() });
            let mgr = DownloadManager::new(events, data_dir.clone(), downloads);
            // A test build (not the released identifier) may look for yt-dlp's
            // release on a local server instead of GitHub; the real app never reads this.
            if app.config().identifier != REAL_IDENTIFIER {
                if let Ok(api) = std::env::var("DOWNLITE_YTDLP_API") {
                    mgr.set_ytdlp_api(Some(api));
                }
            }
            app.manage(mgr.clone());
            app.manage(TorrentHub::new(app.handle().clone(), data_dir));
            mgr.start_resumed();
            *STARTUP_SOURCES.lock().unwrap() = torrent_args(std::env::args());
            build_tray(app)?;
            bridge::start(app.handle().clone());
            clipboard::start(app.handle().clone());

            let settings = app.state::<Arc<DownloadManager>>().settings();
            if app.config().identifier == REAL_IDENTIFIER {
                sync_autostart(app.handle(), settings.start_with_windows);
            }
            // Keep the magnet / .torrent handlers pointing at this exe, and
            // refresh a saved browser extension that is older than this app.
            let handle_magnets = settings.handle_magnets && app.config().identifier == REAL_IDENTIFIER;
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                if handle_magnets {
                    if let Err(e) = assoc::register() {
                        eprintln!("magnet handler: {e}");
                    }
                }
                extension::refresh_saved(&handle);
            });
            // Started by Windows at sign-in: stay in the tray.
            let minimized = std::env::args().any(|a| a == "--minimized");
            if !minimized {
                show_main(app.handle());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // The tray panel closes when it loses the focus.
            if window.label() == tray_panel::LABEL {
                if let WindowEvent::Focused(false) = event {
                    tray_panel::on_blur(window.app_handle());
                }
                return;
            }
            // The panel window may exist (hidden), so closing the last real
            // window no longer ends the app by itself.
            if let WindowEvent::Destroyed = event {
                window.app_handle().exit(0);
            }
            if let WindowEvent::Focused(true) = event {
                catch_up_ui(window.app_handle());
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let to_tray = window
                    .app_handle()
                    .try_state::<Arc<DownloadManager>>()
                    .is_some_and(|m| m.settings().minimize_to_tray);
                if to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .invoke_handler(tauri::generate_handler![
            commands::probe_url,
            commands::inspect_stream,
            commands::add_stream,
            commands::ytdlp_status,
            commands::ytdlp_pick,
            commands::pick_folder,
            commands::ytdlp_release,
            commands::ytdlp_install,
            commands::ytdlp_check,
            commands::ytdlp_formats,
            commands::add_ytdlp,
            commands::add_download,
            commands::list_downloads,
            commands::start_download,
            commands::pause_download,
            commands::start_all,
            commands::pause_all,
            commands::remove_download,
            commands::restart_download,
            commands::verify_checksum,
            commands::cancel_checksum,
            commands::set_download_limit,
            commands::set_download_login,
            commands::list_logins,
            commands::forget_login,
            commands::checksum_state,
            commands::get_finish_action,
            commands::set_finish_action,
            commands::power_pending,
            commands::cancel_power_action,
            commands::remove_completed,
            commands::update_url,
            commands::open_file,
            commands::open_folder,
            commands::get_settings,
            commands::update_settings,
            commands::default_categories,
            commands::quit_app,
            commands::window_action,
            commands::app_version,
            commands::open_release_page,
            commands::check_update,
            commands::install_update,
            commands::list_torrents,
            commands::add_torrent,
            commands::add_torrent_file,
            commands::startup_sources,
            commands::extension_info,
            commands::save_extension,
            commands::open_extension_folder,
            commands::open_browser_extensions,
            commands::torrent_peers,
            commands::refresh_torrent_peers,
            commands::torrent_files,
            commands::set_torrent_files,
            commands::play_torrent_file,
            commands::magnet_handler_status,
            commands::open_default_apps,
            commands::pick_backup_path,
            commands::export_data,
            commands::import_data,
            commands::show_tray_panel,
            commands::tray_panel_ready,
            commands::tray_panel_resize,
            commands::tray_panel_hide,
            commands::tray_panel_open_app,
        ])
        .build(tauri::generate_context!())
        .expect("error while building DownLite");

    app.run(|handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(mgr) = handle.try_state::<Arc<DownloadManager>>() {
                mgr.shutdown();
                mgr.save_records();
            }
        }
    });
}
