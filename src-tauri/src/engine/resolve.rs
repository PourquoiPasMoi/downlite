//! From an address to something that can be downloaded in parts: fetch and
//! read the HLS or DASH manifest, list the qualities it offers (for the Add
//! dialog) and turn the chosen one into a `Plan` (for the downloader).

use futures_util::StreamExt;
use reqwest::{StatusCode, Url};

use super::creds::Login;
use super::dash::{self, Kind, Source};
use super::hls::{self, Playlist};
use super::manager::DownloadManager;
use super::model::StreamTask;
use super::probe::{describe, with_headers};
use super::segments::Plan;
use super::worker::RunError;

/// Manifests are text of a few kilobytes; anything much larger is not one.
const MAX_MANIFEST: usize = 8 * 1024 * 1024;
const MANIFEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

pub struct Fetched {
    pub text: String,
    /// The address after redirects: relative links in the manifest count from here.
    pub url: Url,
}

fn status_problem(status: StatusCode) -> RunError {
    if status == StatusCode::UNAUTHORIZED {
        return RunError::permanent("Login required: the server wants a user name and password (press Log in)");
    }
    let msg = if status == StatusCode::FORBIDDEN || status == StatusCode::GONE || status == StatusCode::NOT_FOUND {
        format!("Server responded with {status}. The link may have expired: open the video page again and send it again")
    } else {
        format!("Server responded with {status}")
    };
    if status.is_server_error() || status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::REQUEST_TIMEOUT {
        RunError::transient(msg)
    } else {
        RunError::permanent(msg)
    }
}

