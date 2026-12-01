//! yt-dlp, optional and off by default: for pages DownLite cannot read itself
//! it lists the formats (`-J`), and downloads the one that was picked as a
//! child process whose progress becomes an ordinary row. Stopping kills the
//! child; resuming runs it again with `--continue`, which picks the partial
//! file up.
//!
//! The program is never fetched on its own. The settings screen shows the
//! size of the official release and downloads it only when asked.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio_util::sync::CancellationToken;

use super::manager::{DownloadManager, Job};
use super::model::{Segment, Status};
use super::util::now_ms;
use super::worker::RunError;

pub const RELEASE_API: &str = "https://api.github.com/repos/yt-dlp/yt-dlp/releases/latest";
/// Where the official downloads live; nothing else is accepted.
pub const RELEASE_HOST: &str = "https://github.com/yt-dlp/yt-dlp/releases/download/";
pub const EXE_NAME: &str = "yt-dlp.exe";

#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Format {
    /// What `-f` takes.
    pub id: String,
    pub label: String,
    pub ext: String,
    pub size: Option<u64>,
    pub audio_only: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct YtInfo {
    pub title: String,
    pub duration: f64,
    pub formats: Vec<Format>,
    /// ffmpeg is there, so a picture and its sound can be merged.
    pub ffmpeg: bool,
    pub suggested_dir: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Release {
    pub version: String,
    pub size: u64,
    pub url: String,
    #[serde(skip)]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct YtStatus {
    pub found: bool,
    pub path: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Progress {
    pub done: u64,
    pub total: Option<u64>,
    pub speed: Option<f64>,
}

// ------------------------------------------------------------------- parsing

fn human(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", units[i]) }
}

/// The list `-J` printed, reduced to what can be downloaded as one file: a
/// picture with its sound, or sound alone, over plain HTTP. With ffmpeg, a
/// picture without sound is offered too, merged with the best sound.
pub fn parse_formats(json: &Value, ffmpeg: bool) -> Result<(String, f64, Vec<Format>), String> {
    if json.get("_type").and_then(Value::as_str) == Some("playlist") || json.get("entries").is_some() {
        return Err("This address is a playlist or a channel. Paste the address of one video".into());
    }
    let title = json.get("title").and_then(Value::as_str).unwrap_or("video").to_string();
    let duration = json.get("duration").and_then(Value::as_f64).unwrap_or(0.0);
    let list = json.get("formats").and_then(Value::as_array).ok_or("yt-dlp found no formats for this address")?;
    let text = |f: &Value, k: &str| f.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let none = |s: &str| s.is_empty() || s == "none";
    let mut video: Vec<(u64, Format)> = Vec::new();
    let mut audio: Vec<(u64, Format)> = Vec::new();
    let mut merged: Vec<(u64, Format)> = Vec::new();
    for f in list {
        let (id, ext) = (text(f, "format_id"), text(f, "ext"));
        let (vc, ac, proto) = (text(f, "vcodec"), text(f, "acodec"), text(f, "protocol"));
        if id.is_empty() || ext.is_empty() {
            continue;
        }
        let size = f.get("filesize").and_then(Value::as_u64).or_else(|| f.get("filesize_approx").and_then(Value::as_f64).map(|v| v as u64));
        let height = f.get("height").and_then(Value::as_u64).unwrap_or(0);
        let abr = f.get("abr").and_then(Value::as_f64).or_else(|| f.get("tbr").and_then(Value::as_f64)).unwrap_or(0.0);
        let size_text = size.map(|s| format!(" · {}", human(s))).unwrap_or_default();
        let direct = proto == "https" || proto == "http";
        if !none(&vc) && !none(&ac) && direct {
            let label = format!("{}{} · {ext}{size_text}", if height > 0 { format!("{height}p") } else { "Video".into() }, if ffmpeg { " · picture and sound" } else { "" });
            video.push((height, Format { id, label, ext, size, audio_only: false }));
        } else if none(&vc) && !none(&ac) && direct {
            let label = format!("Audio · {ext}{}{size_text}", if abr > 0.0 { format!(" · {} kbps", abr.round() as u64) } else { String::new() });
            audio.push((abr as u64, Format { id, label, ext, size, audio_only: true }));
        } else if ffmpeg && !none(&vc) && none(&ac) && direct {
            let label = format!("{}{} · merged with the best sound by ffmpeg{size_text}", if height > 0 { format!("{height}p") } else { "Video".into() }, "");
            merged.push((height, Format { id: format!("{id}+bestaudio/{id}"), label, ext: if ext == "webm" { "webm".into() } else { "mp4".into() }, size, audio_only: false }));
        }
    }
    video.sort_by_key(|(h, _)| std::cmp::Reverse(*h));
    audio.sort_by_key(|(a, _)| std::cmp::Reverse(*a));
    merged.sort_by_key(|(h, _)| std::cmp::Reverse(*h));
    let formats: Vec<Format> = video.into_iter().chain(merged).chain(audio).map(|(_, f)| f).collect();
    if formats.is_empty() {
        return Err(if ffmpeg {
            "yt-dlp lists no format DownLite can save from this address".into()
        } else {
            "yt-dlp lists no format that is a single file for this address. Its formats need ffmpeg to be joined, which is not installed".into()
        });
    }
    Ok((title, duration, formats))
}

/// "45.60MiB" -> bytes.
fn parse_size(s: &str) -> Option<u64> {
    let s = s.trim().trim_start_matches('~');
    let split = s.find(|c: char| c.is_ascii_alphabetic())?;
    let (num, unit) = s.split_at(split);
    let n: f64 = num.trim().parse().ok()?;
    let mult = match unit.trim() {
        "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024f64.powi(4),
        "KB" => 1e3,
        "MB" => 1e6,
        "GB" => 1e9,
        _ => return None,
    };
    Some((n * mult) as u64)
}

/// One line of yt-dlp's output as progress: either our own template line
/// (`DLP downloaded total estimate speed`) or yt-dlp's usual
/// `[download]  45.3% of 12.34MiB at 1.23MiB/s ETA 00:05`.
pub fn parse_progress(line: &str) -> Option<Progress> {
    let line = line.trim();
    if let Some(rest) = line.strip_prefix("DLP ") {
        let v: Vec<Option<f64>> = rest.split_whitespace().map(|v| v.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0)).collect();
        let done = (*v.first()?)?;
        let total = v.get(1).copied().flatten().or(v.get(2).copied().flatten());
        let speed = v.get(3).copied().flatten();
        return Some(Progress { done: done as u64, total: total.map(|t| t as u64).filter(|t| *t > 0), speed });
    }
    let rest = line.strip_prefix("[download]")?.trim();
    let (pct, tail) = rest.split_once('%')?;
    let pct: f64 = pct.trim().parse().ok()?;
    let tail = tail.trim();
    let size = tail.strip_prefix("of")?.trim().trim_start_matches('~').trim();
    let size_str = size.split_whitespace().next()?;
    let total = parse_size(size_str)?;
    let speed = tail.split(" at ").nth(1).and_then(|s| s.split_whitespace().next()).and_then(|s| parse_size(s.trim_end_matches("/s"))).map(|s| s as f64);
    Some(Progress { done: (total as f64 * pct / 100.0) as u64, total: Some(total), speed })
}

/// The reason yt-dlp gave for failing, in a sentence.
pub fn failure_text(stderr: &[String], code: Option<i32>) -> String {
    let err = stderr.iter().rev().find_map(|l| l.trim().strip_prefix("ERROR:").map(|e| e.trim().to_string()));
    match err {
        Some(e) if e.to_ascii_lowercase().contains("ffmpeg") || e.to_ascii_lowercase().contains("ffprobe") => {
            format!("yt-dlp needs ffmpeg for this format ({e}). Pick a format that is a single file")
        }
        Some(e) => format!("yt-dlp: {e}"),
        None => format!("yt-dlp stopped with code {}", code.map(|c| c.to_string()).unwrap_or_else(|| "unknown".into())),
    }
}

// ------------------------------------------------------------------ running

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn command(exe: &Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(exe);
    c.stdin(Stdio::null()).kill_on_drop(true);
    #[cfg(windows)]
    c.creation_flags(CREATE_NO_WINDOW);
    c
}

/// Arguments every run gets: no user config, the browser's headers, the proxy.
pub fn common_args(headers: &[(String, String)], proxy: Option<&str>) -> Vec<String> {
    let mut a: Vec<String> = ["--ignore-config", "--no-warnings", "--no-playlist", "--no-colors"].map(String::from).to_vec();
    for (k, v) in headers {
        if v.is_empty() || v.contains(['\r', '\n']) {
            continue;
        }
        match k.to_ascii_lowercase().as_str() {
            "user-agent" => a.extend(["--user-agent".into(), v.clone()]),
            "referer" => a.extend(["--referer".into(), v.clone()]),
            "cookie" | "origin" | "authorization" => a.extend(["--add-header".into(), format!("{k}:{v}")]),
            _ => {}
        }
    }
    if let Some(p) = proxy {
        a.extend(["--proxy".into(), p.to_string()]);
    }
    a
}

/// Run to the end and collect the output; at most `limit` of waiting.
pub async fn capture(exe: &Path, args: &[String], limit: Duration) -> Result<(String, String, Option<i32>), String> {
    let child = command(exe)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Could not start {}: {e}", exe.display()))?;
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .map_err(|_| "yt-dlp took too long to answer".to_string())?
        .map_err(|e| format!("yt-dlp failed: {e}"))?;
    Ok((String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string(), out.status.code()))
}

pub async fn version(exe: &Path) -> Result<String, String> {
    if !exe.is_file() {
        return Err(format!("There is no file at {}", exe.display()));
    }
    let (out, err, code) = capture(exe, &["--version".to_string()], Duration::from_secs(20)).await?;
    let v = out.trim().to_string();
    if code != Some(0) || v.is_empty() || v.contains(' ') {
        return Err(format!("That file did not answer like yt-dlp does{}", err.lines().next().map(|l| format!(" ({l})")).unwrap_or_default()));
    }
    Ok(v)
}

/// Is ffmpeg findable: next to yt-dlp, or on the PATH?
pub fn has_ffmpeg(exe: &Path) -> bool {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    if exe.parent().is_some_and(|d| d.join(name).is_file()) {
        return true;
    }
    std::env::var_os("PATH").is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(name).is_file()))
}

