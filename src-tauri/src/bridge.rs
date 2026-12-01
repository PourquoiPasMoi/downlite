//! Local endpoint for the browser extension: http://127.0.0.1:47321
//!
//! Web pages cannot use it: every POST requires an extension Origin plus a
//! custom header, and since we never answer CORS preflights, a page's
//! cross-origin request with that header is blocked by the browser before it
//! is sent.
//!
//!   GET  /ping            is the app running, and which extension does it carry
//!   POST /add             hand a download over (the window may ask first)
//!   POST /video/options   the qualities of a video, for the menu on the player
//!   POST /video/add       download the quality picked there, without a window

use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::time::Duration;
use tauri::{AppHandle, Manager};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

pub const PORT: u16 = 47321;
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 256 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalDownload {
    pub url: String,
    #[serde(default)]
    pub referrer: Option<String>,
    #[serde(default)]
    pub cookies: Option<String>,
    #[serde(default)]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub file_name: Option<String>,
    /// What the extension found: "hls" or "dash" for a stream manifest, "media" for a plain video or audio file.
    #[serde(default)]
    pub kind: Option<String>,
    /// The title of the page the video is on, for the file name.
    #[serde(default)]
    pub title: Option<String>,
}

/// The quality picked in the menu on the browser's player.
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VideoPick {
    #[serde(flatten)]
    dl: ExternalDownload,
    /// youtube | hls | dash | file, as `/video/options` answered
    source: String,
    option: String,
    #[serde(default)]
    page: Option<String>,
}

impl ExternalDownload {
    pub fn headers(&self) -> Vec<(String, String)> {
        let mut h = Vec::new();
        let mut push = |k: &str, v: &Option<String>| {
            if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                h.push((k.to_string(), v.to_string()));
            }
        };
        push("Cookie", &self.cookies);
        push("Referer", &self.referrer);
        push("User-Agent", &self.user_agent);
        // Stream servers often check where the request comes from, and a player
        // sends Origin as well as Referer.
        if matches!(self.kind.as_deref(), Some("hls") | Some("dash")) {
            let origin = self
                .referrer
                .as_deref()
                .and_then(|r| reqwest::Url::parse(r).ok())
                .map(|u| u.origin().ascii_serialization())
                .filter(|o| o.starts_with("http"));
            push("Origin", &origin);
        }
        h
    }
}

/// The port to listen on. A test build (any identifier but the released
/// app's) may choose another one with DOWNLITE_BRIDGE_PORT, so it never
/// competes with a copy of the app that is in use; the released app ignores it.
fn port(app: &AppHandle) -> u16 {
    if app.config().identifier != crate::REAL_IDENTIFIER {
        if let Some(p) = std::env::var("DOWNLITE_BRIDGE_PORT").ok().and_then(|v| v.trim().parse::<u16>().ok()).filter(|p| *p > 1024) {
            return p;
        }
    }
    PORT
}

pub fn start(app: AppHandle) {
    let port = port(&app);
    tauri::async_runtime::spawn(async move {
        let listener = match TcpListener::bind(("127.0.0.1", port)).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("browser bridge: cannot listen on port {port}: {e}");
                return;
            }
        };
        loop {
            let Ok((sock, _)) = listener.accept().await else { continue };
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                // reading a video page can take a while on a slow line
                let _ = tokio::time::timeout(Duration::from_secs(90), handle(sock, app)).await;
            });
        }
    });
}