/// A GET of a small text file with the browser's headers (and the login, if any).
pub(crate) async fn fetch_text(
    mgr: &DownloadManager,
    url: &str,
    headers: &[(String, String)],
    login: Option<&Login>,
) -> Result<Fetched, RunError> {
    let parsed = Url::parse(url.trim()).map_err(|e| RunError::permanent(format!("Invalid URL: {e}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(RunError::permanent("Only http and https links are supported"));
    }
    let mut req = with_headers(mgr.client().get(parsed), headers);
    if let Some(l) = login {
        req = req.basic_auth(&l.user, Some(&l.password));
    }
    let resp = tokio::time::timeout(MANIFEST_TIMEOUT, req.send())
        .await
        .map_err(|_| RunError::transient("The server did not answer"))?
        .map_err(|e| RunError::transient(format!("Could not connect: {}", describe(&e))))?;
    if !resp.status().is_success() {
        return Err(status_problem(resp.status()));
    }
    let url = resp.url().clone();
    let mut body: Vec<u8> = Vec::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = tokio::time::timeout(MANIFEST_TIMEOUT, stream.next())
        .await
        .map_err(|_| RunError::transient("The server stopped sending"))?
    {
        let chunk = chunk.map_err(|e| RunError::transient(describe(&e)))?;
        if body.len() + chunk.len() > MAX_MANIFEST {
            return Err(RunError::permanent("This address is not a playlist (it is far too large)"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(Fetched { text: String::from_utf8_lossy(&body).to_string(), url })
}

/// A way to save a stream: the video, and when the sound lives apart from it, the audio.
#[derive(Debug, Clone)]
pub struct Choice {
    pub label: String,
    pub height: u32,
    pub bandwidth: u64,
    pub video: Track,
    /// The separate audio (track, its name).
    pub audio: Option<(Track, String)>,
}

#[derive(Debug, Clone)]
pub struct Track {
    /// hls | dash
    pub kind: &'static str,
    /// hls: the media playlist; dash: the representation id
    pub source: String,
    /// The address the download is listed under.
    pub url: String,
    pub bandwidth: u64,
    /// The stream is one plain file: download it like any other address.
    pub direct: bool,
}

#[derive(Debug, Clone)]
pub struct Manifest {
    pub kind: &'static str,
    pub url: String,
    pub title: String,
    pub duration: f64,
    pub choices: Vec<Choice>,
    pub video_ext: &'static str,
}

/// A name for the file when the page gave none: the last meaningful part of the address.
pub fn title_from_url(url: &Url) -> String {
    const GENERIC: [&str; 8] = ["master", "index", "playlist", "manifest", "stream", "video", "main", "chunklist"];
    let segs: Vec<String> = url
        .path_segments()
        .map(|s| s.filter(|x| !x.is_empty()).map(|x| percent_encoding::percent_decode_str(x).decode_utf8_lossy().to_string()).collect())
        .unwrap_or_default();
    for seg in segs.iter().rev() {
        let stem = seg.rsplit_once('.').map(|(a, _)| a).unwrap_or(seg).trim().to_string();
        if !stem.is_empty() && !GENERIC.contains(&stem.to_ascii_lowercase().as_str()) {
            return stem;
        }
    }
    url.host_str().unwrap_or("video").to_string()
}

fn quality_label(height: u32, bandwidth: u64, audio_only: bool) -> String {
    let rate = if bandwidth >= 1_000_000 {
        format!("{:.1} Mbps", bandwidth as f64 / 1e6)
    } else if bandwidth > 0 {
        format!("{} kbps", bandwidth / 1000)
    } else {
        String::new()
    };
    let head = if audio_only {
        "Audio".to_string()
    } else if height > 0 {
        format!("{height}p")
    } else {
        "Video".to_string()
    };
    if rate.is_empty() { head } else { format!("{head} · {rate}") }
}

fn human_lang(r: &hls::Rendition) -> String {
    match &r.language {
        Some(l) if !r.name.to_lowercase().contains(&l.to_lowercase()) => format!("{} ({l})", r.name),
        _ => r.name.clone(),
    }
}

/// Read the manifest at `url` and list what can be saved from it. Fails with a
/// sentence for the person: a live stream, a protected one, not a manifest.
pub(crate) async fn load_manifest(
    mgr: &DownloadManager,
    url: &str,
    headers: &[(String, String)],
    login: Option<&Login>,
) -> Result<Manifest, String> {
    let f = fetch_text(mgr, url, headers, login).await.map_err(|e| e.msg)?;
    let is_dash = f.text.trim_start().starts_with('<') || f.url.path().to_ascii_lowercase().ends_with(".mpd");
    if is_dash {
        return dash_manifest(&f);
    }
    let title = title_from_url(&f.url);
    match hls::parse(&f.text, &f.url)? {
        Playlist::Media(m) => Ok(Manifest {
            kind: "hls",
            url: f.url.to_string(),
            title,
            duration: m.duration(),
            video_ext: hls::extension_of(&m, false),
            choices: vec![Choice {
                label: "Original quality".into(),
                height: 0,
                bandwidth: 0,
                video: Track { kind: "hls", source: f.url.to_string(), url: f.url.to_string(), bandwidth: 0, direct: false },
                audio: None,
            }],
        }),
        Playlist::Master(master) => {
            let mut variants = master.variants.clone();
            variants.sort_by_key(|v| std::cmp::Reverse((v.resolution.map(|r| r.1).unwrap_or(0), v.bandwidth)));
            variants.dedup_by(|a, b| a.url == b.url);
            // look at the best one: this is where a live or protected stream shows
            let first = fetch_text(mgr, &variants[0].url, headers, login).await.map_err(|e| e.msg)?;
            let Playlist::Media(probe) = hls::parse(&first.text, &first.url)? else {
                return Err("The playlist points to another master playlist, which DownLite does not follow".into());
            };
            let audio_only = variants[0].resolution.is_none() && variants[0].codecs.as_deref().is_some_and(|c| !c.contains("avc") && !c.contains("hvc") && !c.contains("hev") && !c.contains("av01") && !c.contains("vp"));
            let choices = variants
                .iter()
                .map(|v| {
                    let audio = v.audio_group.as_deref().and_then(|g| {
                        let group: Vec<&hls::Rendition> = master.audio.iter().filter(|a| a.group == g && a.url.is_some()).collect();
                        let pick = group.iter().find(|a| a.default).or(group.first())?;
                        let u = pick.url.clone()?;
                        Some((Track { kind: "hls", source: u.clone(), url: u, bandwidth: 0, direct: false }, human_lang(pick)))
                    });
                    let height = v.resolution.map(|r| r.1).unwrap_or(0);
                    Choice {
                        label: quality_label(height, v.bandwidth, audio_only),
                        height,
                        bandwidth: v.bandwidth,
                        video: Track { kind: "hls", source: v.url.clone(), url: v.url.clone(), bandwidth: v.bandwidth, direct: false },
                        audio,
                    }
                })
                .collect();
            Ok(Manifest {
                kind: "hls",
                url: f.url.to_string(),
                title,
                duration: probe.duration(),
                video_ext: hls::extension_of(&probe, audio_only),
                choices,
            })
        }
    }
}

fn dash_manifest(f: &Fetched) -> Result<Manifest, String> {
    let mpd = dash::parse(&f.text, f.url.as_str())?;
    let mut videos: Vec<&dash::Rep> = mpd.reps.iter().filter(|r| r.kind == Kind::Video).collect();
    videos.sort_by_key(|r| std::cmp::Reverse((r.height, r.bandwidth)));
    let audio = mpd.reps.iter().filter(|r| r.kind == Kind::Audio).max_by_key(|r| r.bandwidth);
    let track = |r: &dash::Rep| Track {
        kind: "dash",
        source: r.id.clone(),
        url: match &r.source {
            Source::Single(u) => u.clone(),
            _ => f.url.to_string(),
        },
        bandwidth: r.bandwidth,
        direct: matches!(r.source, Source::Single(_)),
    };
    let audio_name = |r: &dash::Rep| r.lang.clone().map(|l| format!("Audio ({l})")).unwrap_or_else(|| "Audio".into());
    let (choices, ext): (Vec<Choice>, &'static str) = if videos.is_empty() {
        // audio only
        let mut a: Vec<&dash::Rep> = mpd.reps.iter().filter(|r| r.kind == Kind::Audio).collect();
        a.sort_by_key(|r| std::cmp::Reverse(r.bandwidth));
        let ext = a.first().map(|r| plan_ext(r)).unwrap_or("m4a");
        (
            a.iter()
                .map(|r| Choice { label: quality_label(0, r.bandwidth, true), height: 0, bandwidth: r.bandwidth, video: track(r), audio: None })
                .collect(),
            ext,
        )
    } else {
        (
            videos
                .iter()
                .map(|r| Choice {
                    label: quality_label(r.height, r.bandwidth, false),
                    height: r.height,
                    bandwidth: r.bandwidth,
                    video: track(r),
                    audio: audio.map(|a| (track(a), audio_name(a))),
                })
                .collect(),
            plan_ext(videos[0]),
        )
    };
    Ok(Manifest {
        kind: "dash",
        url: f.url.to_string(),
        title: title_from_url(&f.url),
        duration: mpd.duration,
        choices,
        video_ext: ext,
    })
}

pub fn plan_ext(r: &dash::Rep) -> &'static str {
    if r.mime.contains("webm") {
        "webm"
    } else if r.kind == Kind::Audio {
        "m4a"
    } else {
        "mp4"
    }
}

/// The parts of a stream that was added earlier, read again from its manifest.
pub(crate) async fn build_plan(
    mgr: &DownloadManager,
    url: &str,
    headers: &[(String, String)],
    login: Option<&Login>,
    task: &StreamTask,
) -> Result<Plan, RunError> {
    match task.kind.as_str() {
        "hls" => {
            let f = fetch_text(mgr, &task.source, headers, login).await?;
            match hls::parse(&f.text, &f.url).map_err(RunError::permanent)? {
                Playlist::Media(m) => Ok(Plan::from_media(&m, task.role == "audio")),
                Playlist::Master(_) => Err(RunError::permanent("The address now leads to a list of qualities, not a video. Add it again")),
            }
        }
        "dash" => {
            let f = fetch_text(mgr, url, headers, login).await?;
            let mpd = dash::parse(&f.text, f.url.as_str()).map_err(RunError::permanent)?;
            let rep = mpd
                .reps
                .iter()
                .find(|r| r.id == task.source)
                .ok_or_else(|| RunError::permanent("The quality that was chosen is not in the manifest any more. Add it again"))?;
            Plan::from_dash(rep).ok_or_else(|| RunError::permanent("This part of the manifest is a single file"))
        }
        other => Err(RunError::permanent(format!("Unknown stream type {other}"))),
    }
}
