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

/// Open the address in a media player.
///
/// A player cannot be given an address through "open with", so, in order:
/// 1. the program Windows uses for this kind of file, started with the address
///    (VLC, MPC-HC, mpv and the like; store apps such as the new Media Player
///    cannot be started with an address, so they do not count);
/// 2. the program Windows uses for playlists (.m3u), given a small playlist;
/// 3. the default browser, for formats it plays by itself (mp4, webm, mp3...);
/// 4. the playlist file through the shell, which makes Windows ask which app
///    to use (tick "always" there and the next Play goes straight to it).
pub fn open_in_player(app: &AppHandle, dir: &Path, key: &str, title: &str, url: &str) -> Result<(), String> {
    let ext = title.rsplit_once('.').map(|(_, e)| format!(".{}", e.to_ascii_lowercase()));
    if let Some(ext) = &ext {
        if launch_handler(ext, url) {
            return Ok(());
        }
    }
    let _ = std::fs::create_dir_all(dir);
    let list = dir.join(format!("{key}.m3u"));
    let title: String = title.chars().filter(|c| !c.is_control()).collect();
    let text = format!("#EXTM3U\r\n#EXTINF:-1,{title}\r\n{url}\r\n");
    let wrote = std::fs::write(&list, text).is_ok();
    let browser_ok = matches!(
        ext.as_deref(),
        Some(".mp4" | ".m4v" | ".webm" | ".mp3" | ".m4a" | ".aac" | ".flac" | ".wav" | ".ogg" | ".oga" | ".opus")
    );
    if wrote && launch_handler(".m3u", &list.to_string_lossy()) {
        return Ok(());
    }
    if !browser_ok
        && wrote
        && app.opener().open_path(list.to_string_lossy(), None::<&str>).is_ok()
    {
        return Ok(());
    }
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("Could not open a player: {e}"))
}

/// The "open" command Windows has registered for an extension.
#[cfg(windows)]
fn assoc_command(ext: &str) -> Option<String> {
    use windows_sys::Win32::UI::Shell::AssocQueryStringW;
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (ext, verb) = (wide(ext), wide("open"));
    let mut buf = vec![0u16; 2048];
    let mut len = buf.len() as u32;
    // 1024 = ASSOCF_INIT_IGNOREUNKNOWN: an extension nobody claims is "none".
    let hr = unsafe {
        AssocQueryStringW(
            1024,
            1, // ASSOCSTR_COMMAND
            ext.as_ptr(),
            verb.as_ptr(),
            buf.as_mut_ptr(),
            &mut len,
        )
    };
    if hr != 0 || len == 0 {
        return None;
    }
    let s = String::from_utf16_lossy(&buf[..(len as usize - 1).min(buf.len())]);
    (!s.trim().is_empty()).then_some(s)
}

/// Start the program registered for `ext` with `target` in place of the file.
#[cfg(windows)]
fn launch_handler(ext: &str, target: &str) -> bool {
    use std::os::windows::process::CommandExt;
    let Some(cmd) = assoc_command(ext) else { return false };
    let Some((exe, rest)) = split_command(&cmd, target) else { return false };
    let low = exe.to_ascii_lowercase();
    // Shell helpers cannot play an address; leave those to the later steps.
    let helper = ["explorer.exe", "rundll32.exe", "openwith.exe", "dllhost.exe"].iter().any(|h| low.ends_with(h));
    if !low.ends_with(".exe") || helper {
        return false;
    }
    std::process::Command::new(&exe).raw_arg(rest).spawn().is_ok()
}

#[cfg(not(windows))]
fn launch_handler(_: &str, _: &str) -> bool {
    false
}

/// Split a registry "open" command into the program and its arguments, with
/// the file placeholder (`%1`, `%L`, `%*`) replaced by the quoted address and
/// other `%NAME%` words expanded from the environment.
fn split_command(cmd: &str, url: &str) -> Option<(String, String)> {
    let cmd = cmd.trim();
    let (exe, rest) = if let Some(r) = cmd.strip_prefix('"') {
        let end = r.find('"')?;
        (r[..end].to_string(), r[end + 1..].to_string())
    } else {
        let i = cmd.to_ascii_lowercase().find(".exe")?;
        (cmd[..i + 4].to_string(), cmd[i + 4..].to_string())
    };
    let quoted = format!("\"{url}\"");
    let mut out = String::new();
    let mut used = false;
    let mut it = rest.chars().peekable();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match it.peek().copied() {
            Some('1' | 'l' | 'L' | '*') => {
                it.next();
                used = true;
                // inside quotes already: the bare address
                let inside = out.matches('"').count() % 2 == 1;
                out.push_str(if inside { url } else { &quoted });
            }
            Some(d) if d.is_ascii_digit() => {
                it.next();
            }
            _ => {
                let name: String = it.by_ref().take_while(|&c| c != '%').collect();
                out.push_str(&std::env::var(&name).unwrap_or_default());
            }
        }
    }
    if !used {
        out.push(' ');
        out.push_str(&quoted);
    }
    Some((expand_env(&exe), out.trim().to_string()))
}

fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut parts = s.split('%');
    out.push_str(parts.next().unwrap_or(""));
    while let Some(name) = parts.next() {
        match parts.next() {
            Some(after) => {
                out.push_str(&std::env::var(name).unwrap_or_default());
                out.push_str(after);
            }
            None => {
                out.push('%');
                out.push_str(name);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{media_mime, parse_range, split_command};

    #[test]
    fn handler_command() {
        let (exe, args) = split_command(r#""C:\Program Files\VLC\vlc.exe" --started-from-file "%1""#, "http://x/y").unwrap();
        assert_eq!(exe, r"C:\Program Files\VLC\vlc.exe");
        assert_eq!(args, r#"--started-from-file "http://x/y""#);
        let (_, args) = split_command(r#""C:\p\mpv.exe""#, "http://x/y").unwrap();
        assert_eq!(args, r#""http://x/y""#);
        let (_, args) = split_command(r#""C:\p\a.exe" %L"#, "http://x/y").unwrap();
        assert_eq!(args, r#""http://x/y""#);
        assert!(split_command("notepad", "u").is_none());
    }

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
