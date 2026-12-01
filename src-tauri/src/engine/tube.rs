//! DownLite's own reader for video pages, with no other program.
//!
//! YouTube: the app asks YouTube's player service, the way YouTube's own apps
//! do, which files a video is made of. The answer lists every quality as a
//! picture file and a sound file. DownLite downloads the two in parts over
//! several connections and joins them into one MP4 (see `mux`).
//!
//! Any other page: its text is searched for the address of a stream or a
//! video file, which the rest of the engine already knows how to save.
//!
//! YouTube changes this service from time to time. Everything that depends on
//! it is in `CLIENTS` below: when downloads stop working, that table is the
//! place to look (yt-dlp's `INNERTUBE_CLIENTS` shows what currently works).

use std::sync::Arc;
use std::time::Duration;

use reqwest::Url;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::manager::{DownloadManager, Job};
use super::probe::describe;
use super::segments::{self, Finish, Plan, PlanPart};
use super::worker::RunError;

pub const HOST: &str = "https://www.youtube.com";
const TIMEOUT: Duration = Duration::from_secs(30);
/// Each connection asks for a piece this long: small requests are served at
/// full speed, one long request is slowed down to the speed of playing.
const PIECE: u64 = 2 * 1024 * 1024;

/// An app YouTube's player service answers with plain file addresses.
struct Client {
    name: &'static str,
    number: &'static str,
    version: &'static str,
    agent: &'static str,
    device: &'static [(&'static str, &'static str)],
    sdk: Option<u32>,
}

/// Tried in this order. The first has every quality; the second is a spare
/// with H.264 only; the third serves short videos when the others are refused.
const CLIENTS: &[Client] = &[
    Client {
        name: "VISIONOS",
        number: "101",
        version: "1.02",
        agent: "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15",
        device: &[("deviceMake", "Apple"), ("deviceModel", "RealityDevice17,1"), ("osName", "visionOS"), ("osVersion", "26.5.23O471")],
        sdk: None,
    },
    Client {
        name: "IOS_PRODUCER",
        number: "92",
        version: "0.147.945",
        agent: "com.google.ios.youtubeproducer/0.147.945 (iPhone16,2; U; CPU iOS 18_3_2 like Mac OS X;)",
        device: &[("deviceMake", "Apple"), ("deviceModel", "iPhone16,2"), ("osName", "iPhone"), ("osVersion", "18.3.2.22D82")],
        sdk: None,
    },
    Client {
        name: "ANDROID_VR",
        number: "28",
        version: "1.65.10",
        agent: "com.google.android.apps.youtube.vr.oculus/1.65.10 (Linux; U; Android 12L; eureka-user Build/SQ3A.220605.009.A1) gzip",
        device: &[("deviceMake", "Oculus"), ("deviceModel", "Quest 3"), ("osName", "Android"), ("osVersion", "12L")],
        sdk: Some(32),
    },
];

/// Why reading a page failed; `transient` when trying again later may work.
#[derive(Debug)]
pub struct Fail {
    pub msg: String,
    pub transient: bool,
}

impl Fail {
    fn permanent(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), transient: false }
    }
    fn transient(msg: impl Into<String>) -> Self {
        Self { msg: msg.into(), transient: true }
    }
}

#[derive(Debug, Clone)]
pub struct Format {
    pub itag: u64,
    pub sound: bool,
    /// mp4 | webm
    pub container: String,
    pub codec: String,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u64,
    pub size: u64,
    pub url: String,
    /// Sound: the language the video was made in, not a dubbed one.
    pub original: bool,
    /// Sound with its loud and quiet parts evened out; the plain one is preferred.
    pub drc: bool,
    /// Changes when YouTube encodes the video again: parts of two encodings must not be mixed.
    pub stamp: String,
}

#[derive(Debug, Clone)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub duration: f64,
    pub formats: Vec<Format>,
    /// Which of `CLIENTS` answered.
    pub client: usize,
}

impl Video {
    pub fn agent(&self) -> &'static str {
        CLIENTS[self.client].agent
    }
}