pub async fn list_formats(exe: &Path, url: &str, headers: &[(String, String)], proxy: Option<&str>) -> Result<(String, f64, Vec<Format>, bool), String> {
    let mut args = common_args(headers, proxy);
    args.extend(["-J".into(), "--".into(), url.to_string()]);
    let (out, err, code) = capture(exe, &args, Duration::from_secs(120)).await?;
    if code != Some(0) {
        return Err(failure_text(&err.lines().map(str::to_string).collect::<Vec<_>>(), code));
    }
    let json: Value = serde_json::from_str(out.trim()).map_err(|_| "yt-dlp answered with something that is not a list of formats".to_string())?;
    let ffmpeg = has_ffmpeg(exe);
    let (title, duration, formats) = parse_formats(&json, ffmpeg)?;
    Ok((title, duration, formats, ffmpeg))
}

/// The release the settings screen offers: version, file name and size from
/// GitHub's own listing. Only the official project is accepted.
pub async fn release(client: &reqwest::Client, api: Option<&str>) -> Result<Release, String> {
    let url = api.unwrap_or(RELEASE_API);
    let resp = tokio::time::timeout(
        Duration::from_secs(30),
        client.get(url).header("Accept", "application/vnd.github+json").header("User-Agent", "DownLite").send(),
    )
    .await
    .map_err(|_| "GitHub did not answer".to_string())?
    .map_err(|e| format!("Could not reach GitHub: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("GitHub answered {}", resp.status()));
    }
    let body = resp.bytes().await.map_err(|e| format!("GitHub's answer could not be read: {e}"))?;
    let json: Value = serde_json::from_slice(&body).map_err(|e| format!("GitHub's answer could not be read: {e}"))?;
    let asset = json
        .get("assets")
        .and_then(Value::as_array)
        .and_then(|a| a.iter().find(|x| x.get("name").and_then(Value::as_str) == Some(EXE_NAME)))
        .ok_or("The latest yt-dlp release has no yt-dlp.exe")?;
    let dl = asset.get("browser_download_url").and_then(Value::as_str).unwrap_or("").to_string();
    if api.is_none() && !dl.starts_with(RELEASE_HOST) {
        return Err("The download address is not the official yt-dlp one, so DownLite will not use it".into());
    }
    Ok(Release {
        version: json.get("tag_name").and_then(Value::as_str).unwrap_or("").to_string(),
        size: asset.get("size").and_then(Value::as_u64).unwrap_or(0),
        url: dl,
        sha256: asset.get("digest").and_then(Value::as_str).and_then(|d| d.strip_prefix("sha256:")).map(|d| d.to_ascii_lowercase()),
    })
}

/// Download the release to `target`, checking its size and checksum.
pub async fn install(client: &reqwest::Client, rel: &Release, target: &Path, progress: impl Fn(u64, u64)) -> Result<(), String> {
    use futures_util::StreamExt;
    let part = target.with_extension("exe.part");
    if let Some(dir) = target.parent() {
        tokio::fs::create_dir_all(dir).await.map_err(|e| format!("Cannot create {}: {e}", dir.display()))?;
    }
    let resp = client.get(&rel.url).header("User-Agent", "DownLite").send().await.map_err(|e| format!("Could not download: {e}"))?;
    if !resp.status().is_success() {
        return Err(format!("The download failed: {}", resp.status()));
    }
    let total = resp.content_length().unwrap_or(rel.size);
    let mut file = tokio::fs::File::create(&part).await.map_err(|e| format!("Cannot write {}: {e}", part.display()))?;
    let mut hash = Sha256::new();
    let mut done = 0u64;
    let mut stream = resp.bytes_stream();
    let mut last = std::time::Instant::now();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| format!("The download was interrupted: {e}"))?;
        hash.update(&chunk);
        file.write_all(&chunk).await.map_err(|e| format!("Cannot write the file: {e}"))?;
        done += chunk.len() as u64;
        if last.elapsed() > Duration::from_millis(200) {
            last = std::time::Instant::now();
            progress(done, total);
        }
    }
    file.flush().await.map_err(|e| format!("Cannot write the file: {e}"))?;
    drop(file);
    progress(done, total);
    let sum = format!("{:x}", hash.finalize());
    let bad = if rel.size > 0 && done != rel.size {
        Some(format!("The file has {done} bytes, but the release lists {}", rel.size))
    } else if rel.sha256.as_deref().is_some_and(|want| want != sum) {
        Some("The file does not match the checksum GitHub lists for it".to_string())
    } else {
        None
    };
    if let Some(e) = bad {
        let _ = tokio::fs::remove_file(&part).await;
        return Err(format!("{e}. It was deleted"));
    }
    tokio::fs::rename(&part, target).await.map_err(|e| format!("Cannot finish the file: {e}"))
}