async fn handle(mut sock: TcpStream, app: AppHandle) -> std::io::Result<()> {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if data.len() > MAX_HEAD {
            return respond(&mut sock, 431, "{}").await;
        }
        let n = sock.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        data.extend_from_slice(&buf[..n]);
    };

    let head = String::from_utf8_lossy(&data[..head_end]).to_string();
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let method = first.next().unwrap_or("").to_string();
    let path = first.next().unwrap_or("").to_string();
    let header = |name: &str| -> Option<String> {
        head.lines().skip(1).find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.trim().eq_ignore_ascii_case(name).then(|| v.trim().to_string())
        })
    };

    match (method.as_str(), path.as_str()) {
        ("GET", "/ping") => {
            if is_extension(&header("origin").unwrap_or_default()) {
                crate::extension::mark_seen();
            }
            let body = format!(
                r#"{{"app":"downlite","version":"{}","extension":"{}"}}"#,
                env!("CARGO_PKG_VERSION"),
                crate::extension::bundled_version()
            );
            respond(&mut sock, 200, &body).await
        }
        ("POST", "/add") | ("POST", "/video/options") | ("POST", "/video/add") => {
            let from_extension = is_extension(&header("origin").unwrap_or_default());
            // "x-idml" is what extensions from before the rename send.
            let marked = header("x-downlite").or_else(|| header("x-idml")).as_deref() == Some("1");
            if !from_extension || !marked {
                return respond(&mut sock, 403, r#"{"error":"forbidden"}"#).await;
            }
            let len: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or(0);
            if len > MAX_BODY {
                return respond(&mut sock, 413, "{}").await;
            }
            while data.len() < head_end + len {
                let n = sock.read(&mut buf).await?;
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&buf[..n]);
            }
            let body = &data[head_end..(head_end + len).min(data.len())];
            let web = |u: &str| u.starts_with("http://") || u.starts_with("https://");
            let bad = r#"{"error":"bad request"}"#;
            crate::extension::mark_seen();
            match path.as_str() {
                "/add" => match serde_json::from_slice::<ExternalDownload>(body) {
                    Ok(dl) if web(&dl.url) || dl.url.starts_with("magnet:?") => {
                        crate::on_external_download(&app, dl);
                        respond(&mut sock, 200, r#"{"ok":true}"#).await
                    }
                    _ => respond(&mut sock, 400, bad).await,
                },
                "/video/options" => match serde_json::from_slice::<ExternalDownload>(body) {
                    Ok(dl) if web(&dl.url) => {
                        let answer = video_options(&app, dl).await;
                        respond(&mut sock, 200, &answer.to_string()).await
                    }
                    _ => respond(&mut sock, 400, bad).await,
                },
                _ => match serde_json::from_slice::<VideoPick>(body) {
                    Ok(pick) if web(&pick.dl.url) => {
                        let answer = video_add(&app, pick).await;
                        respond(&mut sock, 200, &answer.to_string()).await
                    }
                    _ => respond(&mut sock, 400, bad).await,
                },
            }
        }
        _ => respond(&mut sock, if method == "OPTIONS" { 403 } else { 404 }, "{}").await,
    }
}

fn manager(app: &AppHandle) -> Option<Arc<crate::engine::DownloadManager>> {
    app.try_state::<Arc<crate::engine::DownloadManager>>().map(|m| m.inner().clone())
}

fn failed(why: &str) -> serde_json::Value {
    // an error that asks for a login carries extra parts after this mark
    let why = why.split(crate::engine::manager::LOGIN_MARK).next().unwrap_or(why);
    serde_json::json!({ "ok": false, "error": why })
}

/// The qualities of the video the extension points at.
async fn video_options(app: &AppHandle, dl: ExternalDownload) -> serde_json::Value {
    let Some(mgr) = manager(app) else { return failed("DownLite is still starting") };
    match mgr.video_info(&dl.url, &dl.headers(), dl.kind.as_deref(), dl.title.as_deref()).await {
        Ok(info) => serde_json::json!({ "ok": true, "info": info }),
        Err(e) => failed(&e),
    }
}

/// Start the download of the picked quality. No window is shown: the person
/// already chose, on the player.
async fn video_add(app: &AppHandle, pick: VideoPick) -> serde_json::Value {
    let Some(mgr) = manager(app) else { return failed("DownLite is still starting") };
    let req = crate::engine::manager::VideoRequest {
        source: pick.source,
        url: pick.dl.url.clone(),
        page: pick.page,
        headers: pick.dl.headers(),
        option: pick.option,
        file_name: pick.dl.file_name.clone().or(pick.dl.title.clone()),
        save_dir: None,
        start: true,
    };
    match mgr.add_video(req).await {
        Ok(made) => serde_json::json!({ "ok": true, "name": made.first().map(|d| d.file_name.clone()), "files": made.len() }),
        Err(e) => failed(&e),
    }
}

fn is_extension(origin: &str) -> bool {
    origin.starts_with("chrome-extension://")
        || origin.starts_with("moz-extension://")
        || origin.starts_with("extension://") // Edge / Opera variants
}

async fn respond(sock: &mut TcpStream, code: u16, body: &str) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let msg = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    sock.write_all(msg.as_bytes()).await?;
    sock.shutdown().await
}