/// A way to save the video that the person can pick.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
    /// "299+140" (picture + sound) or "140" (sound alone)
    pub id: String,
    /// "1080p50"
    pub label: String,
    /// "MP4" or "M4A · 130 kbps"
    pub detail: String,
    pub height: u32,
    pub size: u64,
    pub ext: &'static str,
    pub audio_only: bool,
}

// ------------------------------------------------------------------ addresses

fn is_id(s: &str) -> bool {
    s.len() == 11 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The video a YouTube address points to, or None for any other address.
pub fn video_id(url: &str) -> Option<String> {
    let u = Url::parse(url.trim()).ok()?;
    let host = u.host_str()?.to_ascii_lowercase();
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    let segs: Vec<&str> = u.path_segments().map(|s| s.filter(|x| !x.is_empty()).collect()).unwrap_or_default();
    let id = match host {
        "youtu.be" => segs.first().map(|s| s.to_string()),
        "youtube.com" | "youtube-nocookie.com" => match segs.first().copied() {
            Some("watch") => u.query_pairs().find(|(k, _)| k == "v").map(|(_, v)| v.to_string()),
            Some("shorts") | Some("embed") | Some("live") | Some("v") | Some("e") => segs.get(1).map(|s| s.to_string()),
            _ => None,
        },
        _ => None,
    }?;
    is_id(&id).then_some(id)
}

pub fn watch_url(id: &str) -> String {
    format!("{HOST}/watch?v={id}")
}

// -------------------------------------------------------------------- YouTube

/// YouTube hands every visitor a token and answers "confirm you are not a
/// bot" to requests without one. It sits in a small file the site serves.
async fn visitor(client: &reqwest::Client, host: &str) -> Option<String> {
    let req = client.get(format!("{host}/sw.js_data")).header("User-Agent", CLIENTS[0].agent);
    let text = tokio::time::timeout(TIMEOUT, async { req.send().await.ok()?.text().await.ok() }).await.ok()??;
    text.split('"')
        .find(|s| s.len() > 20 && s.starts_with("Cg") && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'%')))
        .map(str::to_string)
}

fn parse_format(f: &Value) -> Option<Format> {
    let text = |k: &str| f.get(k).and_then(Value::as_str);
    let number = |k: &str| f.get(k).and_then(|v| v.as_u64().or_else(|| v.as_str()?.parse().ok()));
    let url = text("url")?;
    if f.get("drmFamilies").is_some() || !url.starts_with("http") {
        return None;
    }
    // 'video/mp4; codecs="avc1.64002A"'
    let mime = text("mimeType")?;
    let (kind, rest) = mime.split_once('/')?;
    let container = rest.split(';').next()?.trim().to_string();
    let codec = mime.split("codecs=\"").nth(1).and_then(|c| c.split('"').next()).unwrap_or("").to_string();
    let track = f.get("audioTrack");
    Some(Format {
        itag: number("itag")?,
        sound: kind == "audio",
        container,
        codec,
        height: number("height").unwrap_or(0) as u32,
        fps: number("fps").unwrap_or(0) as u32,
        bitrate: number("averageBitrate").or_else(|| number("bitrate")).unwrap_or(0),
        size: number("contentLength").filter(|n| *n > 0)?,
        url: url.to_string(),
        original: track.and_then(|t| t.get("audioIsDefault")).and_then(Value::as_bool).unwrap_or(true),
        drc: f.get("isDrc").and_then(Value::as_bool).unwrap_or(false),
        stamp: text("lastModified").unwrap_or("").to_string(),
    })
}