// ------------------------------------------------------------------ a download

fn proxy_arg(mgr: &DownloadManager) -> Option<String> {
    let p = mgr.settings().proxy;
    if p.mode != "manual" || p.host.is_empty() || p.port == 0 || !p.username.is_empty() {
        return None; // a proxy that needs a login is not put on a command line
    }
    let scheme = if p.kind == "socks5" { "socks5h" } else { "http" };
    Some(format!("{scheme}://{}:{}", p.host, p.port))
}

fn complete(mgr: &DownloadManager, job: &Job, path: &Path) {
    let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
    {
        let mut r = job.rec.lock().unwrap();
        if let Some(n) = path.file_name() {
            r.file_name = n.to_string_lossy().to_string();
        }
        r.total_size = Some(len);
        r.segments = vec![Segment { start: 0, end: len.max(1), downloaded: len.max(1), claimed: false }];
        r.status = Status::Completed;
        r.error = None;
        r.completed_at = Some(now_ms());
    }
    job.live_on(false);
    mgr.changed();
}

pub(crate) async fn execute(mgr: &Arc<DownloadManager>, job: &Arc<Job>, token: &CancellationToken) -> Result<(), RunError> {
    let (url, headers, task, final_path, dir, own_limit) = {
        let r = job.rec.lock().unwrap();
        (r.url.clone(), r.headers.clone(), r.stream.clone(), r.final_path(), std::path::PathBuf::from(&r.save_dir), r.speed_limit_kbps)
    };
    let task = task.ok_or_else(|| RunError::permanent("Not a yt-dlp download"))?;
    let exe = mgr.ytdlp_exe(None);
    if !exe.is_file() {
        return Err(RunError::permanent(format!("yt-dlp was not found at {}. Check Settings, Videos", exe.display())));
    }
    tokio::fs::create_dir_all(&dir).await.map_err(|e| RunError::permanent(format!("Cannot create folder {}: {e}", dir.display())))?;
    let stem = final_path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "video".into());
    let template: PathBuf = dir.join(format!("{}.%(ext)s", stem.replace('%', "%%")));

    let mut args = common_args(&headers, proxy_arg(mgr).as_deref());
    let global = mgr.effective_speed_limit_kbps();
    let limit = [global, own_limit].into_iter().filter(|l| *l > 0).min();
    if let Some(k) = limit {
        args.extend(["--limit-rate".into(), format!("{k}K")]);
    }
    args.extend([
        "--newline".into(),
        "--continue".into(),
        "--no-mtime".into(),
        "--progress-template".into(),
        "download:DLP %(progress.downloaded_bytes)s %(progress.total_bytes)s %(progress.total_bytes_estimate)s %(progress.speed)s".into(),
        "-f".into(),
        task.source.clone(),
        "-o".into(),
        template.to_string_lossy().to_string(),
        "--".into(),
        url,
    ]);

    let mut child = command(&exe)
        .args(&args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| RunError::permanent(format!("Could not start yt-dlp: {e}")))?;
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let errors = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let err_sink = errors.clone();
    let err_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(l)) = lines.next_line().await {
            let mut v = err_sink.lock().unwrap();
            v.push(l);
            if v.len() > 40 {
                v.remove(0);
            }
        }
    });

    {
        let mut r = job.rec.lock().unwrap();
        r.status = Status::Downloading;
        r.error = None;
    }
    job.conns.store(1, std::sync::atomic::Ordering::SeqCst);
    job.live_on(true);
    mgr.changed();

    let mut lines = BufReader::new(stdout).lines();
    let mut destination: Option<PathBuf> = None;
    let cancelled = loop {
        tokio::select! {
            l = lines.next_line() => match l {
                Ok(Some(line)) => {
                    if let Some(p) = parse_progress(&line) {
                        job.set_live_bytes(p.done);
                        let mut r = job.rec.lock().unwrap();
                        if let Some(t) = p.total {
                            r.total_size = Some(t);
                            r.segments = vec![Segment { start: 0, end: t, downloaded: p.done.min(t), claimed: false }];
                        }
                        drop(r);
                        mgr.changed();
                    } else if let Some(d) = line.strip_prefix("[download] Destination:") {
                        destination = Some(PathBuf::from(d.trim()));
                    }
                }
                _ => break false,
            },
            _ = token.cancelled() => break true,
        }
    };
    if cancelled {
        let _ = child.kill().await;
        let _ = child.wait().await;
        err_task.abort();
        job.conns.store(0, std::sync::atomic::Ordering::SeqCst);
        job.live_on(false);
        return Err(RunError::permanent("Cancelled"));
    }
    let status = child.wait().await.map_err(|e| RunError::permanent(format!("yt-dlp failed: {e}")))?;
    let _ = err_task.await;
    job.conns.store(0, std::sync::atomic::Ordering::SeqCst);
    if !status.success() {
        job.live_on(false);
        let lines = errors.lock().unwrap().clone();
        return Err(RunError::permanent(failure_text(&lines, status.code())));
    }

    // where did the file end up? Usually exactly where it was asked to.
    let found = if final_path.is_file() {
        Some(final_path.clone())
    } else if destination.as_ref().is_some_and(|d| d.is_file()) {
        destination
    } else {
        newest_with_stem(&dir, &stem)
    };
    match found {
        Some(p) => {
            complete(mgr, job, &p);
            Ok(())
        }
        None => {
            job.live_on(false);
            Err(RunError::permanent("yt-dlp finished, but the file is not in the folder"))
        }
    }
}

