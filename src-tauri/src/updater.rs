//! Self-update from GitHub releases.
//!
//! `check` reads the latest release of the repository below and compares its
//! tag (`v1.2.3`) with this build. `install` downloads the release's `.exe`
//! asset next to the running program, swaps the files and restarts.
//! Windows lets a running exe be renamed, so the old one becomes
//! `<name>.exe.old` and is deleted at the next start.

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use tokio::io::AsyncWriteExt;

pub const REPO: &str = "PourquoiPasMoi/downlite";
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub notes: String,
    pub page_url: String,
    pub asset_url: Option<String>,
    pub asset_size: Option<u64>,
}

#[derive(Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    body: Option<String>,
    html_url: String,
    #[serde(default)]
    assets: Vec<Asset>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
}

#[derive(Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    size: u64,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Progress {
    done: u64,
    total: u64,
}

/// The client for the update check and download: its own name, and the
/// proxy of the settings (handed over by the caller).
pub const USER_AGENT: &str = concat!("downlite/", env!("CARGO_PKG_VERSION"));
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// "v1.2.3" / "1.2.3-beta" -> (1, 2, 3)
fn parse_version(v: &str) -> Option<(u64, u64, u64)> {
    let v = v.trim().trim_start_matches(['v', 'V']);
    let core = v.split(['-', '+']).next()?;
    let mut it = core.split('.').map(|p| p.parse::<u64>().ok());
    Some((it.next()??, it.next().flatten().unwrap_or(0), it.next().flatten().unwrap_or(0)))
}

pub async fn check(client: &reqwest::Client) -> Result<UpdateInfo, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .timeout(Duration::from_secs(20))
        .send()
        .await
        .map_err(|e| format!("Could not reach GitHub: {e}"))?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("No release has been published yet".into());
    }
    if !resp.status().is_success() {
        return Err(format!("GitHub responded with {}", resp.status()));
    }
    let body = resp.bytes().await.map_err(|e| format!("Could not read the answer from GitHub: {e}"))?;
    let rel: Release =
        serde_json::from_slice(&body).map_err(|e| format!("Unexpected answer from GitHub: {e}"))?;
    if rel.draft || rel.prerelease {
        return Err("The latest release is a draft or pre-release".into());
    }

    let available = match (parse_version(&rel.tag_name), parse_version(VERSION)) {
        (Some(latest), Some(current)) => latest > current,
        _ => false,
    };
    // The portable exe, not an installer.
    let asset = rel.assets.iter().find(|a| {
        let n = a.name.to_ascii_lowercase();
        n.ends_with(".exe") && !n.contains("setup") && !n.contains("install")
    });
    Ok(UpdateInfo {
        current: VERSION.to_string(),
        latest: rel.tag_name.trim_start_matches(['v', 'V']).to_string(),
        available,
        notes: rel.body.unwrap_or_default(),
        page_url: rel.html_url,
        asset_url: asset.map(|a| a.browser_download_url.clone()),
        asset_size: asset.map(|a| a.size),
    })
}

fn paths() -> Result<(PathBuf, PathBuf, PathBuf), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let with = |ext: &str| {
        let mut s = exe.as_os_str().to_owned();
        s.push(ext);
        PathBuf::from(s)
    };
    Ok((exe.clone(), with(".new"), with(".old")))
}

/// Remove the previous version left behind by an update.
pub fn cleanup() {
    if let Ok((_, new, old)) = paths() {
        let _ = std::fs::remove_file(old);
        let _ = std::fs::remove_file(new);
    }
}

pub async fn install(app: AppHandle, client: reqwest::Client) -> Result<(), String> {
    let info = check(&client).await?;
    if !info.available {
        return Err(format!("You already have the latest version ({})", info.current));
    }
    let url = info
        .asset_url
        .ok_or("The latest release has no .exe file attached")?;
    let (exe, new, old) = paths()?;

    let resp = client
        .get(&url)
        .send()
        .await
        .map_err(|e| format!("Download failed: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Download failed: {}", resp.status()));
    }
    let total = resp.content_length().or(info.asset_size).unwrap_or(0);
    let mut file = tokio::fs::File::create(&new)
        .await
        .map_err(|e| format!("Cannot write next to the app ({}): {e}", new.display()))?;
    let mut stream = resp.bytes_stream();
    let mut done = 0u64;
    let mut last_emit = 0u64;
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("Download failed: {e}"))?;
        file.write_all(&chunk).await.map_err(|e| e.to_string())?;
        done += chunk.len() as u64;
        if done - last_emit > 256 * 1024 || done == total {
            last_emit = done;
            let _ = app.emit("update:progress", Progress { done, total });
        }
    }
    file.flush().await.map_err(|e| e.to_string())?;
    drop(file);
    if total > 0 && done != total {
        let _ = std::fs::remove_file(&new);
        return Err("The download was incomplete, try again".into());
    }

    // Swap: running exe -> .old, new -> exe.
    let _ = std::fs::remove_file(&old);
    std::fs::rename(&exe, &old).map_err(|e| format!("Cannot replace the app: {e}"))?;
    if let Err(e) = std::fs::rename(&new, &exe) {
        let _ = std::fs::rename(&old, &exe); // put the old one back
        return Err(format!("Cannot replace the app: {e}"));
    }

    // Start the new version a moment after this one has exited, so the
    // single-instance check does not hand control back to us.
    restart_delayed(&exe);
    app.exit(0);
    Ok(())
}

#[cfg(windows)]
fn restart_delayed(exe: &std::path::Path) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let cmd = format!("ping -n 3 127.0.0.1 >nul & start \"\" \"{}\"", exe.display());
    let _ = std::process::Command::new("cmd")
        .raw_arg(format!("/C {cmd}"))
        .creation_flags(CREATE_NO_WINDOW)
        .spawn();
}

#[cfg(not(windows))]
fn restart_delayed(exe: &std::path::Path) {
    let _ = std::process::Command::new(exe).spawn();
}

#[cfg(test)]
mod tests {
    use super::parse_version;

    #[test]
    fn versions() {
        assert_eq!(parse_version("v1.2.3"), Some((1, 2, 3)));
        assert_eq!(parse_version("1.0"), Some((1, 0, 0)));
        assert_eq!(parse_version("v2.0.0-beta.1"), Some((2, 0, 0)));
        assert!(parse_version("v1.0.1") > parse_version("1.0.0"));
        assert!(parse_version("v1.10.0") > parse_version("v1.9.9"));
    }
}