/// What the player service answered, as a video or as the reason there is none.
pub fn parse_player(json: &Value, id: &str, client: usize) -> Result<Video, Fail> {
    let status = json.pointer("/playabilityStatus/status").and_then(Value::as_str).unwrap_or("");
    let details = json.get("videoDetails");
    if status != "OK" {
        let reason = json
            .pointer("/playabilityStatus/reason")
            .and_then(Value::as_str)
            .or_else(|| json.pointer("/playabilityStatus/messages/0").and_then(Value::as_str))
            .unwrap_or("this video cannot be played");
        return Err(Fail::permanent(format!("YouTube says: {reason}")));
    }
    if details.and_then(|d| d.get("isLive")).and_then(Value::as_bool) == Some(true) {
        return Err(Fail::permanent("This is a live stream. DownLite saves finished videos only"));
    }
    let formats: Vec<Format> = json
        .pointer("/streamingData/adaptiveFormats")
        .and_then(Value::as_array)
        .map(|a| a.iter().filter_map(parse_format).collect())
        .unwrap_or_default();
    if formats.is_empty() {
        return Err(Fail::permanent("YouTube listed no file DownLite can save for this video"));
    }
    Ok(Video {
        id: id.to_string(),
        title: details.and_then(|d| d.get("title")).and_then(Value::as_str).unwrap_or("video").to_string(),
        duration: details
            .and_then(|d| d.get("lengthSeconds"))
            .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or_else(|| v.as_f64()))
            .unwrap_or(0.0),
        formats,
        client,
    })
}