/// The newest finished file `stem.*` in the folder (not a leftover .part).
fn newest_with_stem(dir: &Path, stem: &str) -> Option<PathBuf> {
    let prefix = format!("{}.", stem.to_lowercase());
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_lowercase();
            n.starts_with(&prefix) && !n.ends_with(".part") && !n.ends_with(".ytdl") && e.path().is_file()
        })
        .max_by_key(|e| e.metadata().and_then(|m| m.modified()).ok())
        .map(|e| e.path())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn progress_from_the_template_line() {
        let p = parse_progress("DLP 1048576 4194304 NA 524288.5").unwrap();
        assert_eq!((p.done, p.total), (1_048_576, Some(4_194_304)));
        assert_eq!(p.speed, Some(524_288.5));
        // total unknown: the estimate stands in for it
        let p = parse_progress("DLP 100 NA 2000 NA").unwrap();
        assert_eq!((p.done, p.total, p.speed), (100, Some(2000), None));
        let p = parse_progress("DLP 100 NA NA NA").unwrap();
        assert_eq!((p.done, p.total), (100, None));
        assert!(parse_progress("DLP NA NA NA NA").is_none());
    }

    #[test]
    fn progress_from_the_usual_lines() {
        let p = parse_progress("[download]  45.3% of   12.34MiB at    1.23MiB/s ETA 00:05").unwrap();
        assert_eq!(p.total, Some((12.34 * 1024.0 * 1024.0) as u64));
        assert!((p.done as f64 / p.total.unwrap() as f64 - 0.453).abs() < 0.001);
        assert_eq!(p.speed, Some((1.23f64 * 1024.0 * 1024.0).floor()));
        let p = parse_progress("[download]   1.0% of ~ 200.00MiB at  Unknown B/s ETA Unknown").unwrap();
        assert_eq!(p.total, Some(200 * 1024 * 1024));
        assert_eq!(p.speed, None);
        let p = parse_progress("[download] 100% of    5.00MiB in 00:00:03 at 1.60MiB/s").unwrap();
        assert_eq!((p.done, p.total), (5 * 1024 * 1024, Some(5 * 1024 * 1024)));
        assert!(parse_progress("[download] Destination: x.mp4").is_none());
        assert!(parse_progress("[info] Downloading 1 format(s): 18").is_none());
    }

    #[test]
    fn formats_without_ffmpeg_are_single_files_only() {
        let j = json!({"title":"A video","duration":93.5,"formats":[
            {"format_id":"sb0","ext":"mhtml","vcodec":"none","acodec":"none","protocol":"mhtml"},
            {"format_id":"139","ext":"m4a","vcodec":"none","acodec":"mp4a.40.5","abr":48.0,"filesize":900000,"protocol":"https"},
            {"format_id":"140","ext":"m4a","vcodec":"none","acodec":"mp4a.40.2","abr":129.5,"filesize":2400000,"protocol":"https"},
            {"format_id":"18","ext":"mp4","vcodec":"avc1","acodec":"mp4a","height":360,"filesize":9000000,"protocol":"https"},
            {"format_id":"22","ext":"mp4","vcodec":"avc1","acodec":"mp4a","height":720,"filesize_approx":30000000.0,"protocol":"https"},
            {"format_id":"137","ext":"mp4","vcodec":"avc1","acodec":"none","height":1080,"protocol":"https"},
            {"format_id":"hls-720","ext":"mp4","vcodec":"avc1","acodec":"mp4a","height":720,"protocol":"m3u8_native"}
        ]});
        let (title, dur, f) = parse_formats(&j, false).unwrap();
        assert_eq!((title.as_str(), dur), ("A video", 93.5));
        let ids: Vec<&str> = f.iter().map(|x| x.id.as_str()).collect();
        assert_eq!(ids, vec!["22", "18", "140", "139"], "pictures with sound by height, then sound by bit rate; no video-only, no fragments");
        assert!(f[0].label.starts_with("720p") && f[0].label.contains("mp4"));
        assert_eq!(f[0].size, Some(30_000_000));
        assert!(f[2].audio_only && f[2].label.contains("130 kbps"));
        // with ffmpeg the picture-only formats come in, merged with the best sound
        let (_, _, f) = parse_formats(&j, true).unwrap();
        assert!(f.iter().any(|x| x.id == "137+bestaudio/137" && x.label.contains("ffmpeg")));
    }

    #[test]
    fn nothing_usable_and_playlists_say_so() {
        let only_video = json!({"title":"t","formats":[{"format_id":"137","ext":"mp4","vcodec":"avc1","acodec":"none","protocol":"https"}]});
        let e = parse_formats(&only_video, false).unwrap_err();
        assert!(e.contains("ffmpeg"), "{e}");
        let list = json!({"_type":"playlist","entries":[]});
        assert!(parse_formats(&list, false).unwrap_err().contains("playlist"));
    }

    #[test]
    fn failures_in_words() {
        let lines = vec!["WARNING: x".to_string(), "ERROR: [generic] Unsupported URL: https://x/".to_string()];
        assert_eq!(failure_text(&lines, Some(1)), "yt-dlp: [generic] Unsupported URL: https://x/");
        let lines = vec!["ERROR: ffprobe and ffmpeg not found".to_string()];
        assert!(failure_text(&lines, Some(1)).contains("needs ffmpeg"));
        assert_eq!(failure_text(&[], Some(3)), "yt-dlp stopped with code 3");
    }

    #[test]
    fn the_browsers_headers_become_options() {
        let a = common_args(
            &[("Cookie".into(), "a=b".into()), ("Referer".into(), "https://r/".into()), ("User-Agent".into(), "UA".into()), ("X-Other".into(), "1".into())],
            Some("http://127.0.0.1:8080"),
        );
        let s = a.join(" ");
        assert!(s.contains("--add-header Cookie:a=b") && s.contains("--referer https://r/") && s.contains("--user-agent UA"));
        assert!(s.contains("--proxy http://127.0.0.1:8080") && !s.contains("X-Other"));
        assert!(s.contains("--ignore-config") && s.contains("--no-playlist"));
    }
}
