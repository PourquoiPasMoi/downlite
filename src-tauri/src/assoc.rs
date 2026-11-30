//! Open magnet links and .torrent files with DownLite.
//!
//! Everything lives under HKEY_CURRENT_USER, so no admin rights are needed:
//! the `magnet` protocol and `.torrent` point at our ProgIDs, and DownLite is
//! listed under RegisteredApplications so it shows up in Windows' Default
//! apps. When the user already picked another app there (a "UserChoice"),
//! Windows keeps using it and only the user can change that, so the UI then
//! offers to open the Default apps page.

use serde::Serialize;

const MAGNET_PROGID: &str = "DownLite.Magnet";
const TORRENT_PROGID: &str = "DownLite.Torrent";
const CAPS: &str = r"Software\DownLite\Capabilities";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HandlerStatus {
    /// Our registration exists and points at this exe.
    pub registered: bool,
    /// Another app was picked by the user in Default apps for magnet links.
    pub other_magnet_app: Option<String>,
    pub other_torrent_app: Option<String>,
}

#[cfg(windows)]
fn reg(args: &[&str]) -> Option<String> {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let out = std::process::Command::new("reg")
        .args(args)
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

#[cfg(not(windows))]
fn reg(_args: &[&str]) -> Option<String> {
    None
}

fn set(key: &str, name: Option<&str>, value: &str) -> bool {
    let key = format!(r"HKCU\{key}");
    let mut args = vec!["add", key.as_str()];
    match name {
        Some(n) => args.extend(["/v", n]),
        None => args.push("/ve"),
    }
    args.extend(["/t", "REG_SZ", "/d", value, "/f"]);
    reg(&args).is_some()
}

fn get(key: &str, name: Option<&str>) -> Option<String> {
    let key = format!(r"HKCU\{key}");
    let mut args = vec!["query", key.as_str()];
    match name {
        Some(n) => args.extend(["/v", n]),
        None => args.push("/ve"),
    }
    let out = reg(&args)?;
    let line = out.lines().find(|l| l.contains("REG_SZ"))?;
    Some(line.split("REG_SZ").nth(1)?.trim().to_string())
}

fn delete(key: &str) {
    let key = format!(r"HKCU\{key}");
    let _ = reg(&["delete", key.as_str(), "/f"]);
}

fn open_command() -> Option<String> {
    let exe = std::env::current_exe().ok()?;
    Some(format!("\"{}\" \"%1\"", exe.display()))
}

/// The ProgId the user picked in Default apps, if it is not ours.
fn user_choice(kind: &str) -> Option<String> {
    let key = match kind {
        "magnet" => r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\magnet\UserChoice".to_string(),
        _ => r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.torrent\UserChoice".to_string(),
    };
    let id = get(&key, Some("ProgId"))?;
    let ours = [MAGNET_PROGID, TORRENT_PROGID, "magnet"];
    (!ours.iter().any(|o| o.eq_ignore_ascii_case(&id))).then_some(id)
}

pub fn status() -> HandlerStatus {
    let registered = open_command()
        .is_some_and(|cmd| get(r"Software\Classes\magnet\shell\open\command", None).as_deref() == Some(cmd.as_str()));
    HandlerStatus {
        registered,
        other_magnet_app: user_choice("magnet"),
        other_torrent_app: user_choice("torrent"),
    }
}

/// Register (or refresh, when the exe moved) the handlers.
pub fn register() -> Result<(), String> {
    let cmd = open_command().ok_or("Cannot find the app's own path")?;
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let icon = format!("\"{}\",0", exe.display());
    if get(r"Software\Classes\magnet\shell\open\command", None).as_deref() == Some(cmd.as_str())
        && get(&format!(r"Software\Classes\{TORRENT_PROGID}\shell\open\command"), None).as_deref() == Some(cmd.as_str())
    {
        return Ok(()); // already up to date
    }
    let mut ok = true;
    // magnet: protocol
    for base in [r"Software\Classes\magnet".to_string(), format!(r"Software\Classes\{MAGNET_PROGID}")] {
        ok &= set(&base, None, "URL:Magnet link");
        ok &= set(&base, Some("URL Protocol"), "");
        ok &= set(&format!(r"{base}\DefaultIcon"), None, &icon);
        ok &= set(&format!(r"{base}\shell\open\command"), None, &cmd);
    }
    // .torrent files
    let tp = format!(r"Software\Classes\{TORRENT_PROGID}");
    ok &= set(&tp, None, "Torrent file");
    ok &= set(&format!(r"{tp}\DefaultIcon"), None, &icon);
    ok &= set(&format!(r"{tp}\shell\open\command"), None, &cmd);
    ok &= set(r"Software\Classes\.torrent", None, TORRENT_PROGID);
    ok &= set(r"Software\Classes\.torrent\OpenWithProgids", Some(TORRENT_PROGID), "");
    // listed in Settings → Apps → Default apps
    ok &= set(CAPS, Some("ApplicationName"), "DownLite");
    ok &= set(CAPS, Some("ApplicationDescription"), "Download manager with torrent support");
    ok &= set(&format!(r"{CAPS}\URLAssociations"), Some("magnet"), MAGNET_PROGID);
    ok &= set(&format!(r"{CAPS}\FileAssociations"), Some(".torrent"), TORRENT_PROGID);
    ok &= set(r"Software\RegisteredApplications", Some("DownLite"), CAPS);
    notify_shell();
    if ok { Ok(()) } else { Err("Windows did not accept all the settings".into()) }
}

/// Remove our handlers (only the keys that still point at us).
pub fn unregister() {
    let ours = |key: &str| {
        get(key, None).is_some_and(|v| v.to_ascii_lowercase().contains("downlite"))
    };
    if ours(r"Software\Classes\magnet\shell\open\command") {
        delete(r"Software\Classes\magnet");
    }
    if get(r"Software\Classes\.torrent", None).as_deref() == Some(TORRENT_PROGID) {
        delete(r"Software\Classes\.torrent");
    }
    delete(&format!(r"Software\Classes\{MAGNET_PROGID}"));
    delete(&format!(r"Software\Classes\{TORRENT_PROGID}"));
    delete(r"Software\DownLite");
    let _ = reg(&["delete", r"HKCU\Software\RegisteredApplications", "/v", "DownLite", "/f"]);
    notify_shell();
}

/// Settings → Apps → Default apps, on DownLite's own page when possible.
pub fn open_default_apps() -> Result<(), String> {
    std::process::Command::new("explorer")
        .arg("ms-settings:defaultapps?registeredAppUser=DownLite")
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

#[cfg(windows)]
fn notify_shell() {
    // SHChangeNotify(SHCNE_ASSOCCHANGED) without pulling in the Shell
    // bindings: ie4uinit refreshes the association cache the same way.
    use std::os::windows::process::CommandExt;
    let _ = std::process::Command::new("ie4uinit.exe").arg("-show").creation_flags(0x0800_0000).spawn();
}

#[cfg(not(windows))]
fn notify_shell() {}

#[cfg(all(test, windows))]
mod tests {
    use super::{delete, get, set};

    /// The open command survives reg.exe quoting unchanged.
    #[test]
    fn registry_roundtrip() {
        let key = r"Software\DownLiteSelfTest\shell\open\command";
        let cmd = r#""C:\Some Folder\DownLite.exe" "%1""#;
        assert!(set(key, None, cmd));
        assert!(set(r"Software\DownLiteSelfTest", Some("URL Protocol"), ""));
        assert_eq!(get(key, None).as_deref(), Some(cmd));
        delete(r"Software\DownLiteSelfTest");
        assert!(get(key, None).is_none());
    }
}
