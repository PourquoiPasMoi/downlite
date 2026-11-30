//! Play a torrent's media file while it downloads.
//!
//! librqbit can hand out a seekable reader for one file of a torrent
//! (`ManagedTorrent::stream`): reading it waits for the pieces at the read
//! position and, while it is open, those pieces jump to the front of the
//! download queue. We serve that reader over a tiny HTTP server that listens on
//! the loopback address only, with a random secret in the address, and point
//! the system's media player at it. Players seek with Range requests, which
//! the reader follows, so skipping ahead fetches the part that is wanted.

use std::io::SeekFrom;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};

use crate::torrent::TorrentHub;

const MAX_HEAD: usize = 16 * 1024;

pub struct Server {
    pub port: u16,
    pub token: String,
}

/// Content type for the files we offer to play, `None` for anything else.
pub fn media_mime(name: &str) -> Option<&'static str> {
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    Some(match ext.as_str() {
        "mp4" | "m4v" => "video/mp4",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "wmv" => "video/x-ms-wmv",
        "flv" => "video/x-flv",
        "mpg" | "mpeg" => "video/mpeg",
        "ts" | "m2ts" | "mts" => "video/mp2t",
        "mp3" => "audio/mpeg",
        "m4a" => "audio/mp4",
        "aac" => "audio/aac",
        "flac" => "audio/flac",
        "wav" => "audio/wav",
        "ogg" | "oga" | "opus" => "audio/ogg",
        "wma" => "audio/x-ms-wma",
        _ => return None,
    })
}

/// Start the loopback server. Called once, on the first Play.
pub async fn start(hub: Arc<TorrentHub>) -> Result<Server, String> {
    let listener = TcpListener::bind(("127.0.0.1", 0))
        .await
        .map_err(|e| format!("Could not open the local address for the player: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let token = uuid::Uuid::new_v4().simple().to_string();
    let secret = token.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let (sock, peer) = match listener.accept().await {
                Ok(x) => x,
                Err(_) => {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
            };
            if !peer.ip().is_loopback() {
                continue;
            }
            let (hub, secret) = (hub.clone(), secret.clone());
            tauri::async_runtime::spawn(async move {
                let _ = handle(sock, hub, &secret).await;
            });
        }
    });
    Ok(Server { port, token })
}

async fn reply(sock: &mut TcpStream, code: u16, reason: &str, extra: &str) -> std::io::Result<()> {
    let msg = format!("HTTP/1.1 {code} {reason}\r\n{extra}Content-Length: 0\r\nConnection: close\r\n\r\n");
    sock.write_all(msg.as_bytes()).await?;
    sock.shutdown().await
}

/// `Range: bytes=a-b` / `a-` / `-n` against a file of `len` bytes: (start, end inclusive).
fn parse_range(v: &str, len: u64) -> Option<(u64, u64)> {
    let spec = v.trim().strip_prefix("bytes=")?;
    let spec = spec.split(',').next()?.trim();
    let (a, b) = spec.split_once('-')?;
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 {
            return None;
        }
        return Some((len.saturating_sub(n), len - 1));
    }
    let start: u64 = a.parse().ok()?;
    let end: u64 = if b.is_empty() { len.checked_sub(1)? } else { b.parse::<u64>().ok()?.min(len.checked_sub(1)?) };
    (start <= end).then_some((start, end))
}