/// Ask YouTube which files the video is made of. `skip` leaves out the first
/// clients (the ones whose files were refused a moment ago).
pub async fn extract(client: &reqwest::Client, host: &str, id: &str, skip: usize) -> Result<Video, Fail> {
    let visitor = visitor(client, host).await;
    let mut last = Fail::transient("YouTube did not answer");
    for (k, c) in CLIENTS.iter().enumerate().skip(skip) {
        let mut who = json!({
            "clientName": c.name, "clientVersion": c.version, "userAgent": c.agent,
            "hl": "en", "timeZone": "UTC", "utcOffsetMinutes": 0,
        });
        for (key, value) in c.device {
            who[*key] = json!(value);
        }
        if let Some(sdk) = c.sdk {
            who["androidSdkVersion"] = json!(sdk);
        }
        if let Some(v) = &visitor {
            who["visitorData"] = json!(v);
        }
        let body = json!({
            "context": { "client": who },
            "videoId": id,
            "playbackContext": { "contentPlaybackContext": { "html5Preference": "HTML5_PREF_WANTS" } },
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        let mut req = client
            .post(format!("{host}/youtubei/v1/player?prettyPrint=false"))
            .header("Content-Type", "application/json")
            .header("User-Agent", c.agent)
            .header("Origin", HOST)
            .header("X-YouTube-Client-Name", c.number)
            .header("X-YouTube-Client-Version", c.version)
            .body(body.to_string());
        if let Some(v) = &visitor {
            req = req.header("X-Goog-Visitor-Id", v);
        }
        let answer = tokio::time::timeout(TIMEOUT, async {
            let resp = req.send().await.map_err(|e| Fail::transient(format!("Could not reach YouTube: {}", describe(&e))))?;
            let status = resp.status();
            let bytes = resp.bytes().await.map_err(|e| Fail::transient(format!("Could not reach YouTube: {}", describe(&e))))?;
            if status.is_server_error() || status.as_u16() == 429 {
                return Err(Fail::transient(format!("YouTube answered {status}")));
            }
            serde_json::from_slice::<Value>(&bytes).map_err(|_| Fail::permanent(format!("YouTube answered {status} with something DownLite cannot read")))
        })
        .await
        .unwrap_or_else(|_| Err(Fail::transient("YouTube did not answer")));
        match answer.and_then(|j| parse_player(&j, id, k)) {
            Ok(v) => return Ok(v),
            Err(e) => {
                // a refusal that is about the video itself is the same for every client
                let about_video = !e.transient && ["private", "unavailable", "removed", "age", "members"].iter().any(|w| e.msg.to_lowercase().contains(w));
                last = e;
                if about_video {
                    break;
                }
            }
        }
    }
    Err(last)
}

fn best_sound(v: &Video) -> Option<&Format> {
    v.formats
        .iter()
        .filter(|f| f.sound && f.container == "mp4")
        .max_by_key(|f| (f.original, !f.drc, f.bitrate))
}

/// The qualities to offer: each height once as an MP4 with its sound, best
/// first, then the sound alone. H.264 is preferred, as everything plays it;
/// above 1080p YouTube has AV1 only.
pub fn choices(v: &Video) -> Vec<Choice> {
    let Some(sound) = best_sound(v) else { return Vec::new() };
    let mut out: Vec<Choice> = Vec::new();
    let mut pictures: Vec<&Format> = v.formats.iter().filter(|f| !f.sound && f.container == "mp4" && f.height > 0).collect();
    pictures.sort_by_key(|f| std::cmp::Reverse((f.height, f.codec.starts_with("avc1"), f.fps, f.bitrate)));
    for f in pictures {
        if out.iter().any(|c| c.height == f.height) {
            continue;
        }
        let fps = if f.fps > 30 { f.fps.to_string() } else { String::new() };
        out.push(Choice {
            id: format!("{}+{}", f.itag, sound.itag),
            label: format!("{}p{fps}", f.height),
            detail: if f.codec.starts_with("av01") { "MP4 · AV1".into() } else { "MP4".into() },
            height: f.height,
            size: f.size + sound.size,
            ext: "mp4",
            audio_only: false,
        });
    }
    out.push(Choice {
        id: sound.itag.to_string(),
        label: "Audio only".into(),
        detail: if sound.bitrate > 0 { format!("M4A · {} kbps", (sound.bitrate + 500) / 1000) } else { "M4A".into() },
        height: 0,
        size: sound.size,
        ext: "m4a",
        audio_only: true,
    });
    out
}

#[derive(Debug)]
pub struct Tracks {
    pub plan: Plan,
    /// Parts that belong to the first track; 0 when there is only one.
    pub first: usize,
    pub total: u64,
    /// Identifies the exact files: saved parts only count while it stays the same.
    pub mark: String,
}

/// The parts to download for a choice ("299+140" or "140").
pub fn tracks(v: &Video, choice: &str) -> Result<Tracks, String> {
    let gone = || "YouTube no longer offers the quality that was chosen. Add the video again".to_string();
    let mut picked: Vec<&Format> = Vec::new();
    for (i, itag) in choice.split('+').enumerate() {
        let itag: u64 = itag.parse().map_err(|_| gone())?;
        let sound = i == 1 || !choice.contains('+');
        let f = if sound {
            v.formats.iter().filter(|f| f.sound && f.itag == itag).max_by_key(|f| (f.original, !f.drc))
        } else {
            v.formats.iter().find(|f| !f.sound && f.itag == itag)
        };
        picked.push(f.ok_or_else(gone)?);
    }
    let mut parts = Vec::new();
    let mut durations = Vec::new();
    let mut first = 0;
    for (i, f) in picked.iter().enumerate() {
        let mut at = 0u64;
        while at < f.size {
            let len = PIECE.min(f.size - at);
            parts.push(PlanPart { url: f.url.clone(), range: Some((at, len)), key: None, iv: [0; 16] });
            // a part's "length" is its size, so the progress shown is exact from the start
            durations.push(len as f64);
            at += len;
        }
        if i == 0 && picked.len() > 1 {
            first = parts.len();
        }
    }
    Ok(Tracks {
        plan: Plan { init: None, parts, durations, keys: Vec::new(), ext: if picked.len() > 1 { "mp4" } else { "m4a" } },
        first,
        total: picked.iter().map(|f| f.size).sum(),
        mark: picked.iter().map(|f| format!("{}:{}:{}", f.itag, f.size, f.stamp)).collect::<Vec<_>>().join("+"),
    })
}

/// Download a YouTube video that was added earlier: ask for its files again
/// (their addresses only last a few hours), fetch the parts that are missing,
/// join picture and sound.
pub(crate) async fn execute(
    mgr: &Arc<DownloadManager>,
    job: &Arc<Job>,
    token: &CancellationToken,
    connections: usize,
) -> Result<(), RunError> {
    let (url, choice) = {
        let r = job.rec.lock().unwrap();
        (r.url.clone(), r.stream.as_ref().map(|t| t.source.clone()).unwrap_or_default())
    };
    let id = video_id(&url).ok_or_else(|| RunError::permanent("This is not a YouTube address"))?;
    let host = mgr.tube_host();
    let mut skip = 0;
    loop {
        let client = mgr.client();
        let video = tokio::select! {
            v = extract(&client, &host, &id, skip) => v.map_err(|e| RunError { msg: e.msg, transient: e.transient })?,
            _ = token.cancelled() => return Err(RunError::permanent("Cancelled")),
        };
        let t = tracks(&video, &choice).map_err(RunError::permanent)?;
        {
            // other files than the saved parts came from: start over
            let mut r = job.rec.lock().unwrap();
            let dir = r.parts_dir();
            if let Some(task) = r.stream.as_mut() {
                if task.mark != t.mark {
                    let _ = std::fs::remove_dir_all(dir);
                    task.done.clear();
                    task.parts = t.plan.parts.len() as u32;
                    task.mark = t.mark.clone();
                }
            }
        }
        let headers = vec![("User-Agent".to_string(), video.agent().to_string())];
        let finish = Finish::Mux { first: t.first };
        match segments::run_plan(mgr, job, token, connections, t.plan, headers, None, 8, finish).await {
            Err(e) if !token.is_cancelled() && e.msg.contains("403") => {
                // YouTube refused this client's files: the next one may be served
                if video.client + 1 < CLIENTS.len() {
                    skip = video.client + 1;
                    continue;
                }
                return Err(RunError::permanent("YouTube refused to send this video (403). Press Resume to try again"));
            }
            other => return other,
        }
    }
}

// ------------------------------------------------------------------ any page

/// What a page's text points to.
#[derive(Debug, Clone, PartialEq)]
pub enum Found {
    YouTube(String),
    /// hls | dash, and the manifest's address
    Stream(&'static str, String),
    File(String),
}

fn unescape(html: &str) -> String {
    html.replace("\\/", "/").replace("\\u0026", "&").replace("\\u002F", "/").replace("&amp;", "&").replace("&#x2F;", "/").replace("&#47;", "/")
}

/// The address around position `at` (which is inside it), cut at quotes, spaces and brackets.
fn address_around(text: &str, at: usize) -> &str {
    let stop = |c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '<' | '>' | '(' | ')' | '\\' | '`' | '{' | '}' | '|' | '^' | ',' | ';');
    let start = text[..at].rfind(stop).map(|i| i + text[i..].chars().next().map(char::len_utf8).unwrap_or(1)).unwrap_or(0);
    let end = text[at..].find(stop).map(|i| at + i).unwrap_or(text.len());
    &text[start..end]
}

/// Search a page's text for a video DownLite can save: an embedded YouTube
/// player, a stream manifest, a video file. The first of the best kind wins.
pub fn scan_page(html: &str, base: &Url) -> Option<Found> {
    let text = unescape(html);
    for marker in ["youtube.com/embed/", "youtube-nocookie.com/embed/"] {
        if let Some(i) = text.find(marker) {
            let id: String = text[i + marker.len()..].chars().take(11).collect();
            if is_id(&id) {
                return Some(Found::YouTube(id));
            }
        }
    }
    let find = |ext: &str| -> Option<String> {
        let mut from = 0;
        while let Some(i) = text[from..].find(ext) {
            let at = from + i;
            from = at + ext.len();
            // ".mp4" must end the path: next comes the end, a query or a fragment
            let after = text[from..].chars().next();
            if after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '.' || c == '/' || c == '-' || c == '_') {
                continue;
            }
            let raw = address_around(&text, at);
            let raw = raw.trim_start_matches(|c: char| !(c.is_ascii_alphanumeric() || c == '/' || c == '.'));
            if !(raw.starts_with("http://") || raw.starts_with("https://") || raw.starts_with('/') || raw.starts_with("./") || raw.starts_with("../")) {
                continue;
            }
            if let Ok(u) = base.join(raw) {
                if matches!(u.scheme(), "http" | "https") && u.path().to_ascii_lowercase().ends_with(ext) {
                    return Some(u.to_string());
                }
            }
        }
        None
    };
    if let Some(u) = find(".m3u8") {
        return Some(Found::Stream("hls", u));
    }
    if let Some(u) = find(".mpd") {
        return Some(Found::Stream("dash", u));
    }
    find(".mp4").or_else(|| find(".webm")).or_else(|| find(".m4v")).map(Found::File)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn youtube_addresses_in_every_shape() {
        for u in [
            "https://www.youtube.com/watch?v=D9FwgI3WX5s",
            "https://youtube.com/watch?feature=share&v=D9FwgI3WX5s&t=12s",
            "https://m.youtube.com/watch?v=D9FwgI3WX5s",
            "https://music.youtube.com/watch?v=D9FwgI3WX5s&list=x",
            "https://youtu.be/D9FwgI3WX5s?si=abc",
            "https://www.youtube.com/shorts/D9FwgI3WX5s",
            "https://www.youtube.com/embed/D9FwgI3WX5s?autoplay=1",
            "https://www.youtube-nocookie.com/embed/D9FwgI3WX5s",
            "https://www.youtube.com/live/D9FwgI3WX5s",
        ] {
            assert_eq!(video_id(u).as_deref(), Some("D9FwgI3WX5s"), "{u}");
        }
        for u in ["https://www.youtube.com/", "https://www.youtube.com/@someone", "https://www.youtube.com/playlist?list=PL123", "https://example.com/watch?v=D9FwgI3WX5s", "https://www.youtube.com/watch?v=short", "magnet:?xt=urn:btih:abc"] {
            assert_eq!(video_id(u), None, "{u}");
        }
    }

    fn answer() -> Value {
        json!({
            "playabilityStatus": {"status": "OK"},
            "videoDetails": {"title": "A video", "lengthSeconds": "1010"},
            "streamingData": {"adaptiveFormats": [
                {"itag": 315, "mimeType": "video/webm; codecs=\"vp9\"", "height": 2160, "fps": 50, "contentLength": "1900000000", "url": "https://g/315"},
                {"itag": 401, "mimeType": "video/mp4; codecs=\"av01.0.13M.08\"", "height": 2160, "fps": 50, "contentLength": "700000000", "url": "https://g/401", "lastModified": "7"},
                {"itag": 399, "mimeType": "video/mp4; codecs=\"av01.0.09M.08\"", "height": 1080, "fps": 50, "contentLength": "140000000", "url": "https://g/399"},
                {"itag": 299, "mimeType": "video/mp4; codecs=\"avc1.64002A\"", "height": 1080, "fps": 50, "contentLength": "5000000", "url": "https://g/299", "lastModified": "5"},
                {"itag": 134, "mimeType": "video/mp4; codecs=\"avc1.4D401E\"", "height": 360, "fps": 25, "contentLength": "20000000", "url": "https://g/134"},
                {"itag": 137, "mimeType": "video/mp4; codecs=\"avc1\"", "height": 1080, "contentLength": "9", "signatureCipher": "s=x"},
                {"itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "averageBitrate": 129477, "contentLength": "3000000", "url": "https://g/140-en", "audioTrack": {"audioIsDefault": false}},
                {"itag": 140, "mimeType": "audio/mp4; codecs=\"mp4a.40.2\"", "averageBitrate": 129477, "contentLength": "2500000", "url": "https://g/140-fr", "audioTrack": {"audioIsDefault": true}, "lastModified": "6"},
                {"itag": 139, "mimeType": "audio/mp4; codecs=\"mp4a.40.5\"", "averageBitrate": 50000, "contentLength": "900000", "url": "https://g/139", "audioTrack": {"audioIsDefault": true}},
                {"itag": 251, "mimeType": "audio/webm; codecs=\"opus\"", "averageBitrate": 150000, "contentLength": "3100000", "url": "https://g/251"}
            ]}
        })
    }

    #[test]
    fn the_qualities_offered_are_mp4s_with_the_original_sound() {
        let v = parse_player(&answer(), "D9FwgI3WX5s", 0).unwrap();
        assert_eq!((v.title.as_str(), v.duration), ("A video", 1010.0));
        assert_eq!(v.formats.len(), 9, "the one without a plain address is left out");
        let c = choices(&v);
        let ids: Vec<&str> = c.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, vec!["401+140", "299+140", "134+140", "140"], "each height once, H.264 before AV1, no WebM, then the sound");
        assert_eq!((c[0].label.as_str(), c[0].detail.as_str()), ("2160p50", "MP4 · AV1"));
        assert_eq!((c[1].label.as_str(), c[1].detail.as_str(), c[1].size), ("1080p50", "MP4", 5_000_000 + 2_500_000));
        assert_eq!(c[2].label, "360p");
        assert!(c[3].audio_only && c[3].ext == "m4a" && c[3].detail == "M4A · 129 kbps");
    }

    #[test]
    fn a_choice_becomes_parts_of_both_files() {
        let v = parse_player(&answer(), "D9FwgI3WX5s", 0).unwrap();
        let t = tracks(&v, "299+140").unwrap();
        // 5 000 000 bytes = 3 pieces of at most 2 MiB; 2 500 000 = 2 pieces
        assert_eq!((t.plan.parts.len(), t.first, t.total), (5, 3, 7_500_000));
        assert_eq!(t.plan.parts[2].range, Some((2 * PIECE, 5_000_000 - 2 * PIECE)));
        assert_eq!(t.plan.parts[3].url, "https://g/140-fr", "the sound the video was made with, not the dubbed one");
        assert_eq!(t.plan.parts[4].range, Some((PIECE, 2_500_000 - PIECE)));
        assert_eq!(t.plan.durations.iter().sum::<f64>(), 7_500_000.0);
        assert_eq!(t.mark, "299:5000000:5+140:2500000:6");
        let a = tracks(&v, "140").unwrap();
        assert_eq!((a.plan.parts.len(), a.first, a.plan.ext), (2, 0, "m4a"));
        assert!(tracks(&v, "137+140").unwrap_err().contains("no longer offers"));
    }

    #[test]
    fn refusals_are_said_in_youtubes_words() {
        let e = parse_player(&json!({"playabilityStatus": {"status": "LOGIN_REQUIRED", "reason": "Sign in to confirm your age"}}), "x", 0).unwrap_err();
        assert_eq!(e.msg, "YouTube says: Sign in to confirm your age");
        let live = json!({"playabilityStatus": {"status": "OK"}, "videoDetails": {"isLive": true}});
        assert!(parse_player(&live, "x", 0).unwrap_err().msg.contains("live stream"));
        let empty = json!({"playabilityStatus": {"status": "OK"}, "streamingData": {}});
        assert!(parse_player(&empty, "x", 0).unwrap_err().msg.contains("no file"));
    }

    #[test]
    fn a_page_is_searched_for_its_video() {
        let base = Url::parse("https://site.example/watch/42").unwrap();
        let scan = |html: &str| scan_page(html, &base);
        assert_eq!(scan(r#"<iframe src="https://www.youtube.com/embed/D9FwgI3WX5s?rel=0">"#), Some(Found::YouTube("D9FwgI3WX5s".into())));
        assert_eq!(
            scan(r#"<script>var p = {"file":"https:\/\/cdn.example\/v\/master.m3u8?t=1&k=2","poster":"a.jpg"}</script><video src="/media/clip.mp4">"#),
            Some(Found::Stream("hls", "https://cdn.example/v/master.m3u8?t=1&k=2".into())),
            "a stream is preferred to a file"
        );
        assert_eq!(scan(r#"<source src='https://cdn.example/a/manifest.mpd'>"#), Some(Found::Stream("dash", "https://cdn.example/a/manifest.mpd".into())));
        assert_eq!(scan(r#"<meta property="og:video" content="/media/clip.mp4?x=1&amp;y=2">"#), Some(Found::File("https://site.example/media/clip.mp4?x=1&y=2".into())));
        assert_eq!(scan(r#"<video><source src="../files/a b.webm"></video>"#), None, "an address with a space is not one");
        assert_eq!(scan(r#"<a href="clip.mp4.html">x</a> the .mp4 format, see help.mp4x"#), None);
        assert_eq!(scan("<p>No video here</p>"), None);
    }
}