async fn handle(mut sock: TcpStream, hub: Arc<TorrentHub>, secret: &str) -> std::io::Result<()> {
    let mut data = Vec::new();
    let mut buf = [0u8; 2048];
    let head = loop {
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break String::from_utf8_lossy(&data[..i]).to_string();
        }
        if data.len() > MAX_HEAD {
            return reply(&mut sock, 431, "Request Header Fields Too Large", "").await;
        }
        let n = tokio::time::timeout(Duration::from_secs(10), sock.read(&mut buf))
            .await
            .map_err(|_| std::io::Error::other("timeout"))??;
        if n == 0 {
            return Ok(());
        }
        data.extend_from_slice(&buf[..n]);
    };
    let mut lines = head.lines();
    let mut first = lines.next().unwrap_or("").split_whitespace();
    let (method, path) = (first.next().unwrap_or(""), first.next().unwrap_or(""));
    if method != "GET" && method != "HEAD" {
        return reply(&mut sock, 405, "Method Not Allowed", "Allow: GET, HEAD\r\n").await;
    }
    let range = lines.find_map(|l| {
        let (k, v) = l.split_once(':')?;
        k.trim().eq_ignore_ascii_case("range").then(|| v.trim().to_string())
    });

    // /<secret>/<info hash>/<file index>/<name>
    let path = path.split(['?', '#']).next().unwrap_or("");
    let mut parts = path.trim_start_matches('/').splitn(4, '/');
    let (tok, hash, idx) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    if tok != secret {
        return reply(&mut sock, 404, "Not Found", "").await;
    }
    let Ok(idx) = idx.parse::<usize>() else { return reply(&mut sock, 404, "Not Found", "").await };
    let Some(torrent) = hub.stream_target(hash) else { return reply(&mut sock, 404, "Not Found", "").await };
    let Some((name, len)) = torrent
        .with_metadata(|m| m.file_infos.get(idx).map(|f| (f.relative_filename.to_string_lossy().to_string(), f.len)))
        .ok()
        .flatten()
    else {
        return reply(&mut sock, 404, "Not Found", "").await;
    };
    let mime = media_mime(&name).unwrap_or("application/octet-stream");

    let (status, start, end) = match range.as_deref() {
        Some(r) if len > 0 => match parse_range(r, len) {
            Some((a, b)) => ("206 Partial Content", a, b),
            None => {
                return reply(&mut sock, 416, "Range Not Satisfiable", &format!("Content-Range: bytes */{len}\r\n")).await;
            }
        },
        _ => ("200 OK", 0, len.saturating_sub(1)),
    };
    let body_len = if len == 0 { 0 } else { end - start + 1 };
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nContent-Length: {body_len}\r\nAccept-Ranges: bytes\r\nCache-Control: no-store\r\nConnection: close\r\n"
    );
    if status.starts_with("206") {
        head.push_str(&format!("Content-Range: bytes {start}-{end}/{len}\r\n"));
    }
    head.push_str("\r\n");
    sock.write_all(head.as_bytes()).await?;
    if method == "HEAD" || body_len == 0 {
        return sock.shutdown().await;
    }

    let mut stream = match torrent.stream(idx).await {
        Ok(s) => s,
        Err(_) => return sock.shutdown().await,
    };
    stream.seek(SeekFrom::Start(start)).await?;
    let mut body = BufReader::with_capacity(256 * 1024, stream.take(body_len));
    let _ = tokio::io::copy(&mut body, &mut sock).await;
    let _ = sock.shutdown().await;
    Ok(())
}

/// Open the address in the system's media player. A small playlist file is
/// opened with whatever app Windows uses for playlists (the media player), as
/// a player cannot be given an address through "open with" otherwise. If that
/// fails the address goes to the browser, which plays the common formats.
pub fn open_in_player(app: &AppHandle, dir: &Path, key: &str, title: &str, url: &str) -> Result<(), String> {
    let _ = std::fs::create_dir_all(dir);
    let list = dir.join(format!("{key}.m3u"));
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    let text = format!("#EXTM3U\r\n#EXTINF:-1,{title}\r\n{url}\r\n");
    if std::fs::write(&list, text).is_ok()
        && app.opener().open_path(list.to_string_lossy(), None::<&str>).is_ok()
    {
        return Ok(());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("Could not open a player: {e}"))
}

#[cfg(test)]
mod tests {
    use super::{media_mime, parse_range};

    #[test]
    fn ranges() {
        assert_eq!(parse_range("bytes=0-9", 100), Some((0, 9)));
        assert_eq!(parse_range("bytes=90-", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=-10", 100), Some((90, 99)));
        assert_eq!(parse_range("bytes=50-500", 100), Some((50, 99)));
        assert_eq!(parse_range("bytes=100-", 100), None);
        assert_eq!(parse_range("items=1-2", 100), None);
    }

    #[test]
    fn media() {
        assert_eq!(media_mime("Movie.MKV"), Some("video/x-matroska"));
        assert_eq!(media_mime("readme.txt"), None);
        assert_eq!(media_mime("noext"), None);
    }
}
